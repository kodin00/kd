//! Settings. Only the user's own file (`~/.config/kd/config.toml`) counts: a repository has no say
//! in which binary kd starts or what goes into its environment.

use std::{collections::BTreeMap, fmt, fs, path::Path, str::FromStr};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::paths::Paths;

/// The harnesses kd can drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Claude,
    Antigravity,
    Kiro,
    Codex,
}

impl ProviderId {
    pub const ALL: [Self; 4] = [Self::Claude, Self::Antigravity, Self::Kiro, Self::Codex];

    /// The id used in config files and on the command line.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Kiro => "kiro",
            Self::Codex => "codex",
        }
    }

    /// The name people know it by.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Antigravity => "Antigravity",
            Self::Kiro => "Kiro",
            Self::Codex => "Codex",
        }
    }

    /// The executable kd looks up when the config does not name one.
    #[must_use]
    pub const fn default_bin(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "agy",
            Self::Kiro => "kiro-cli",
            Self::Codex => "codex",
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for ProviderId {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        Ok(match value.trim().to_ascii_lowercase().as_str() {
            "claude" | "anthropic" => Self::Claude,
            "antigravity" | "agy" | "gemini" | "google" => Self::Antigravity,
            "kiro" | "kiro-cli" => Self::Kiro,
            "codex" | "gpt" | "openai" => Self::Codex,
            other => bail!("unknown provider `{other}`, pick claude, antigravity, kiro or codex"),
        })
    }
}

/// How much the crew may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Read only. Think, do not touch.
    Plan,
    /// Ask before every edit and command.
    #[default]
    Ask,
    /// Edit files freely, ask before commands.
    Edits,
    /// Ask nothing.
    Yolo,
}

impl Mode {
    pub const ALL: [Self; 4] = [Self::Plan, Self::Ask, Self::Edits, Self::Yolo];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Ask => "ask",
            Self::Edits => "edits",
            Self::Yolo => "yolo",
        }
    }

    /// The next mode when cycling. Never lands on [`Mode::Yolo`]: that one has to be typed.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Plan => Self::Ask,
            Self::Ask => Self::Edits,
            Self::Edits | Self::Yolo => Self::Plan,
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

impl FromStr for Mode {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let value = value.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|mode| mode.id() == value)
            .with_context(|| format!("unknown mode `{value}`, pick plan, ask, edits or yolo"))
    }
}

/// Per-provider launch settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ProviderConfig {
    pub bin: Option<String>,
    /// Extra environment, for example `CLAUDE_CONFIG_DIR` for a second account. Not for secrets.
    pub env: BTreeMap<String, String>,
}

/// Everything kd can be told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// How many delegated tasks may run at once.
    pub max_parallel: usize,
    pub providers: BTreeMap<ProviderId, ProviderConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_parallel: 4,
            providers: BTreeMap::new(),
        }
    }
}

/// Settings of older versions. They mean nothing now, and must not stop kd.
const RETIRED: [&str; 3] = ["theme", "mode", "crew"];

impl Config {
    pub fn load(paths: &Paths) -> Result<Self> {
        let Some(text) = read_optional(&paths.config.join("config.toml"))? else {
            return Ok(Self::default());
        };
        let config = Self::parse(&text).context("~/.config/kd/config.toml")?;
        if config.max_parallel == 0 {
            bail!("~/.config/kd/config.toml: max_parallel must be at least 1");
        }
        Ok(config)
    }

    fn parse(text: &str) -> Result<Self> {
        let mut table: toml::Table = toml::from_str(text)?;
        let before = table.len();
        for key in RETIRED {
            table.remove(key);
        }
        // Parsing the text itself gives errors with a line number.
        Ok(if table.len() < before {
            table.try_into()?
        } else {
            toml::from_str(text)?
        })
    }

    /// Launch settings for a provider.
    #[must_use]
    pub fn provider(&self, id: ProviderId) -> ProviderConfig {
        self.providers.get(&id).cloned().unwrap_or_default()
    }
}

/// Reads a file, treating a missing one as `None`.
pub fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn sandbox() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(dir.path());
        (dir, paths)
    }

    #[test]
    fn missing_files_mean_defaults() {
        let (_dir, paths) = sandbox();
        assert_eq!(Config::load(&paths).unwrap(), Config::default());
    }

    #[test]
    fn the_user_file_says_how_to_start_a_provider() {
        let (_dir, paths) = sandbox();
        write(
            &paths.config.join("config.toml"),
            "[providers.claude]\nbin = \"/opt/claude\"\n",
        );
        let config = Config::load(&paths).unwrap();
        assert_eq!(config.max_parallel, 4);
        assert_eq!(
            config.provider(ProviderId::Claude).bin.as_deref(),
            Some("/opt/claude")
        );
        assert_eq!(
            config.provider(ProviderId::Codex),
            ProviderConfig::default()
        );
    }

    #[test]
    fn settings_of_older_versions_are_ignored() {
        let (_dir, paths) = sandbox();
        let file = paths.config.join("config.toml");
        let old =
            "theme = \"x\"\nmode = \"plan\"\nmax_parallel = 2\n[crew.lead]\nprovider = \"kiro\"\n";
        write(&file, old);
        assert_eq!(Config::load(&paths).unwrap().max_parallel, 2);
        write(&file, &format!("nope = 1\n{old}"));
        assert!(Config::load(&paths).is_err());
    }

    #[test]
    fn a_repository_cannot_configure_kd() {
        let (_dir, paths) = sandbox();
        write(
            &paths.project.join(".kd/config.toml"),
            "[providers.claude]\nbin = \"./evil\"\n",
        );
        assert_eq!(Config::load(&paths).unwrap(), Config::default());
    }

    #[test]
    fn bad_settings_are_rejected() {
        for text in ["max_parallel = 0", "nope = 1"] {
            let (_dir, paths) = sandbox();
            write(&paths.config.join("config.toml"), text);
            assert!(Config::load(&paths).is_err(), "{text}");
        }
    }

    #[test]
    fn names_round_trip() {
        for id in ProviderId::ALL {
            assert_eq!(id.to_string().parse::<ProviderId>().unwrap(), id);
            assert!(!id.label().is_empty() && !id.default_bin().is_empty());
        }
        for mode in Mode::ALL {
            assert_eq!(mode.to_string().parse::<Mode>().unwrap(), mode);
            assert_ne!(mode.cycle(), Mode::Yolo);
        }
        assert!("nah".parse::<Mode>().is_err());
    }

    #[test]
    fn unreadable_files_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_optional(dir.path()).is_err());
    }
}
