//! Plays a scripted session into the interface, so the look can be judged without any provider.
//!
//! `cargo run --example tui_demo [theme]`, then send any prompt. Nothing is executed.

use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    thread,
    time::Duration,
};

use kd::{
    config::{Config, ProviderId},
    event::{
        AgentEvent, Decision, EngineEvent, LaneId, LaneStatus, MANDOR, PermissionRequest, ToolKind,
        UiAction, Usage,
    },
    tui::{Boot, run},
};

const PLAN: &str = "On it. Three jobs, three people:\n\n\
    - **tukang** builds the login form and its tests\n\
    - **seniman** draws the hero image\n\
    - **pengawas** reads the auth code while they work\n\n\
    The session check lives in `src/auth/session.rs`. It compares raw strings today, \
    so I will have it fixed along the way:\n\n\
    ```rust\n\
    pub fn verify(token: &str, now: u64) -> bool {\n\
    \x20   // constant time, please\n\
    \x20   digest(token).ct_eq(&self.hash) && now < 3600\n\
    }\n\
    ```\n";

const WRAP_UP: &str = "## All three are back\n\n\
    1. The login form works, with **14 tests** green\n\
    2. The hero image is in `assets/hero.png`\n\
    3. One finding left: the reset token never expires\n\n\
    Want me to send *tukang* after that last one?\n";

fn main() -> anyhow::Result<()> {
    let config = Config::default();
    let boot = Boot {
        theme: std::env::args().nth(1).unwrap_or(config.theme.clone()),
        mode: config.mode,
        project: "warung-kopi".into(),
        crew: config.roster(),
        skills: ["review-pr", "deploy", "design-tokens", "changelog"]
            .map(String::from)
            .to_vec(),
        notices: vec!["This is a demo. No agent is running.".into()],
    };
    let (events_tx, events_rx) = channel();
    let (actions_tx, actions_rx) = channel();
    let player = thread::spawn(move || {
        Player {
            out: events_tx,
            actions: actions_rx,
        }
        .serve()
    });
    let result = run(boot, &events_rx, &actions_tx);
    drop((events_rx, actions_tx));
    let _ = player.join();
    result
}

/// The user stopped the turn, or left.
enum Stop {
    Cancelled,
    Gone,
}

type Step = Result<(), Stop>;

struct Player {
    out: Sender<EngineEvent>,
    actions: Receiver<UiAction>,
}

impl Player {
    fn serve(self) {
        while let Ok(action) = self.actions.recv() {
            let result = match action {
                UiAction::Prompt(_) => match self.scene() {
                    Err(Stop::Cancelled) => self.stopped(),
                    other => other,
                },
                other => self.aside(other),
            };
            if let Err(Stop::Gone) = result {
                return;
            }
        }
    }

    fn send(&self, event: EngineEvent) -> Step {
        self.out.send(event).map_err(|_| Stop::Gone)
    }

    /// Everything but prompts, which also works while a scene plays.
    fn aside(&self, action: UiAction) -> Step {
        match action {
            UiAction::Quit => Err(Stop::Gone),
            UiAction::Cancel => Err(Stop::Cancelled),
            UiAction::SetMode(mode) => self.send(EngineEvent::ModeChanged { mode }),
            UiAction::Show(what) if what == "diff" => self.send(EngineEvent::Notice {
                text: "--- a/src/auth.rs\n+++ b/src/auth.rs\n@@ -12 +12 @@\n-token == saved\n+ct_eq(token, saved)\n".into(),
            }),
            other => self.send(EngineEvent::Notice {
                text: format!("demo: {other:?}"),
            }),
        }
    }

    fn wait(&self, ms: u64) -> Step {
        match self.actions.recv_timeout(Duration::from_millis(ms)) {
            Ok(action) => self.aside(action),
            Err(RecvTimeoutError::Timeout) => Ok(()),
            Err(RecvTimeoutError::Disconnected) => Err(Stop::Gone),
        }
    }

    fn agent(&self, lane: LaneId, agent: AgentEvent) -> Step {
        self.send(EngineEvent::Lane { lane, agent })
    }

    fn say(&self, lane: LaneId, text: &str) -> Step {
        for word in text.split_inclusive(' ') {
            self.agent(lane, AgentEvent::Text { text: word.into() })?;
            self.wait(12)?;
        }
        Ok(())
    }

    fn start(&self, lane: LaneId, id: &str, name: &str, detail: &str) -> Step {
        self.agent(
            lane,
            AgentEvent::ToolStart {
                id: id.into(),
                name: name.into(),
                detail: detail.into(),
            },
        )?;
        self.wait(350)
    }

    fn end(&self, lane: LaneId, id: &str, ok: bool) -> Step {
        self.agent(lane, AgentEvent::ToolEnd { id: id.into(), ok })
    }

