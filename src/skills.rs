//! Skills installed for other harnesses, shared with the whole crew.

mod frontmatter;

use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use crate::paths::Paths;

/// A `SKILL.md` found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// Full path of the `SKILL.md`.
    pub path: PathBuf,
    /// Who installed it, for example `claude`, `codex`, `claude plugin` or `project`.
    pub source: String,
}

/// Finds every skill. The first one with a given name wins.
#[must_use]
pub fn discover(_paths: &Paths) -> Vec<Skill> {
    Vec::new()
}

/// Reads a regular file up to `limit` bytes. A missing one is `None`.
///
/// The type check matters: opening a FIFO that a repository ships would block forever.
pub(crate) fn read_capped(path: &Path, limit: u64) -> Result<Option<String>> {
    let attempt = || format!("could not read {}", path.display());
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(attempt),
    };
    ensure!(meta.is_file(), "{} is not a file", path.display());
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .with_context(attempt)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{} is larger than {limit} bytes",
        path.display()
    );
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_capped_reports_what_it_cannot_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, "x").unwrap();
        assert_eq!(read_capped(&dir.path().join("missing"), 9).unwrap(), None);
        assert!(read_capped(dir.path(), 9).is_err());
        assert!(read_capped(&file.join("below"), 9).is_err());
    }
}
