//! Runs `install.sh` for real: a local server for the release, a throwaway `HOME`, and a `PATH`
//! that only holds the tools a test hands out.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helpers outside #[test] functions may panic too"
)]

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

const VERSION: &str = "v0.2.0";
const LINUX_X64: &str = "x86_64-unknown-linux-musl";

/// What the script needs from the system. Compilers and package managers are left out, so each
/// test decides whether they exist.
const SYSTEM_TOOLS: &[&str] = &[
    "sh",
    "cat",
    "chmod",
    "cp",
    "curl",
    "env",
    "gzip",
    "mkdir",
    "mktemp",
    "mv",
    "perl",
    "rm",
    "sed",
    "sha256sum",
    "shasum",
    "tar",
    "git",
];

/// A machine with nothing installed.
struct Machine {
    root: TempDir,
}

impl Machine {
    fn new(os: &str, arch: &str) -> Self {
        let machine = Self {
            root: tempfile::tempdir().unwrap(),
        };
        for dir in ["home", "bin", "tmp"] {
            fs::create_dir(machine.path(dir)).unwrap();
        }
        let caller_path = std::env::var("PATH").unwrap();
        for &tool in SYSTEM_TOOLS {
            if let Some(real) = find_tool(tool) {
                // With the caller's own PATH back, because the tool may be a shim that needs it.
                machine.tool(
                    tool,
                    &format!("PATH='{caller_path}' exec '{}' \"$@\"", real.display()),
                );
            }
        }
        machine.tool(
            "uname",
            &format!("case $1 in -s) echo {os} ;; -m) echo {arch} ;; esac"),
        );
        // Only asked on macOS, where the real one would answer for the real machine.
        machine.tool("sysctl", "exit 1");
        machine
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn tool(&self, name: &str, body: &str) {
        write_script(&self.path("bin").join(name), body);
    }

    fn remove_tool(&self, name: &str) {
        fs::remove_file(self.path("bin").join(name)).unwrap();
    }

    fn installed(&self) -> PathBuf {
        self.path("home/.local/bin/kd")
    }

    fn command(&self, script: &Path) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .arg(script)
            .env_clear()
            .env("PATH", self.path("bin"))
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("SHELL", "/bin/zsh")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // Nothing may reach the network, even when a test forgets to say where to look.
            .env("KD_RELEASE_BASE", "http://127.0.0.1:1")
            .env("KD_REPO_URL", "file:///nowhere")
            .stdin(Stdio::null());
        command
    }

    fn install(&self, env: &[(&str, &str)]) -> Run {
        let output = self
            .command(&repo_file("install.sh"))
            .envs(env.iter().copied())
            .output()
            .unwrap();
        // Whatever happened, no scratch files stay behind.
        assert_eq!(names_in(&self.path("tmp")), Vec::<String>::new());
        Run::from(output)
    }
}

#[derive(Debug)]
struct Run {
    ok: bool,
    out: String,
    err: String,
}