    fn open(
        &self,
        lane: LaneId,
        role: &str,
        provider: ProviderId,
        model: &str,
        title: &str,
    ) -> Step {
        self.send(EngineEvent::LaneOpened {
            lane,
            role: role.into(),
            provider,
            model: Some(model.into()),
            title: title.into(),
        })?;
        self.wait(250)
    }

    fn close(&self, lane: LaneId, status: LaneStatus, summary: &str) -> Step {
        self.send(EngineEvent::LaneClosed {
            lane,
            status,
            summary: summary.into(),
        })?;
        self.wait(300)
    }

    fn usage(&self, lane: LaneId, input: u64, output: u64, cost: Option<f64>) -> Step {
        let usage = Usage {
            input_tokens: input,
            output_tokens: output,
            cached_tokens: 0,
            cost_usd: cost,
        };
        self.agent(lane, AgentEvent::Usage { usage })
    }

    fn stopped(&self) -> Step {
        for lane in 1..=3 {
            self.send(EngineEvent::LaneClosed {
                lane,
                status: LaneStatus::Cancelled,
                summary: String::new(),
            })?;
        }
        self.send(EngineEvent::TurnFinished { error: None })
    }

    fn scene(&self) -> Step {
        self.send(EngineEvent::TurnStarted)?;
        self.agent(
            MANDOR,
            AgentEvent::Thought {
                text: "Login touches the form, the session check and the artwork. None of them \
                       overlap, so they can run side by side."
                    .into(),
            },
        )?;
        self.wait(600)?;
        self.start(MANDOR, "m1", "Read", "src/auth/session.rs")?;
        self.end(MANDOR, "m1", true)?;
        self.start(MANDOR, "m2", "Grep", "fn verify")?;
        self.end(MANDOR, "m2", true)?;
        self.say(MANDOR, PLAN)?;
        self.usage(MANDOR, 18_240, 1_120, Some(0.14))?;

        self.open(
            1,
            "tukang",
            ProviderId::Antigravity,
            "neon",
            "Build the login form with tests",
        )?;
        self.open(
            2,
            "seniman",
            ProviderId::Codex,
            "gpt-image",
            "Hero image: warung at night, neon, rain",
        )?;
        self.open(
            3,
            "pengawas",
            ProviderId::Kiro,
            "auto",
            "Review src/auth for security holes",
        )?;
        self.start(1, "t1", "Read", "src/routes/mod.rs")?;
        self.start(3, "p1", "Grep", "token ==")?;
        self.end(1, "t1", true)?;
        self.start(2, "s1", "Image generation", "1024x1024, rain on neon signs")?;
        self.start(1, "t2", "Edit", "src/routes/login.rs")?;
        self.end(3, "p1", true)?;
        self.say(3, "`reset_token` has no expiry, and `verify` leaks timing.")?;
        self.end(1, "t2", true)?;
        self.usage(1, 42_800, 6_310, None)?;
        self.end(2, "s1", true)?;
        self.agent(
            2,
            AgentEvent::Image {
                path: ".kd/assets/hero.png".into(),
            },
        )?;
        self.usage(2, 2_100, 900, Some(0.08))?;
        self.close(
            2,
            LaneStatus::Done,
            "Saved `.kd/assets/hero.png`, 1024x1024, no text in the picture.",
        )?;
        self.agent(
            MANDOR,
            AgentEvent::Image {
                path: ".kd/assets/hero.png".into(),
            },
        )?;
        self.wait(2_500)?;

        let allowed = self.ask()?;
        self.start(1, "t3", "Run command", "cargo test --package web login")?;
        self.end(1, "t3", allowed)?;
        self.wait(800)?;
        self.close(3, LaneStatus::Done, "1. `reset_token` never expires, `src/auth/reset.rs:41`\n2. `verify` compares in variable time")?;
        self.close(
            1,
            LaneStatus::Done,
            "Login form in `src/routes/login.rs`. **14 tests pass**.",
        )?;
        self.say(MANDOR, WRAP_UP)?;
        self.usage(MANDOR, 21_400, 640, Some(0.11))?;
        self.send(EngineEvent::TurnFinished { error: None })
    }

    fn ask(&self) -> Result<bool, Stop> {
        let (reply, answer) = channel();
        self.send(EngineEvent::Permission {
            lane: 1,
            request: PermissionRequest {
                title: "Run command".into(),
                detail: "cargo test --package web login -- --nocapture\n\nworking directory: .kd/worktrees/tukang-1".into(),
                kind: ToolKind::Execute,
            },
            reply,
        })?;
        loop {
            match answer.recv_timeout(Duration::from_millis(30)) {
                Ok(decision) => return Ok(decision != Decision::Deny),
                Err(RecvTimeoutError::Disconnected) => return Ok(false),
                Err(RecvTimeoutError::Timeout) => self.wait(1)?,
            }
        }
    }
}
