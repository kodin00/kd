//! `kd run`: the orchestrator's words on standard output, everything else on standard error.

use std::{collections::HashMap, io::Write, sync::mpsc::Receiver};

use anyhow::Result;

use crate::{
    event::{AgentEvent, EngineEvent, LaneId, LaneStatus, MANDOR},
    tui::text::{clean, one_line, truncate},
};

use super::style::Style;

/// Prints events as they come.
pub struct Printer<'a> {
    json: bool,
    style: Style,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
    /// Role and title of each worker.
    lanes: HashMap<LaneId, (String, String)>,
    /// The reply stopped in the middle of a line.
    open_line: bool,
}

impl<'a> Printer<'a> {
    pub fn new(json: bool, style: Style, out: &'a mut dyn Write, err: &'a mut dyn Write) -> Self {
        Self {
            json,
            style,
            out,
            err,
            lanes: HashMap::new(),
            open_line: false,
        }
    }

    /// Prints until the turn ends. Returns whether it failed.
    pub fn follow(&mut self, events: &Receiver<EngineEvent>) -> Result<bool> {
        for event in events {
            if self.json {
                writeln!(self.out, "{}", serde_json::to_string(&event)?)?;
            } else {
                self.print(&event)?;
            }
            self.out.flush()?;
            if let EngineEvent::TurnFinished { error } = event {
                return Ok(error.is_some());
            }
        }
        Ok(true)
    }

