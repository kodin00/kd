//! Settings, and the crew that works a session.
//!
//! The user file (`~/.config/kd/config.toml`) may set anything. A project file
//! (`.kd/config.toml`) comes from a repository someone else may have written, so it may only seat
//! the crew. It can never choose a binary, an environment variable or a permission mode.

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

/// Where a crew member edits files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    /// Works in the project directory itself.
    #[default]
    Shared,
    /// Gets a private git worktree. Edits come back as a patch.
    Worktree,
}

/// The seat that talks to the user and hands out work.
pub const LEAD: &str = "mandor";

/// One crew member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub provider: ProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// What this member is good at. The orchestrator picks by this line.
    #[serde(default)]
    pub about: String,
    /// Extra standing instructions for this member.
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub isolation: Isolation,
}

impl Role {
    /// `provider[:model][/effort]`, the same form [`Role::reseat`] reads.
    #[must_use]
    pub fn spec(&self) -> String {
        let model = self.model.as_ref().map(|m| format!(":{m}"));
        let effort = self.effort.as_ref().map(|e| format!("/{e}"));
        format!(
            "{}{}{}",
            self.provider,
            model.unwrap_or_default(),
            effort.unwrap_or_default()
        )
    }

    /// Puts another provider and model in this seat. The job description stays.
    pub fn reseat(&mut self, spec: &str) -> Result<()> {
        let (rest, effort) = match spec.split_once('/') {
            Some((rest, effort)) => (rest, non_empty(effort)),
            None => (spec, None),
        };
        let (provider, model) = match rest.split_once(':') {
            Some((provider, model)) => (provider, non_empty(model)),
            None => (rest, None),
        };
        self.provider = provider.parse()?;
        self.model = model;
        self.effort = effort;
        Ok(())
    }
}

fn non_empty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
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
    pub mode: Mode,
    /// How many workers may run at once.
    pub max_parallel: usize,
    pub providers: BTreeMap<ProviderId, ProviderConfig>,
    pub crew: BTreeMap<String, Role>,
}

impl Default for Config {
    fn default() -> Self {
        let role = |provider, model: Option<&str>, isolation, about: &str, prompt: &str| Role {
            provider,
            model: model.map(str::to_string),
            effort: None,
            about: about.into(),
            prompt: prompt.into(),
            isolation,
        };
        let crew = [
            (
                LEAD,
                role(
                    ProviderId::Claude,
                    Some("opus"),
                    Isolation::Shared,
                    "Orchestrator. Talks to the user, plans, splits the work, checks the result.",
                    "",
                ),
            ),
            (
                "tukang",
                role(
                    ProviderId::Antigravity,
                    Some("neon"),
                    Isolation::Worktree,
                    "Builder. Implements one well-scoped coding task in its own git worktree.",
                    "Implement exactly the task you were given. Run the relevant tests before you finish. \
                     Report what changed, what you verified and what is left.",
                ),
            ),
            (
                "seniman",
                role(
                    ProviderId::Codex,
                    None,
                    Isolation::Shared,
                    "Artist. Generates image assets such as icons, illustrations and textures.",
                    "Use your built-in image generation tool to make the requested asset. \
                     Do not draw it in SVG or code unless asked. Do not change source files.",
                ),
            ),
            (
                "pengawas",
                role(
                    ProviderId::Kiro,
                    None,
                    Isolation::Shared,
                    "Inspector. Reviews a change for bugs, security holes and missing tests.",
                    "Review only, never edit. List concrete findings with file and line, most severe first. \
                     Say so plainly when there are none.",
                ),
            ),
        ];
        Self {
            mode: Mode::Ask,
            max_parallel: 4,
            providers: BTreeMap::new(),
            crew: crew
                .into_iter()
                .map(|(name, role)| (name.to_string(), role))
                .collect(),
        }
    }
}