impl From<Output> for Run {
    fn from(output: Output) -> Self {
        Self {
            ok: output.status.success(),
            out: String::from_utf8(output.stdout).unwrap(),
            err: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

fn repo_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(name)
}

fn find_tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn write_script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn names_in(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn run_ok(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{command:?}: {output:?}");
}

/// Serves fixed files over HTTP. Everything else is a 404.
fn serve(files: HashMap<String, (u16, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut header = String::new();
            while reader.read_line(&mut header).unwrap() > 2 {
                header.clear();
            }
            let path = request.split_whitespace().nth(1).unwrap_or_default();
            let (status, body) = files
                .get(path)
                .cloned()
                .unwrap_or_else(|| (404, b"Not Found".to_vec()));
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    format!("http://{address}")
}

/// A release tarball with a kd that prints `says`.
fn tarball(says: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    write_script(&dir.path().join("kd"), &format!("echo '{says}'"));
    let archive = dir.path().join("kd.tar.gz");
    run_ok(
        Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.path())
            .arg("kd"),
    );
    fs::read(archive).unwrap()
}

fn checksum(bytes: &[u8], name: &str) -> Vec<u8> {
    let hash: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{hash}  {name}\n").into_bytes()
}

/// Serves a good release for one target and returns its base URL.
fn release(version: &str, target: &str) -> String {
    let name = format!("kd-{target}.tar.gz");
    let archive = tarball(&format!("kd for {target}"));
    let sum = checksum(&archive, &name);
    serve(HashMap::from([
        (format!("/{version}/{name}"), (200, archive)),
        (format!("/{version}/{name}.sha256"), (200, sum)),
    ]))
}

/// A server with no releases at all.
fn no_release() -> String {
    serve(HashMap::new())
}

/// A source repository with a `master` branch, and a tag when asked.
fn source_repo(machine: &Machine, tag: Option<&str>) -> String {
    let dir = machine.path("upstream");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.2.3\"\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        run_ok(
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .env_remove("GIT_DIR")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_WORK_TREE"),
        );
    };
    git(&["init", "--quiet", "--initial-branch", "master"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "first"]);
    if let Some(tag) = tag {
        git(&["tag", tag]);
    }
    format!("file://{}", dir.display())
}

/// A builder that leaves a working kd in `--target-dir` and records how it was called.
fn fake_builder(machine: &Machine, name: &str) {
    machine.tool(
        name,
        &format!(
            r#"echo "$*" >'{log}'
while [ "$#" -gt 1 ]; do
    [ "$1" != --target-dir ] || out=$2
    shift
done
mkdir -p "$out/release"
printf '#!/bin/sh\necho "kd from source"\n' >"$out/release/kd"
chmod +x "$out/release/kd""#,
            log = machine.path("builder.log").display()
        ),
    );
}

#[test]
fn installs_a_checked_release() {
    let machine = Machine::new("Linux", "x86_64");
    let run = machine.install(&[("KD_RELEASE_BASE", &release(VERSION, LINUX_X64))]);

    assert!(run.ok, "{run:?}");
    assert_eq!(run.err, "");
    assert!(run.out.contains("Checksum matches"), "{run:?}");
    assert!(run.out.contains("kd login claude"), "{run:?}");

    let kd = machine.installed();
    let mode = fs::metadata(&kd).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    let output = Command::new(&kd).output().unwrap();
    assert_eq!(output.stdout, format!("kd for {LINUX_X64}\n").as_bytes());
    // The staging file is gone.
    assert_eq!(names_in(kd.parent().unwrap()), ["kd"]);
}

#[test]
fn knows_every_target() {
    for (os, arch, target) in [
        ("Linux", "amd64", LINUX_X64),
        ("Linux", "aarch64", "aarch64-unknown-linux-musl"),
        ("Darwin", "x86_64", "x86_64-apple-darwin"),
        ("Darwin", "arm64", "aarch64-apple-darwin"),
    ] {
        let machine = Machine::new(os, arch);
        let run = machine.install(&[("KD_RELEASE_BASE", &release(VERSION, target))]);
        assert!(run.ok, "{target}: {run:?}");
    }
}

#[test]
fn sees_through_rosetta() {
    let machine = Machine::new("Darwin", "x86_64");
    machine.tool("sysctl", "echo 1");
    let base = release(VERSION, "aarch64-apple-darwin");
    let run = machine.install(&[("KD_RELEASE_BASE", &base)]);
    assert!(run.ok, "{run:?}");
}

#[test]
fn replaces_an_older_kd() {
    let machine = Machine::new("Linux", "x86_64");
    fs::create_dir_all(machine.installed().parent().unwrap()).unwrap();
    fs::write(machine.installed(), "old").unwrap();

    let run = machine.install(&[("KD_RELEASE_BASE", &release(VERSION, LINUX_X64))]);

    assert!(run.ok, "{run:?}");
    assert_ne!(fs::read(machine.installed()).unwrap(), b"old");
}

#[test]
fn version_and_directory_can_be_chosen() {
    let machine = Machine::new("Linux", "x86_64");
    let dir = machine.path("somewhere else");
    let run = machine.install(&[
        ("KD_RELEASE_BASE", &release("v12.3.45", LINUX_X64)),
        ("KD_VERSION", "v12.3.45"),
        ("KD_INSTALL_DIR", dir.to_str().unwrap()),
    ]);
    assert!(run.ok, "{run:?}");
    assert!(dir.join("kd").is_file());
    assert!(!machine.installed().exists());
}

#[test]
fn refuses_a_tampered_download() {
    let name = format!("kd-{LINUX_X64}.tar.gz");
    let base = serve(HashMap::from([
        (format!("/{VERSION}/{name}"), (200, tarball("evil"))),
        (
            format!("/{VERSION}/{name}.sha256"),
            (200, checksum(b"the real one", &name)),
        ),
    ]));
    let machine = Machine::new("Linux", "x86_64");
    // Even with a compiler at hand: a mismatch is an alarm, not a reason to try another way.
    fake_builder(&machine, "cargo");
    machine.tool("rustup", "exit 0");

    let run = machine.install(&[
        ("KD_RELEASE_BASE", &base),
        ("KD_REPO_URL", &source_repo(&machine, Some(VERSION))),
    ]);

    assert!(!run.ok);
    assert!(run.err.contains("checksum mismatch"), "{run:?}");
    assert!(!machine.installed().exists());
    assert!(!machine.path("builder.log").exists());
}

#[test]
fn refuses_a_release_without_a_usable_checksum() {
    let name = format!("kd-{LINUX_X64}.tar.gz");
    let archive = (format!("/{VERSION}/{name}"), (200, tarball("kd")));
    let sum = format!("/{VERSION}/{name}.sha256");
    for (files, message) in [
        (vec![archive.clone()], "no checksum"),
        (
            vec![archive.clone(), (sum.clone(), (200, Vec::new()))],
            "not readable",
        ),
        (
            vec![archive, (sum, (200, b"<html>hello</html>".to_vec()))],
            "not readable",
        ),
    ] {
        let machine = Machine::new("Linux", "x86_64");
        let base = serve(files.into_iter().collect());
        let run = machine.install(&[("KD_RELEASE_BASE", &base)]);
        assert!(!run.ok);
        assert!(run.err.contains(message), "{run:?}");
        assert!(!machine.installed().exists());
    }
}

#[test]
fn refuses_a_binary_that_does_not_run() {
    let name = format!("kd-{LINUX_X64}.tar.gz");
    let dir = tempfile::tempdir().unwrap();
    write_script(&dir.path().join("kd"), "exit 1");
    let file = dir.path().join("a.tar.gz");
    run_ok(
        Command::new("tar")
            .arg("-czf")
            .arg(&file)
            .arg("-C")
            .arg(dir.path())
            .arg("kd"),
    );
    let archive = fs::read(file).unwrap();
    let sum = checksum(&archive, &name);
    let base = serve(HashMap::from([
        (format!("/{VERSION}/{name}"), (200, archive)),
        (format!("/{VERSION}/{name}.sha256"), (200, sum)),
    ]));

    let machine = Machine::new("Linux", "x86_64");
    let run = machine.install(&[("KD_RELEASE_BASE", &base)]);

    assert!(!run.ok);
    assert!(run.err.contains("does not run"), "{run:?}");
    assert!(names_in(machine.installed().parent().unwrap()).is_empty());
}

#[test]
fn rejects_bad_versions() {
    let machine = Machine::new("Linux", "x86_64");
    for version in [
        "0.1.0",
        "latest",
        "v1.2",
        "v1.2.3.4",
        "v1..2",
        "v1.2.",
        "v1.2.3-rc1",
        "v1.2.3/../../x",
        "v1.2.3\nv1.2.3",
        "v$(id).0.0",
        "--help",
    ] {
        let run = machine.install(&[("KD_VERSION", version)]);
        assert!(!run.ok, "{version} was accepted");
        assert!(run.err.contains("KD_VERSION is not a version"), "{run:?}");
    }
}

#[test]
fn rejects_places_it_cannot_install_to() {
    let machine = Machine::new("Linux", "x86_64");
    let base = release(VERSION, LINUX_X64);

    let run = machine.install(&[("KD_INSTALL_DIR", "~/bin")]);
    assert!(run.err.contains("absolute path"), "{run:?}");

    let run = machine.install(&[("HOME", "")]);
    assert!(run.err.contains("HOME is not set"), "{run:?}");

    fs::create_dir_all(machine.installed()).unwrap();
    let run = machine.install(&[("KD_RELEASE_BASE", &base)]);
    assert!(!run.ok);
    assert!(run.err.contains("is a directory"), "{run:?}");
}

#[test]
fn says_no_to_systems_without_a_build() {
    for (os, arch, message) in [
        ("FreeBSD", "x86_64", "does not run on FreeBSD"),
        ("MINGW64_NT-10.0", "x86_64", "WSL"),
        ("Linux", "riscv64", "riscv64"),
    ] {
        let run = Machine::new(os, arch).install(&[]);
        assert!(!run.ok);
        assert!(run.err.contains(message), "{run:?}");
    }
}

#[test]
fn only_downloads_over_https() {
    let machine = Machine::new("Linux", "x86_64");
    for base in [
        "http://example.invalid",
        "ftp://example.invalid",
        "file:///etc",
    ] {
        let run = machine.install(&[("KD_RELEASE_BASE", base)]);
        assert!(!run.ok);
        assert!(run.err.contains("anything but https"), "{run:?}");
    }
}

#[test]
fn a_network_error_is_not_a_missing_release() {
    let machine = Machine::new("Linux", "x86_64");
    fake_builder(&machine, "cargo");
    machine.tool("rustup", "exit 0");
    let repo = source_repo(&machine, None);
    let broken = serve(HashMap::from([(
        format!("/{VERSION}/kd-{LINUX_X64}.tar.gz"),
        (403, Vec::new()),
    )]));

    // Nothing listens on port 1.
    for (base, message) in [
        ("http://127.0.0.1:1", "the download failed"),
        (&broken, "answered 403"),
    ] {
        let run = machine.install(&[("KD_RELEASE_BASE", base), ("KD_REPO_URL", &repo)]);
        assert!(!run.ok);
        assert!(run.err.contains(message), "{run:?}");
        assert!(!machine.path("builder.log").exists());
    }
}

#[test]
fn builds_the_tag_when_there_is_no_release() {
    let machine = Machine::new("Linux", "x86_64");
    fake_builder(&machine, "cargo");
    machine.tool("rustup", "exit 0");
    let repo = source_repo(&machine, Some(VERSION));

    let run = machine.install(&[("KD_RELEASE_BASE", &no_release()), ("KD_REPO_URL", &repo)]);

    assert!(run.ok, "{run:?}");
    assert!(!run.out.contains("master"), "{run:?}");
    assert!(run.out.contains("kd from source"), "{run:?}");
    let call = fs::read_to_string(machine.path("builder.log")).unwrap();
    assert!(call.starts_with("build --release --locked "), "{call}");
    assert!(machine.installed().is_file());
}

#[test]
fn builds_master_and_says_so_when_there_is_no_tag() {
    let machine = Machine::new("Linux", "x86_64");
    fake_builder(&machine, "cargo");
    machine.tool("rustup", "exit 0");
    let repo = source_repo(&machine, None);
    let base = no_release();

    let run = machine.install(&[("KD_RELEASE_BASE", &base), ("KD_REPO_URL", &repo)]);
    assert!(run.ok, "{run:?}");
    assert!(run.out.contains("this is master"), "{run:?}");

    // Asking for a version by name never gets something else.
    let run = machine.install(&[
        ("KD_RELEASE_BASE", &base),
        ("KD_REPO_URL", &repo),
        ("KD_VERSION", "v9.9.9"),
    ]);
    assert!(!run.ok);
    assert!(run.err.contains("there is no kd v9.9.9"), "{run:?}");
}

#[test]
fn builds_with_mise_when_there_is_no_rustup() {
    let machine = Machine::new("Linux", "x86_64");
    fake_builder(&machine, "mise");
    let repo = source_repo(&machine, Some(VERSION));

    let run = machine.install(&[("KD_RELEASE_BASE", &no_release()), ("KD_REPO_URL", &repo)]);

    assert!(run.ok, "{run:?}");
    let call = fs::read_to_string(machine.path("builder.log")).unwrap();
    assert!(
        call.starts_with("exec rust@1.2.3 -- cargo build --release --locked "),
        "{call}"
    );
}

#[test]
fn explains_what_a_source_build_needs() {
    let machine = Machine::new("Linux", "x86_64");
    let base = no_release();

    let run = machine.install(&[("KD_RELEASE_BASE", &base)]);
    assert!(!run.ok);
    assert!(run.err.contains("needs cargo"), "{run:?}");
    assert!(run.err.contains("https://rustup.rs"), "{run:?}");

    machine.remove_tool("git");
    let run = machine.install(&[("KD_RELEASE_BASE", &base)]);
    assert!(run.err.contains("needs git and cargo"), "{run:?}");
}

#[test]
fn a_failed_build_installs_nothing() {
    let machine = Machine::new("Linux", "x86_64");
    machine.tool("cargo", "exit 101");
    machine.tool("rustup", "exit 0");
    let repo = source_repo(&machine, Some(VERSION));

    let run = machine.install(&[("KD_RELEASE_BASE", &no_release()), ("KD_REPO_URL", &repo)]);

    assert!(!run.ok);
    assert!(run.err.contains("the build failed"), "{run:?}");
    assert!(!machine.installed().exists());
}

#[test]
fn path_advice_fits_the_shell() {
    let machine = Machine::new("Linux", "x86_64");
    let base = release(VERSION, LINUX_X64);
    for (shell, advice) in [
        ("/bin/zsh", ">> ~/.zshrc"),
        ("/usr/bin/bash", ">> ~/.bashrc"),
        ("/opt/fish", "fish_add_path"),
        ("/bin/dash", "export PATH="),
    ] {
        let run = machine.install(&[("KD_RELEASE_BASE", &base), ("SHELL", shell)]);
        assert!(run.out.contains(advice), "{shell}: {run:?}");
    }

    let bin = machine.path("bin");
    let run = machine.install(&[
        ("KD_RELEASE_BASE", &base),
        ("KD_INSTALL_DIR", bin.to_str().unwrap()),
    ]);
    assert!(run.ok, "{run:?}");
    assert!(!run.out.contains("not on your PATH"), "{run:?}");
}

#[test]
fn half_a_script_does_nothing() {
    let machine = Machine::new("Linux", "x86_64");
    let script = fs::read_to_string(repo_file("install.sh")).unwrap();
    let body = script.strip_suffix("main \"$@\"\n").unwrap();
    let part = machine.path("part.sh");

    let cuts = (0..body.len()).step_by(body.len() / 40).chain([body.len()]);
    for cut in cuts {
        fs::write(&part, &body.as_bytes()[..cut]).unwrap();
        let output = machine.command(&part).output().unwrap();
        assert_eq!(output.stdout, b"", "cut at byte {cut}");
        assert!(names_in(&machine.path("home")).is_empty());
        assert!(names_in(&machine.path("tmp")).is_empty());
    }
}

#[test]
fn plain_output_without_a_terminal() {
    let machine = Machine::new("Linux", "x86_64");
    let base = release(VERSION, LINUX_X64);
    let run = machine.install(&[("KD_RELEASE_BASE", &base), ("TERM", "xterm-256color")]);
    assert!(run.ok);
    assert!(!run.out.contains('\u{1b}'), "{run:?}");
}
