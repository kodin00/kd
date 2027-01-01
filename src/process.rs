//! Child processes that talk in lines, and die with everything they started.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::Value;

/// One protocol line may carry a base64 image, but not more than this.
const MAX_LINE: u64 = 64 * 1024 * 1024;
const MAX_STDERR: usize = 16 * 1024;
const TICK: Duration = Duration::from_millis(50);

/// A flag that stops one agent, or a whole turn.
#[derive(Debug, Clone, Default)]
pub struct Cancel {
    own: Arc<AtomicBool>,
    parent: Option<Arc<AtomicBool>>,
}

impl Cancel {
    /// A flag that is also raised when this one is.
    #[must_use]
    pub fn child(&self) -> Self {
        Self {
            own: Arc::default(),
            parent: Some(Arc::clone(&self.own)),
        }
    }

    pub fn cancel(&self) {
        self.own.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.own.load(Ordering::SeqCst)
            || self
                .parent
                .as_ref()
                .is_some_and(|parent| parent.load(Ordering::SeqCst))
    }
}

/// What to start.
#[derive(Debug, Clone, Default)]
pub struct Spec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// `None` removes a variable kd itself inherited.
    pub env: BTreeMap<String, Option<String>>,
    pub cwd: PathBuf,
}

impl Spec {
    /// Appends arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Builds the std command. Stdio is left at its default.
    #[must_use]
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).current_dir(&self.cwd);
        for (key, value) in &self.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        command
    }
}

/// Starts a command, waiting out the moment where its file is still being written. The vendor CLIs
/// update themselves in place, so this does happen.
pub fn start(command: &mut Command) -> std::io::Result<Child> {
    #[cfg(test)]
    tests::survive_closed_pipes();
    for _ in 0..40 {
        match command.spawn() {
            Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                thread::sleep(Duration::from_millis(25));
            }
            result => return result,
        }
    }
    command.spawn()
}

/// One step of reading a [`LineChild`].
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Line(String),
    /// Nothing arrived within the tick. Check for cancellation and call again.
    Idle,
    Closed,
}

/// A running child in its own process group.
pub struct LineChild {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Arc<Mutex<String>>,
}

impl LineChild {
    pub fn spawn(spec: &Spec) -> Result<Self> {
        let mut command = spec.command();
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own group, so that stopping it also stops the shells it started.
            .process_group(0);
        let mut child = start(&mut command)
            .with_context(|| format!("could not start {}", spec.program.display()))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().context("child has no stdout")?;
        let mut errors = child.stderr.take().context("child has no stderr")?;
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                match reader.by_ref().take(MAX_LINE).read_until(b'\n', &mut line) {
                    Ok(read) if read > 0 => {
                        let text = String::from_utf8_lossy(&line).trim_end().to_string();
                        if sender.send(text).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&stderr);
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(read @ 1..) = errors.read(&mut buffer) {
                let mut tail = sink.lock().unwrap_or_else(PoisonError::into_inner);
                tail.push_str(&String::from_utf8_lossy(&buffer[..read]));
                if tail.len() > MAX_STDERR {
                    let mut cut = tail.len() - MAX_STDERR;
                    while !tail.is_char_boundary(cut) {
                        cut += 1;
                    }
                    tail.drain(..cut);
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            lines,
            stderr,
        })
    }

    /// Writes one JSON message and a newline.
    pub fn send(&mut self, message: &Value) -> Result<()> {
        let stdin = self.stdin.as_mut().context("the agent's input is closed")?;
        let mut line = message.to_string();
        line.push('\n');
        let sent = stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush());
        // What the agent said before it went away explains more than a broken pipe.
        sent.with_context(|| format!("the agent stopped listening. {}", self.stderr_tail()))
    }

    /// Writes raw text, then signals end of input.
    pub fn send_all(&mut self, text: &str) -> Result<()> {
        let mut stdin = self.stdin.take().context("the agent's input is closed")?;
        let sent = stdin.write_all(text.as_bytes());
        sent.with_context(|| format!("the agent stopped listening. {}", self.stderr_tail()))
    }

    pub fn close_input(&mut self) {
        self.stdin = None;
    }

    /// Waits briefly for a line.
    pub fn next(&self) -> Next {
        match self.lines.recv_timeout(TICK) {
            Ok(line) => Next::Line(line),
            Err(RecvTimeoutError::Timeout) => Next::Idle,
            Err(RecvTimeoutError::Disconnected) => Next::Closed,
        }
    }

    /// The last part of stderr, for error messages.
    #[must_use]
    pub fn stderr_tail(&self) -> String {
        // The reader thread may still be draining what the child wrote just before it exited.
        thread::sleep(TICK);
        let text = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        let lines: Vec<_> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        lines[lines.len().saturating_sub(6)..].join("\n")
    }

    fn signal(&self, signal: Signal) {
        if let Some(pid) = i32::try_from(self.child.id()).ok().and_then(Pid::from_raw) {
            // The group may already be gone.
            let _ = kill_process_group(pid, signal);
        }
    }

