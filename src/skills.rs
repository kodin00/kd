//! Skills installed for other harnesses, shared with the whole crew.

mod frontmatter;

use std::path::PathBuf;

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