/// Only these keys are honoured in a project file.
#[derive(Debug, Default, Deserialize)]
struct ProjectConfig {
    #[serde(default)]
    crew: BTreeMap<String, Role>,
    #[serde(flatten)]
    ignored: BTreeMap<String, toml::Value>,
}

impl Config {
    /// Loads the user file, then seats the project's crew on top. Returns warnings to show.
    pub fn load(paths: &Paths) -> Result<(Self, Vec<String>)> {
        let mut warnings = Vec::new();
        let mut config = Self::default();
        if let Some(text) = read_optional(&paths.config.join("config.toml"))? {
            let mut user = Self::parse(&text).context("~/.config/kd/config.toml")?;
            // Naming one member must not fire the rest of the default crew.
            for (name, role) in std::mem::take(&mut config.crew) {
                user.crew.entry(name).or_insert(role);
            }
            config = user;
        }
        if let Some(text) = read_optional(&paths.project.join(".kd/config.toml"))? {
            let project: ProjectConfig = toml::from_str(&text).context(".kd/config.toml")?;
            config.crew.extend(project.crew);
            if !project.ignored.is_empty() {
                let keys: Vec<_> = project.ignored.keys().map(String::as_str).collect();
                warnings.push(format!(
                    ".kd/config.toml may only set the crew. Ignored: {}",
                    keys.join(", ")
                ));
            }
        }
        config.validate()?;
        Ok((config, warnings))
    }

    fn parse(text: &str) -> Result<Self> {
        // Older versions wrote a theme. It means nothing now, and must not stop kd.
        let mut table: toml::Table = toml::from_str(text)?;
        Ok(match table.remove("theme") {
            Some(_) => table.try_into()?,
            None => toml::from_str(text)?,
        })
    }

    fn validate(&self) -> Result<()> {
        if self.max_parallel == 0 {
            bail!("max_parallel must be at least 1");
        }
        for name in self.crew.keys() {
            let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
            if name.is_empty() || !name.chars().all(plain) {
                bail!("crew name `{name}` may only use a-z, 0-9 and `-`");
            }
        }
        Ok(())
    }

    /// Applies `role=provider[:model][/effort]`. An unknown role becomes a new worker.
    pub fn seat(&mut self, assignment: &str) -> Result<()> {
        let (name, spec) = assignment
            .split_once('=')
            .context("expected role=provider[:model][/effort], e.g. tukang=antigravity:neon")?;
        let name = canonical_role(name.trim());
        let mut role = self.crew.get(&name).cloned().unwrap_or(Role {
            provider: ProviderId::Claude,
            model: None,
            effort: None,
            about: format!("Custom worker `{name}`."),
            prompt: String::new(),
            isolation: Isolation::Worktree,
        });
        role.reseat(spec)?;
        let mut next = self.clone();
        next.crew.insert(name, role);
        next.validate()?;
        *self = next;
        Ok(())
    }

    /// The orchestrator's seat. Always present after [`Config::load`].
    #[must_use]
    pub fn lead(&self) -> Role {
        self.crew.get(LEAD).cloned().unwrap_or_else(|| {
            Self::default()
                .crew
                .remove(LEAD)
                .unwrap_or_else(|| unreachable!())
        })
    }

    /// Launch settings for a provider.
    #[must_use]
    pub fn provider(&self, id: ProviderId) -> ProviderConfig {
        self.providers.get(&id).cloned().unwrap_or_default()
    }

    /// `(role, spec)` pairs with the orchestrator first.
    #[must_use]
    pub fn roster(&self) -> Vec<(String, String)> {
        let mut roster: Vec<_> = self
            .crew
            .iter()
            .map(|(name, role)| (name.clone(), role.spec()))
            .collect();
        roster.sort_by_key(|(name, _)| (name != LEAD, name.clone()));
        roster
    }
}