    fn print(&mut self, event: &EngineEvent) -> Result<()> {
        match event {
            EngineEvent::Lane { lane, agent } => self.agent(*lane, agent),
            EngineEvent::LaneOpened {
                lane,
                role,
                provider,
                model,
                title,
            } if *lane != MANDOR => {
                self.lanes.insert(*lane, (one_line(role), one_line(title)));
                let model = model
                    .as_ref()
                    .map(|model| format!(":{model}"))
                    .unwrap_or_default();
                let seat = self
                    .style
                    .dim(&one_line(&format!("{}{model}", provider.id())));
                let (role, title) = self.names(*lane);
                self.note(&format!("{} {role} {title} {seat}", self.style.crew("◆")))
            }
            EngineEvent::LaneClosed { lane, status, .. } if *lane != MANDOR => {
                let mark = match status {
                    LaneStatus::Done => self.style.good("✓"),
                    LaneStatus::Running => self.style.dim("…"),
                    LaneStatus::Failed => self.style.bad("✗"),
                    LaneStatus::Cancelled => self.style.warn("■"),
                };
                let (role, title) = self.names(*lane);
                self.note(&format!("{mark} {role} {title}"))
            }
            EngineEvent::Notice { text } => self.warning(text),
            EngineEvent::TurnFinished { error } => {
                self.end_line()?;
                match error {
                    Some(error) => self.note(&format!("{} {}", self.style.bad("✗"), clean(error))),
                    None => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    fn agent(&mut self, lane: LaneId, event: &AgentEvent) -> Result<()> {
        match event {
            AgentEvent::Text { text } if lane == MANDOR => {
                // Escape sequences cannot hide in the seam of two deltas: both lose their control
                // characters.
                let text = clean(text);
                write!(self.out, "{text}")?;
                if let Some(last) = text.chars().last() {
                    self.open_line = last != '\n';
                }
                Ok(())
            }
            AgentEvent::ToolStart { name, detail, .. } => {
                let who = if lane == MANDOR {
                    String::new()
                } else {
                    format!("{} ", self.names(lane).0)
                };
                let what = truncate(&one_line(&format!("{name} {detail}")), 110);
                self.note(&format!("  {who}{}", self.style.dim(&format!("· {what}"))))
            }
            AgentEvent::Image { path } => {
                let path = one_line(&path.display().to_string());
                self.note(&format!("{} {path}", self.style.good("▣")))
            }
            AgentEvent::Notice { text } => self.warning(text),
            _ => Ok(()),
        }
    }

    fn names(&self, lane: LaneId) -> (String, String) {
        let (role, title) = self.lanes.get(&lane).cloned().unwrap_or_default();
        (self.style.crew(&role), title)
    }

    fn warning(&mut self, text: &str) -> Result<()> {
        self.note(&format!("{} {}", self.style.warn("!"), clean(text)))
    }

    fn note(&mut self, line: &str) -> Result<()> {
        self.end_line()?;
        writeln!(self.err, "{line}")?;
        Ok(())
    }

    fn end_line(&mut self) -> Result<()> {
        if std::mem::take(&mut self.open_line) {
            writeln!(self.out)?;
            self.out.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::ProviderId,
        event::{PermissionRequest, ToolKind, Usage},
    };
    use std::sync::mpsc;

    fn play(json: bool, events: Vec<EngineEvent>) -> (bool, String, String) {
        let (sender, receiver) = mpsc::channel();
        for event in events {
            sender.send(event).unwrap();
        }
        drop(sender);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let failed = Printer::new(json, Style::default(), &mut out, &mut err)
            .follow(&receiver)
            .unwrap();
        (
            failed,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn lane(lane: LaneId, agent: AgentEvent) -> EngineEvent {
        EngineEvent::Lane { lane, agent }
    }

    fn text(part: &str) -> AgentEvent {
        AgentEvent::Text { text: part.into() }
    }

    fn opened(lane: LaneId) -> EngineEvent {
        EngineEvent::LaneOpened {
            lane,
            role: "tukang".into(),
            provider: ProviderId::Antigravity,
            model: Some("neon".into()),
            title: "build\x1b[2J it".into(),
        }
    }

    fn closed(lane: LaneId, status: LaneStatus) -> EngineEvent {
        EngineEvent::LaneClosed {
            lane,
            status,
            summary: String::new(),
        }
    }

    #[test]
    fn the_reply_is_all_that_reaches_standard_output() {
        let (failed, out, err) = play(
            false,
            vec![
                EngineEvent::TurnStarted,
                opened(MANDOR),
                lane(MANDOR, text("On it\x1b]0;")),
                lane(MANDOR, text("evil\x07.")),
                lane(
                    MANDOR,
                    AgentEvent::ToolStart {
                        id: "1".into(),
                        name: "Bash".into(),
                        detail: "ls\n-la".into(),
                    },
                ),
                opened(1),
                lane(1, text("worker chatter")),
                lane(
                    1,
                    AgentEvent::ToolStart {
                        id: "1".into(),
                        name: "Edit".into(),
                        detail: "a.rs".into(),
                    },
                ),
                lane(
                    1,
                    AgentEvent::Image {
                        path: "/p/cat.png".into(),
                    },
                ),
                lane(
                    1,
                    AgentEvent::Notice {
                        text: "slow".into(),
                    },
                ),
                lane(
                    1,
                    AgentEvent::Usage {
                        usage: Usage::default(),
                    },
                ),
                closed(1, LaneStatus::Done),
                closed(1, LaneStatus::Failed),
                closed(1, LaneStatus::Cancelled),
                closed(1, LaneStatus::Running),
                closed(MANDOR, LaneStatus::Done),
                EngineEvent::Notice {
                    text: "note".into(),
                },
                lane(MANDOR, text("Done.")),
                EngineEvent::TurnFinished { error: None },
            ],
        );
        assert!(!failed);
        assert!(!out.contains('\x1b') && !err.contains('\x1b') && !out.contains('\x07'));
        assert!(
            out.starts_with("On it") && out.ends_with(".\nDone.\n") && !out.contains("chatter"),
            "{out}"
        );
        for part in [
            "◆ tukang build it antigravity:neon",
            "· Bash ls -la",
            "tukang · Edit a.rs",
            "▣ /p/cat.png",
            "! slow",
            "✓ tukang",
            "✗ tukang",
            "■ tukang",
            "! note",
        ] {
            assert!(err.contains(part), "{part} in {err}");
        }
    }

    #[test]
    fn failures_are_told() {
        let end = EngineEvent::TurnFinished {
            error: Some("no quota".into()),
        };
        let (failed, _, err) = play(false, vec![end]);
        assert!(failed && err.contains("✗ no quota"));
        // The engine going away without a word is a failure too.
        assert!(play(false, vec![]).0);
    }

    #[test]
    fn json_is_one_event_per_line() {
        let (reply, _) = mpsc::channel();
        let request = PermissionRequest {
            title: "Bash".into(),
            detail: "ls".into(),
            kind: ToolKind::Execute,
        };
        let (failed, out, err) = play(
            true,
            vec![
                lane(MANDOR, text("hi\n")),
                EngineEvent::Permission {
                    lane: MANDOR,
                    request,
                    reply,
                },
                EngineEvent::TurnFinished { error: None },
            ],
        );
        assert!(!failed && err.is_empty());
        let lines: Vec<serde_json::Value> = out
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["agent"]["text"], "hi\n");
        assert_eq!(lines[1]["request"]["kind"], "execute");
        assert_eq!(lines[2]["event"], "turn_finished");
    }
}
