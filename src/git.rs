//! Git plumbing: snapshots to undo to, and private worktrees for workers.
//!
//! Snapshots are commits built through a temporary index, so the user's own index, HEAD and
//! branches never move.

use std::{
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};

use crate::process::start;

/// A git work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// Top of the work tree.
    pub top: PathBuf,
    /// The directory kd runs in, relative to `top`.
    pub prefix: PathBuf,
}

/// A finished worker's changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub base: String,
    pub tip: String,
    /// `git diff --stat` of the two.
    pub stat: String,
    /// Changed paths, relative to the top of the work tree.
    pub files: Vec<PathBuf>,
}

impl Repo {
    /// Finds the repository around `dir`, if there is one.
    #[must_use]
    pub fn find(dir: &Path) -> Option<Self> {
        let top = run(dir, ["rev-parse", "--show-toplevel"]).ok()?;
        let prefix = run(dir, ["rev-parse", "--show-prefix"]).ok()?;
        Some(Self {
            top: top.into(),
            prefix: prefix.into(),
        })
    }

    /// Records the work tree, uncommitted and untracked files included, as a commit under `name`.
    pub fn snapshot(&self, name: &str) -> Result<String> {
        let scratch = tempfile::tempdir().context("no temporary directory")?;
        let index = scratch.path().join("index");
        // Starting from the real index keeps its stat cache, so large repositories stay fast.
        let real = run(
            &self.top,
            ["rev-parse", "--path-format=absolute", "--git-path", "index"],
        )?;
        if Path::new(&real).exists() {
            fs::copy(&real, &index).context("could not copy the git index")?;
        }
        let with_index = |args: &[&str]| {
            output(
                git(&self.top).env("GIT_INDEX_FILE", &index).args(args),
                None,
            )
        };
        with_index(&["add", "--all", "--", "."])?;
        let tree = with_index(&["write-tree"])?;
        let mut args = vec!["commit-tree", &tree, "-m", "kd snapshot"];
        let head = run(&self.top, ["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
        if let Some(head) = &head {
            args.extend(["-p", head]);
        }
        let commit = output(
            git(&self.top)
                .envs([
                    ("GIT_AUTHOR_NAME", "kd"),
                    ("GIT_AUTHOR_EMAIL", "kd@localhost"),
                    ("GIT_COMMITTER_NAME", "kd"),
                    ("GIT_COMMITTER_EMAIL", "kd@localhost"),
                ])
                .args(args),
            None,
        )?;
        // A ref keeps garbage collection away from it.
        run(&self.top, ["update-ref", name, &commit])?;
        Ok(commit)
    }

    /// Makes the work tree match `target`. Returns how many files changed.
    pub fn restore(&self, target: &str, current: &str) -> Result<usize> {
        let changed = raw(
            git(&self.top).args([
                "diff",
                "--name-status",
                "--no-renames",
                "--no-ext-diff",
                "-z",
                current,
                target,
            ]),
            None,
        )?;
        let fields: Vec<&str> = changed
            .split('\0')
            .filter(|field| !field.is_empty())
            .collect();
        let mut bring_back = String::new();
        let mut count = 0;
        for pair in fields.as_chunks::<2>().0 {
            count += 1;
            if pair[0] == "D" {
                let file = self.top.join(pair[1]);
                fs::remove_file(&file)
                    .with_context(|| format!("could not remove {}", file.display()))?;
            } else {
                bring_back.push_str(pair[1]);
                bring_back.push('\0');
            }
        }
        if !bring_back.is_empty() {
            let scratch = tempfile::tempdir().context("no temporary directory")?;
            let index = scratch.path().join("index");
            let with_index = |args: &[&str], input| {
                output(
                    git(&self.top).env("GIT_INDEX_FILE", &index).args(args),
                    input,
                )
            };
            with_index(&["read-tree", target], None)?;
            with_index(
                &["checkout-index", "--force", "-z", "--stdin"],
                Some(&bring_back),
            )?;
        }
        Ok(count)
    }

    /// Checks `commit` out into a new private worktree.
    pub fn add_worktree(&self, path: &Path, commit: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        run(
            &self.top,
            [
                OsStr::new("worktree"),
                "add".as_ref(),
                "--detach".as_ref(),
                path.as_os_str(),
                commit.as_ref(),
            ],
        )?;
        Ok(Self {
            top: path.to_path_buf(),
            prefix: self.prefix.clone(),
        })
    }

    /// Removes a worktree kd made. Its snapshots stay.
    pub fn remove_worktree(&self, path: &Path) -> Result<()> {
        run(
            &self.top,
            [
                OsStr::new("worktree"),
                "remove".as_ref(),
                "--force".as_ref(),
                path.as_os_str(),
            ],
        )
        .map(drop)
    }

    /// The directory inside this work tree that matches the one kd runs in.
    #[must_use]
    pub fn workdir(&self) -> PathBuf {
        self.top.join(&self.prefix)
    }

    /// Describes what changed between two snapshots. `None` when nothing did.
    pub fn compare(&self, base: &str, tip: &str) -> Result<Option<Patch>> {
        let diff = |format: &[&str]| {
            raw(
                git(&self.top).arg("diff").args(format).args([
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-color",
                    base,
                    tip,
                ]),
                None,
            )
        };
        let files: Vec<PathBuf> = diff(&["--name-only", "-z"])?
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(PathBuf::from)
            .collect();
        if files.is_empty() {
            return Ok(None);
        }
        let stat = diff(&["--stat"])?.trim_end().to_string();
        Ok(Some(Patch {
            base: base.into(),
            tip: tip.into(),
            stat,
            files,
        }))
    }

    /// Names of the refs under a prefix, without the prefix.
    #[must_use]
    pub fn refs(&self, prefix: &str) -> Vec<String> {
        run(
            &self.top,
            ["for-each-ref", "--format=%(refname)", &format!("{prefix}*")],
        )
        .unwrap_or_default()
        .lines()
        .filter_map(|name| name.strip_prefix(prefix).map(str::to_string))
        .collect()
    }

    /// Forgets a ref kd made.
    pub fn delete_ref(&self, name: &str) -> Result<()> {
        run(&self.top, ["update-ref", "-d", name]).map(drop)
    }

    /// Applies a patch to the work tree. All of it, or nothing.
    pub fn apply(&self, patch: &Patch) -> Result<()> {
        let diff = output_bytes(
            git(&self.top).args([
                "diff",
                "--binary",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                &patch.base,
                &patch.tip,
            ]),
            None,
        )?;
        output_bytes(
            git(&self.top).args(["apply", "--whitespace=nowarn", "-"]),
            Some(&diff),
        )
        .map(drop)
    }

    /// The branch that is checked out, or `None` between branches.
    #[must_use]
    pub fn branch(&self) -> Option<String> {
        run(&self.top, ["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()
    }

    /// `git diff --stat` against HEAD, plus untracked files.
    pub fn summary(&self) -> Result<String> {
        let stat = raw(
            git(&self.top).args(["diff", "--stat", "--no-ext-diff", "--no-color", "HEAD"]),
            None,
        )?;
        let new = raw(
            git(&self.top).args(["ls-files", "--others", "--exclude-standard"]),
            None,
        )?;
        let new: Vec<_> = new.lines().map(|file| format!(" {file} (new)")).collect();
        let text = format!("{}\n{}", stat.trim_end(), new.join("\n"));
        Ok(if text.trim().is_empty() {
            "No changes.".into()
        } else {
            text.trim_matches('\n').into()
        })
    }
}

/// Git that runs none of the repository's hooks and never prompts.
fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.quotePath=false",
            "-c",
            "core.fsmonitor=false",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C");
    // kd may itself be started from a git hook.
    for key in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        command.env_remove(key);
    }
    command
}

fn run<S: AsRef<OsStr>>(dir: &Path, args: impl IntoIterator<Item = S>) -> Result<String> {
    output(git(dir).args(args), None)
}

fn output(command: &mut Command, input: Option<&str>) -> Result<String> {
    raw(command, input).map(|text| text.trim().to_string())
}

fn raw(command: &mut Command, input: Option<&str>) -> Result<String> {
    output_bytes(command, input.map(str::as_bytes))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn output_bytes(command: &mut Command, input: Option<&[u8]>) -> Result<Vec<u8>> {
    let command = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = start(command).context("git is not installed")?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // git explains itself on stderr when it stops reading early.
        let _ = stdin.write_all(input);
    }
    let output = child.wait_with_output().context("git did not finish")?;
    if !output.status.success() {
        bail!("git: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output.stdout)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A repository with one commit holding `a.txt` and `sub/b.txt`.
    pub fn repo(dir: &Path) -> Repo {
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        fs::write(dir.join("sub/b.txt"), "bee\n").unwrap();
        fs::write(dir.join(".gitignore"), "secret\n").unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.test",
                "commit",
                "-qm",
                "init",
            ],
        ] {
            run(dir, args).unwrap();
        }
        Repo::find(dir).unwrap()
    }

    fn read(dir: &Path, name: &str) -> String {
        fs::read_to_string(dir.join(name)).unwrap_or_else(|_| "gone".into())
    }

    #[test]
    fn undo_brings_files_back_and_leaves_git_state_alone() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        fs::write(dir.path().join("a.txt"), "uncommitted\n").unwrap();
        fs::write(dir.path().join("secret"), "s").unwrap();
        run(dir.path(), ["add", "a.txt"]).unwrap();
        let status = run(dir.path(), ["status", "--porcelain"]).unwrap();
        let before = repo.snapshot("refs/kd/test/1").unwrap();
        fs::write(dir.path().join("a.txt"), "agent\n").unwrap();
        fs::write(dir.path().join("new ü.txt"), "x").unwrap();
        fs::remove_file(dir.path().join("sub/b.txt")).unwrap();
        fs::write(dir.path().join("secret"), "changed").unwrap();
        let after = repo.snapshot("refs/kd/test/2").unwrap();
        assert_eq!(repo.restore(&before, &after).unwrap(), 3);
        assert_eq!(read(dir.path(), "a.txt"), "uncommitted\n");
        assert_eq!(read(dir.path(), "sub/b.txt"), "bee\n");
        assert_eq!(read(dir.path(), "new ü.txt"), "gone");
        assert_eq!(read(dir.path(), "secret"), "changed");
        assert_eq!(run(dir.path(), ["status", "--porcelain"]).unwrap(), status);
        // And forward again.
        assert_eq!(repo.restore(&after, &before).unwrap(), 3);
        assert_eq!(read(dir.path(), "a.txt"), "agent\n");
    }

    #[test]
    fn workers_start_from_uncommitted_edits_and_return_a_patch() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("p");
        repo(&project);
        let repo = Repo::find(&project.join("sub")).unwrap();
        assert_eq!(repo.prefix, Path::new("sub/"));
        fs::write(project.join("a.txt"), "wip\n").unwrap();
        // Hooks of the repository must not run.
        fs::write(
            project.join(".git/hooks/post-checkout"),
            "#!/bin/sh\ntouch HOOKED\n",
        )
        .unwrap();
        let base = repo.snapshot("refs/kd/t/base").unwrap();
        let tree = repo.add_worktree(&dir.path().join("w/one"), &base).unwrap();
        assert_eq!(read(&tree.top, "a.txt"), "wip\n");
        assert_eq!(
            repo.compare(&base, &tree.snapshot("refs/kd/t/same").unwrap())
                .unwrap(),
            None
        );
        fs::write(tree.workdir().join("c.bin"), [0u8, 159, 146, 150]).unwrap();
        fs::write(tree.top.join("a.txt"), "wip\nmore\n").unwrap();
        let tip = tree.snapshot("refs/heads/kd/t").unwrap();
        repo.remove_worktree(&tree.top).unwrap();
        assert!(!tree.top.exists());
        let patch = repo.compare(&base, &tip).unwrap().unwrap();
        assert!(patch.stat.contains("c.bin"));
        repo.apply(&patch).unwrap();
        assert_eq!(read(&project, "a.txt"), "wip\nmore\n");
        assert_eq!(
            fs::read(project.join("sub/c.bin")).unwrap(),
            [0u8, 159, 146, 150]
        );
        // A conflict changes nothing.
        fs::remove_file(project.join("sub/c.bin")).unwrap();
        fs::write(project.join("a.txt"), "other\n").unwrap();
        assert!(repo.apply(&patch).is_err());
        assert!(!project.join("sub/c.bin").exists());
    }

    #[test]
    fn summaries_list_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        assert_eq!(repo.summary().unwrap(), "No changes.");
        fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        fs::write(dir.path().join("n.txt"), "two\n").unwrap();
        let text = repo.summary().unwrap();
        assert!(
            text.contains("a.txt | 2") && text.contains("n.txt (new)"),
            "{text}"
        );
    }

    #[test]
    fn works_before_the_first_commit_and_not_outside_git() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Repo::find(dir.path()), None);
        run(dir.path(), ["init", "-q"]).unwrap();
        fs::write(dir.path().join("x"), "1").unwrap();
        let repo = Repo::find(dir.path()).unwrap();
        assert!(repo.snapshot("refs/kd/t/1").is_ok());
        assert!(repo.restore("nope", "nada").is_err());
    }
}