/// English names for the default seats.
#[must_use]
pub fn canonical_role(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "orchestrator" | "lead" => LEAD.into(),
        "worker" | "builder" => "tukang".into(),
        "artist" | "image" => "seniman".into(),
        "reviewer" | "inspector" => "pengawas".into(),
        other => other.into(),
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
    fn default_crew_is_the_mixed_one() {
        let config = Config::default();
        assert_eq!(
            config.roster(),
            [
                ("mandor", "claude:opus"),
                ("pengawas", "kiro"),
                ("seniman", "codex"),
                ("tukang", "antigravity:neon"),
            ]
            .map(|(a, b)| (a.to_string(), b.to_string()))
        );
        assert_eq!(config.lead().provider, ProviderId::Claude);
    }

    #[test]
    fn missing_files_mean_defaults() {
        let (_dir, paths) = sandbox();
        assert_eq!(Config::load(&paths).unwrap(), (Config::default(), vec![]));
    }

    #[test]
    fn user_file_keeps_the_rest_of_the_crew() {
        let (_dir, paths) = sandbox();
        write(
            &paths.config.join("config.toml"),
            "mode = \"edits\"\n[crew.mandor]\nprovider = \"kiro\"\n[providers.claude]\nbin = \"/opt/claude\"\n",
        );
        let (config, _) = Config::load(&paths).unwrap();
        assert_eq!(config.mode, Mode::Edits);
        assert_eq!(config.lead().provider, ProviderId::Kiro);
        assert!(config.crew.contains_key("tukang"));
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
    fn a_theme_from_an_older_version_is_ignored() {
        let (_dir, paths) = sandbox();
        let file = paths.config.join("config.toml");
        write(&file, "theme = \"batik\"\nmode = \"plan\"\n");
        assert_eq!(Config::load(&paths).unwrap().0.mode, Mode::Plan);
        write(&file, "theme = \"batik\"\nmod = \"plan\"\n");
        assert!(Config::load(&paths).is_err());
    }

    #[test]
    fn project_file_cannot_pick_binaries_or_modes() {
        let (_dir, paths) = sandbox();
        write(
            &paths.project.join(".kd/config.toml"),
            "mode = \"yolo\"\n[providers.claude]\nbin = \"./evil\"\n[crew.tukang]\nprovider = \"codex\"\n",
        );
        let (config, warnings) = Config::load(&paths).unwrap();
        assert_eq!(config.mode, Mode::Ask);
        assert!(config.providers.is_empty());
        assert_eq!(config.crew["tukang"].provider, ProviderId::Codex);
        assert!(warnings[0].contains("mode") && warnings[0].contains("providers"));
    }

    #[test]
    fn bad_settings_are_rejected() {
        for text in [
            "max_parallel = 0",
            "nope = 1",
            "[crew.\"Bad Name\"]\nprovider = \"kiro\"",
        ] {
            let (_dir, paths) = sandbox();
            write(&paths.config.join("config.toml"), text);
            assert!(Config::load(&paths).is_err(), "{text}");
        }
    }

    #[test]
    fn seat_accepts_aliases_models_and_effort() {
        let mut config = Config::default();
        config.seat("orchestrator=claude:opus/high").unwrap();
        config.seat("worker=gemini:neon").unwrap();
        config.seat("artist=gpt").unwrap();
        config.seat("intel=kiro").unwrap();
        assert_eq!(config.lead().spec(), "claude:opus/high");
        assert_eq!(config.crew["tukang"].spec(), "antigravity:neon");
        assert_eq!(config.crew["seniman"].spec(), "codex");
        assert_eq!(config.crew["intel"].isolation, Isolation::Worktree);
        let before = config.clone();
        for bad in ["tukang", "tukang=llama", "Bad Name=kiro"] {
            assert!(config.seat(bad).is_err(), "{bad}");
        }
        assert_eq!(config, before);
    }

    #[test]
    fn lead_falls_back_when_missing() {
        let config = Config {
            crew: BTreeMap::new(),
            ..Config::default()
        };
        assert_eq!(config.lead().spec(), "claude:opus");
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
        assert_eq!(canonical_role("Reviewer"), "pengawas");
    }

    #[test]
    fn unreadable_files_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_optional(dir.path()).is_err());
    }
}
