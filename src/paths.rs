//! Every directory kd reads or writes, resolved once so tests can point it at a sandbox.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Resolved locations. Nothing else in kd reads `HOME` or the XDG variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The user's home directory.
    pub home: PathBuf,
    /// kd's own config directory, normally `~/.config/kd`.
    pub config: PathBuf,
    /// kd's own data directory, normally `~/.local/share/kd`.
    pub data: PathBuf,
    /// `CLAUDE_CONFIG_DIR` or `~/.claude`.
    pub claude: PathBuf,
    /// `CODEX_HOME` or `~/.codex`.
    pub codex: PathBuf,
    /// The directory kd was started in.
    pub project: PathBuf,
}

impl Paths {
    /// Builds the paths from an environment lookup.
    pub fn resolve(project: &Path, var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let dir = |key: &str| {
            var(key)
                .filter(|v| Path::new(v).is_absolute())
                .map(PathBuf::from)
        };
        let home = dir("HOME").context("HOME is not set to an absolute path")?;
        Ok(Self {
            config: dir("XDG_CONFIG_HOME")
                .unwrap_or_else(|| home.join(".config"))
                .join("kd"),
            data: dir("XDG_DATA_HOME")
                .unwrap_or_else(|| home.join(".local/share"))
                .join("kd"),
            claude: dir("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")),
            codex: dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
            project: project.to_path_buf(),
            home,
        })
    }

    /// A self-contained layout under one directory, for tests.
    #[must_use]
    pub fn sandbox(root: &Path) -> Self {
        let home = root.join("home");
        Self {
            config: home.join(".config/kd"),
            data: home.join(".local/share/kd"),
            claude: home.join(".claude"),
            codex: home.join(".codex"),
            project: root.join("project"),
            home,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_hang_off_home() {
        let paths = Paths::resolve(Path::new("/work"), |key| {
            (key == "HOME").then(|| "/home/budi".to_string())
        })
        .unwrap();
        assert_eq!(paths.config, Path::new("/home/budi/.config/kd"));
        assert_eq!(paths.data, Path::new("/home/budi/.local/share/kd"));
        assert_eq!(paths.claude, Path::new("/home/budi/.claude"));
        assert_eq!(paths.codex, Path::new("/home/budi/.codex"));
    }

    #[test]
    fn overrides_win_and_relative_ones_are_ignored() {
        let paths = Paths::resolve(Path::new("/work"), |key| {
            Some(
                match key {
                    "HOME" => "/h",
                    "CODEX_HOME" => "/c",
                    "XDG_CONFIG_HOME" => "relative",
                    _ => return None,
                }
                .to_string(),
            )
        })
        .unwrap();
        assert_eq!(paths.codex, Path::new("/c"));
        assert_eq!(paths.config, Path::new("/h/.config/kd"));
    }

    #[test]
    fn missing_home_is_an_error() {
        assert!(Paths::resolve(Path::new("/"), |_| None).is_err());
    }
}