    /// Waits up to `grace` for a clean exit, then kills the whole group.
    pub fn stop(&mut self, grace: Duration) {
        self.close_input();
        if !self.exited_within(grace) {
            self.signal(Signal::TERM);
            self.exited_within(Duration::from_secs(1));
        }
        // Also reaps helpers that outlived a clean exit.
        self.signal(Signal::KILL);
        let _ = self.child.wait();
    }

    fn exited_within(&mut self, grace: Duration) -> bool {
        let deadline = Instant::now() + grace;
        loop {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for LineChild {
    fn drop(&mut self) {
        self.stop(Duration::ZERO);
    }
}

/// Finds an executable. Relative `PATH` entries are skipped: a repository must not be able to
/// plant a `claude` that kd would run.
#[must_use]
pub fn which(name: &str, path: &str, home: &Path) -> Option<PathBuf> {
    if name.contains('/') {
        let file = PathBuf::from(name);
        return (file.is_absolute() && is_executable(&file)).then_some(file);
    }
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .chain([home.join(".local/bin")])
        .map(|dir| dir.join(name))
        .find(|file| is_executable(file))
}

fn is_executable(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    file.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn sh(script: &str) -> Spec {
        Spec {
            program: "/bin/sh".into(),
            cwd: "/".into(),
            ..Spec::default()
        }
        .args(["-c", script])
    }

    fn line(child: &LineChild) -> String {
        loop {
            match child.next() {
                Next::Line(line) => return line,
                Next::Idle => {}
                Next::Closed => panic!("closed: {}", child.stderr_tail()),
            }
        }
    }

    /// The test harness, unlike a normal program, dies when it writes to a child that is gone.
    pub fn survive_closed_pipes() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let seen = Arc::new(AtomicBool::new(false));
            signal_hook::flag::register(signal_hook::consts::SIGPIPE, seen).unwrap();
        });
    }

    #[test]
    fn a_child_flag_follows_its_parent_only() {
        let turn = Cancel::default();
        let (one, two) = (turn.child(), turn.child());
        one.cancel();
        assert!(one.is_cancelled() && !two.is_cancelled() && !turn.is_cancelled());
        turn.cancel();
        assert!(two.is_cancelled());
    }

    #[test]
    fn talks_in_lines() {
        let mut child =
            LineChild::spawn(&sh("read x; echo \"got $x\"; echo oops >&2; exit 3")).unwrap();
        child.send(&json!({"a": 1})).unwrap();
        assert_eq!(line(&child), r#"got {"a":1}"#);
        while child.next() != Next::Closed {}
        assert_eq!(child.stderr_tail(), "oops");
        child.stop(Duration::from_secs(1));
        assert!(child.send(&json!(1)).is_err() && child.send_all("x").is_err());
    }

    #[test]
    fn send_all_ends_the_input() {
        let mut child = LineChild::spawn(&sh("cat; echo done")).unwrap();
        child.send_all("hello\n").unwrap();
        assert_eq!(
            (line(&child), line(&child)),
            ("hello".into(), "done".into())
        );
    }

    #[test]
    fn stopping_kills_grandchildren() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("alive");
        let script = format!(
            "trap '' TERM; (sleep 2; touch {}) & echo up; wait",
            mark.display()
        );
        let mut child = LineChild::spawn(&sh(&script)).unwrap();
        assert_eq!(line(&child), "up");
        child.stop(Duration::ZERO);
        thread::sleep(Duration::from_millis(1500));
        assert!(!mark.exists());
    }

    #[test]
    fn env_can_be_set_and_removed() {
        let mut spec = sh("echo \"${KD_A-unset}\" \"${HOME-unset}\"");
        spec.env = BTreeMap::from([("KD_A".into(), Some("1".into())), ("HOME".into(), None)]);
        let child = LineChild::spawn(&spec).unwrap();
        assert_eq!(line(&child), "1 unset");
    }

    #[test]
    fn long_stderr_keeps_the_tail() {
        let child = LineChild::spawn(&sh(
            "i=0; while [ $i -lt 3000 ]; do echo \"row é $i\" >&2; i=$((i+1)); done",
        ))
        .unwrap();
        while child.next() != Next::Closed {}
        assert!(child.stderr_tail().ends_with("row é 2999"));
    }

    #[test]
    fn which_ignores_relative_dirs_and_plain_files() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("tool");
        fs::write(&bin, "").unwrap();
        let path = format!(".:relative:{}", dir.path().display());
        let home = Path::new("/nonexistent");
        assert_eq!(which("tool", &path, home), None);
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(which("tool", &path, home), Some(bin.clone()));
        assert_eq!(which(bin.to_str().unwrap(), "", home), Some(bin));
        assert_eq!(which("./tool", &path, home), None);
    }

    #[test]
    fn missing_program_is_named() {
        let spec = Spec {
            program: "/no/such".into(),
            cwd: "/".into(),
            ..Spec::default()
        };
        assert!(
            LineChild::spawn(&spec)
                .err()
                .unwrap()
                .to_string()
                .contains("/no/such")
        );
    }
}
