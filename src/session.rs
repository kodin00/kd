//! Saved sessions. The provider keeps the full conversation; kd keeps enough to find it again and
//! to brief another provider when the user switches to one of its models.

use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    config::ProviderId,
    event::{ModelInfo, Usage},
    paths::Paths,
};

const KEEP_EXCHANGES: usize = 20;
const KEEP_CHARS: usize = 4_000;

/// A model, and how hard it should think.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub model: ModelInfo,
    /// The provider's default when there is none.
    pub effort: Option<String>,
}

/// One prompt and the answer to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exchange {
    pub prompt: String,
    pub reply: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub project: PathBuf,
    /// Seconds since 1970.
    pub updated: u64,
    pub title: String,
    /// The model the user talks to.
    #[serde(default)]
    pub model: Option<Choice>,
    /// Who holds the conversation, and under which id.
    pub provider: Option<ProviderId>,
    pub native_id: Option<String>,
    /// What that conversation has cost so far. Claude Code reports running totals.
    #[serde(default)]
    pub native_cost: f64,
    pub usage: SavedUsage,
    /// The most recent exchanges, shortened.
    pub history: Vec<Exchange>,
    /// Snapshot commits taken before each prompt.
    pub checkpoints: Vec<String>,
    /// Counts every snapshot ever taken, so that ref names stay unique after an undo.
    pub snapshots: u32,
}

/// [`Usage`] as stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedUsage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    pub cost_usd: Option<f64>,
}

impl From<Usage> for SavedUsage {
    fn from(usage: Usage) -> Self {
        Self {
            input: usage.input_tokens,
            output: usage.output_tokens,
            cached: usage.cached_tokens,
            cost_usd: usage.cost_usd,
        }
    }
}

impl From<SavedUsage> for Usage {
    fn from(saved: SavedUsage) -> Self {
        Self {
            input_tokens: saved.input,
            output_tokens: saved.output,
            cached_tokens: saved.cached,
            cost_usd: saved.cost_usd,
        }
    }
}

impl Session {
    #[must_use]
    pub fn new(project: &Path) -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
            project: project.to_path_buf(),
            updated: now(),
            title: String::new(),
            model: None,
            provider: None,
            native_id: None,
            native_cost: 0.0,
            usage: SavedUsage::default(),
            history: Vec::new(),
            checkpoints: Vec::new(),
            snapshots: 0,
        }
    }

    /// Adds an exchange, dropping the oldest when there are too many.
    pub fn record(&mut self, prompt: &str, reply: &str) {
        if self.title.is_empty() {
            self.title = shorten(prompt.lines().next().unwrap_or_default(), 60);
        }
        self.history.push(Exchange {
            prompt: shorten(prompt, KEEP_CHARS),
            reply: shorten(reply, KEEP_CHARS),
        });
        let extra = self.history.len().saturating_sub(KEEP_EXCHANGES);
        self.history.drain(..extra);
    }

    /// What a model of another provider has to know to take over.
    #[must_use]
    pub fn briefing(&self) -> Option<String> {
        if self.history.is_empty() {
            return None;
        }
        let talk: Vec<_> = self
            .history
            .iter()
            .map(|turn| format!("User: {}\n\nAssistant: {}", turn.prompt, turn.reply))
            .collect();
        Some(format!(
            "You are taking over this conversation from another assistant. Recent history:\n\n{}",
            talk.join("\n\n---\n\n")
        ))
    }

    pub fn save(&mut self, paths: &Paths) -> Result<()> {
        self.updated = now();
        write_private(
            &dir(paths).join(format!("{}.json", self.id)),
            &serde_json::to_vec_pretty(self)?,
        )
    }

    /// This project's sessions, most recent first.
    #[must_use]
    pub fn list(paths: &Paths) -> Vec<Self> {
        let mut found: Vec<Self> = fs::read_dir(dir(paths))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| serde_json::from_slice(&fs::read(entry.path()).ok()?).ok())
            .filter(|session: &Self| session.project == paths.project)
            .collect();
        found.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
        found
    }

    /// Finds one of this project's sessions by the start of its id, or the latest.
    pub fn find(paths: &Paths, prefix: Option<&str>) -> Result<Self> {
        let mut found = Self::list(paths);
        let Some(prefix) = prefix else {
            return found
                .into_iter()
                .next()
                .context("no session to continue in this directory");
        };
        found.retain(|session| session.id.starts_with(prefix));
        match found.len() {
            0 => bail!("no session `{prefix}` in this directory. See `kd sessions`"),
            1 => Ok(found.remove(0)),
            _ => bail!("more than one session starts with `{prefix}`"),
        }
    }

    /// `5m ago`, for lists.
    #[must_use]
    pub fn age(&self) -> String {
        let seconds = now().saturating_sub(self.updated);
        match seconds {
            0..60 => "just now".into(),
            60..3_600 => format!("{}m ago", seconds / 60),
            3_600..86_400 => format!("{}h ago", seconds / 3_600),
            _ => format!("{}d ago", seconds / 86_400),
        }
    }
}

fn dir(paths: &Paths) -> PathBuf {
    paths.data.join("sessions")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Cuts text to `max` characters.
#[must_use]
pub fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// Writes a file only the user can read, replacing it in one step.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .with_context(|| format!("could not create {}", parent.display()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.persist(path)
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_sessions_come_back_for_their_project_only() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(root.path());
        assert!(Session::find(&paths, None).is_err());
        let mut session = Session::new(&paths.project);
        session.record("fix the bug\nplease", "done");
        session.usage = Usage {
            input_tokens: 5,
            output_tokens: 1,
            cached_tokens: 2,
            cost_usd: Some(0.1),
        }
        .into();
        session.save(&paths).unwrap();
        let mut other = Session::new(Path::new("/elsewhere"));
        other.save(&paths).unwrap();
        assert_eq!(Session::find(&paths, None).unwrap(), session);
        assert_eq!(
            Session::find(&paths, Some(&session.id[..6])).unwrap().title,
            "fix the bug"
        );
        assert_eq!(Usage::from(session.usage).cached_tokens, 2);
        assert!(Session::find(&paths, Some(&other.id)).is_err());
        let file = dir(&paths).join(format!("{}.json", session.id));
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut twin = session.clone();
        twin.id = format!("{}x", session.id);
        twin.save(&paths).unwrap();
        assert!(Session::find(&paths, Some(&session.id)).is_err());
    }

    #[test]
    fn history_is_bounded() {
        let mut session = Session::new(Path::new("/p"));
        assert_eq!(session.briefing(), None);
        for turn in 0..30 {
            session.record(&format!("ask {turn}"), &"é".repeat(5_000));
        }
        assert_eq!(session.history.len(), KEEP_EXCHANGES);
        assert_eq!(session.history[0].reply.chars().count(), KEEP_CHARS + 1);
        assert!(session.briefing().unwrap().contains("User: ask 29"));
    }

    #[test]
    fn ages_read_naturally() {
        let mut session = Session::new(Path::new("/p"));
        for (seconds, text) in [
            (5, "just now"),
            (120, "2m ago"),
            (7_200, "2h ago"),
            (200_000, "2d ago"),
        ] {
            session.updated = now() - seconds;
            assert_eq!(session.age(), text);
        }
    }
}
