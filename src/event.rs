//! The vocabulary every part of kd speaks.
//!
//! Provider drivers emit [`AgentEvent`]s. The engine tags them with a lane and forwards them as
//! [`EngineEvent`]s. The TUI and the headless printer only consume those.

use std::{path::PathBuf, sync::mpsc::Sender};

use serde::{Deserialize, Serialize};

use crate::config::{Mode, ProviderId};

/// One agent at work. The model the user talks to always has [`MAIN`].
pub type LaneId = u32;
/// The lane of the model the user talks to.
pub const MAIN: LaneId = 0;

/// Token and cost counters. Values are per turn and add up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    /// Only set when the provider reports a price.
    pub cost_usd: Option<f64>,
}

impl Usage {
    /// Adds another turn's counters to this one.
    pub fn add(&mut self, other: Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cached_tokens += other.cached_tokens;
        self.cost_usd = match (self.cost_usd, other.cost_usd) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
        };
    }
}

/// A model the user can talk to or have work delegated to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub provider: ProviderId,
    /// What the provider's CLI takes, e.g. `claude-opus-5-6`.
    pub id: String,
    /// The full name for people, vendor included, e.g. `Claude Opus 5.6`.
    pub name: String,
    /// One line from the provider, or empty.
    pub about: String,
    /// Reasoning efforts it takes, weakest first.
    pub efforts: Vec<String>,
}

/// What a tool call does, as far as permissions care.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Execute,
    Other,
}

/// A provider asking whether a tool may run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PermissionRequest {
    /// Short tool name, e.g. `Write` or `Run command`.
    pub title: String,
    /// The path, command or input the user has to judge.
    pub detail: String,
    pub kind: ToolKind,
}

/// The answer to a [`PermissionRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Once,
    /// Allow the same thing until kd exits: this exact command, edits inside the project, or this
    /// tool. Never persisted.
    Session,
    Deny,
}

/// What a provider driver reports while a turn runs.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// The provider's own session id, used to resume later.
    Session {
        native_id: String,
    },
    /// The model the provider says it runs, by its full name for people.
    Model {
        name: String,
    },
    /// Streamed reply text. Deltas concatenate.
    Text {
        text: String,
    },
    /// Streamed reasoning. Deltas concatenate.
    Thought {
        text: String,
    },
    ToolStart {
        id: String,
        name: String,
        detail: String,
    },
    ToolEnd {
        id: String,
        ok: bool,
    },
    Usage {
        usage: Usage,
    },
    /// How full the model's context is after its latest step.
    Context {
        used: u64,
        /// The size of the context window, when the provider says so.
        window: Option<u64>,
    },
    /// How fast the latest step wrote. Time spent in tools does not count.
    Speed {
        tokens_per_second: f64,
    },
    /// An image the agent produced, already on disk.
    Image {
        path: PathBuf,
    },
    /// Something the user should know that is not an error.
    Notice {
        text: String,
    },
}

/// How a lane ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneStatus {
    Running,
    Done,
    Failed,
    Cancelled,
}

/// What the engine tells the user interface.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EngineEvent {
    /// The orchestrator started working on a prompt.
    TurnStarted,
    /// The orchestrator is idle again. `error` is set when the turn failed.
    TurnFinished {
        error: Option<String>,
    },
    LaneOpened {
        lane: LaneId,
        /// The full name of the model.
        name: String,
        provider: ProviderId,
        model: Option<String>,
        title: String,
    },
    Lane {
        lane: LaneId,
        agent: AgentEvent,
    },
    LaneClosed {
        lane: LaneId,
        status: LaneStatus,
        summary: String,
    },
    /// Blocks that lane until a [`Decision`] is sent on `reply`. A dropped sender means deny.
    Permission {
        lane: LaneId,
        request: PermissionRequest,
        #[serde(skip)]
        reply: Sender<Decision>,
    },
    /// The user talks to this model from the next prompt on.
    ModelChanged {
        model: ModelInfo,
    },
    /// What one provider offers, in answer to [`UiAction::ListModels`]. One event per provider.
    Models {
        provider: ProviderId,
        models: Vec<ModelInfo>,
        /// Why there are none, e.g. not installed or not signed in.
        problem: Option<String>,
    },
    ModeChanged {
        mode: Mode,
    },
    /// The orchestrator's seat changed, e.g. after `/crew mandor=kiro`.
    CrewChanged {
        crew: Vec<(String, String)>,
    },
    /// Engine-level text such as the output of a slash command. May span lines.
    Notice {
        text: String,
    },
}

/// What the user interface asks the engine to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    Prompt(String),
    /// Stop the running turn and every worker.
    Cancel,
    /// Ask every provider for its models. Answered with [`EngineEvent::Models`].
    ListModels,
    /// Talk to this model from now on: `provider:model[/effort]`, or a name that fits one model.
    SetModel(String),
    SetMode(Mode),
    /// `role=provider[:model][/effort]`
    SetCrew(String),
    /// Restore files to before the last prompt.
    Undo,
    /// Forget the conversation and start a new session.
    NewSession,
    /// Show `skills`, `mcp`, `crew`, `usage` or `diff`.
    Show(String),
    Quit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_adds_and_keeps_unknown_cost_unknown() {
        let mut total = Usage::default();
        total.add(Usage {
            input_tokens: 2,
            output_tokens: 3,
            cached_tokens: 1,
            cost_usd: None,
        });
        assert_eq!(total.cost_usd, None);
        total.add(Usage {
            cost_usd: Some(0.5),
            ..Usage::default()
        });
        total.add(Usage {
            cost_usd: Some(0.25),
            ..Usage::default()
        });
        assert_eq!(
            (total.input_tokens, total.output_tokens, total.cached_tokens),
            (2, 3, 1)
        );
        assert_eq!(total.cost_usd, Some(0.75));
    }

    #[test]
    fn events_serialize_with_tags() {
        let event = EngineEvent::Lane {
            lane: 1,
            agent: AgentEvent::Text { text: "hi".into() },
        };
        assert_eq!(
            serde_json::to_string(&event).unwrap(),
            r#"{"event":"lane","lane":1,"agent":{"type":"text","text":"hi"}}"#
        );
    }
}
