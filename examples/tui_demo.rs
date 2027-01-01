//! Plays a scripted session into the interface, so the look can be judged without any provider.
//!
//! `cargo run --example tui_demo`, then send any prompt. Nothing is executed.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread,
    time::Duration,
};

use kd::{
    config::ProviderId,
    event::{AgentEvent, EngineEvent, LaneId, LaneStatus, MAIN, ModelInfo, UiAction, Usage},
    tui::{Boot, run},
};

const PLAN: &str = "On it. Two jobs that do not touch each other:\n\n\
    - **Gemini 4 Neon** builds the login form and its tests\n\
    - **GPT-6.2-Sol** draws the hero image\n\n\
    The session check lives in `src/auth/session.rs`. It compares raw strings today, \
    so I will fix that myself:\n\n\
    ```rust\n\
    pub fn verify(token: &str, now: u64) -> bool {\n\
    \x20   // constant time\n\
    \x20   digest(token).ct_eq(&self.hash) && now < 3600\n\
    }\n\
    ```\n";

const WRAP_UP: &str = "## Both are back\n\n\
    1. The login form works, with **14 tests** green\n\
    2. The hero image is in `assets/hero.png`\n\
    3. Session tokens are compared in constant time\n\n\
    Shall I open the login page on the new form?\n";

/// Every model of the demo: provider, id, full name, about.
const MODELS: [(ProviderId, &str, &str, &str); 9] = [
    (
        ProviderId::Claude,
        "claude-opus-5-6",
        "Claude Opus 5.6",
        "Deep work",
    ),
    (
        ProviderId::Claude,
        "claude-sonnet-5-6",
        "Claude Sonnet 5.6",
        "Everyday work",
    ),
    (
        ProviderId::Claude,
        "claude-haiku-5",
        "Claude Haiku 5",
        "Quick answers",
    ),
    (
        ProviderId::Antigravity,
        "gemini-4-neon",
        "Gemini 4 Neon",
        "Fast, large context",
    ),
    (
        ProviderId::Antigravity,
        "gemini-4-pro",
        "Gemini 4 Pro",
        "Careful reasoning",
    ),
    (
        ProviderId::Kiro,
        "auto",
        "Kiro Auto",
        "Picks a model per task",
    ),
    (
        ProviderId::Kiro,
        "claude-sonnet-5-6",
        "Claude Sonnet 5.6",
        "",
    ),
    (
        ProviderId::Codex,
        "gpt-6.2-sol",
        "GPT-6.2-Sol",
        "Code and images",
    ),
    (
        ProviderId::Codex,
        "gpt-6.2-mini",
        "GPT-6.2-Mini",
        "Small jobs",
    ),
];

fn models(of: ProviderId) -> Vec<ModelInfo> {
    let info = |&(provider, id, name, about): &(ProviderId, &str, &str, &str)| ModelInfo {
        provider,
        id: id.into(),
        name: name.into(),
        about: about.into(),
        efforts: Vec::new(),
    };
    let all = MODELS.iter().map(info);
    all.filter(|model| model.provider == of).collect()
}

/// `tui_demo` starts on Claude Opus 5.6, `tui_demo first` like the very first start.
fn main() -> anyhow::Result<()> {
    let first = std::env::args().nth(1).is_some_and(|arg| arg == "first");
    let boot = Boot {
        project: "shop".into(),
        branch: Some("master".into()),
        model: models(ProviderId::Claude)
            .into_iter()
            .next()
            .filter(|_| !first),
        skills: ["review-pr", "deploy", "design-tokens", "changelog"]
            .map(String::from)
            .to_vec(),
        notices: Vec::new(),
    };
    let (events_tx, events_rx) = channel();
    let (actions_tx, actions_rx) = channel();
    let signed_in = Arc::new(AtomicBool::new(false));
    let player = Player {
        out: events_tx,
        actions: actions_rx,
        kiro: Arc::clone(&signed_in),
    };
    let player = thread::spawn(move || player.serve());
    let mut login = |provider: ProviderId, method: Option<&str>| {
        println!("Handing over to {}, method {method:?}.", provider.label());
        anyhow::ensure!(method != Some("fail"), "{} said no", provider.label());
        println!("This is a demo, so you are signed in now.");
        signed_in.store(true, Ordering::SeqCst);
        Ok(())
    };
    let result = run(boot, &events_rx, &actions_tx, &mut login);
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
    /// Whether somebody signed in to Kiro.
    kiro: Arc<AtomicBool>,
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
            UiAction::ListModels => self.list(),
            UiAction::SetModel(text) => {
                let wanted = text.rsplit(':').next().unwrap_or(&text).to_lowercase();
                let mut all = ProviderId::ALL.into_iter().flat_map(models);
                let fits = |m: &ModelInfo| m.id == wanted || m.name.to_lowercase() == wanted;
                match all.find(fits) {
                    Some(model) => self.send(EngineEvent::ModelChanged { model }),
                    None => self.send(EngineEvent::Notice {
                        text: format!("No model fits \"{text}\". /model shows what there is."),
                    }),
                }
            }
            UiAction::Show(what) if what == "diff" => self.send(EngineEvent::Notice {
                text: "--- a/src/auth.rs\n+++ b/src/auth.rs\n@@ -12 +12 @@\n-token == saved\n+ct_eq(token, saved)\n".into(),
            }),
            other => self.send(EngineEvent::Notice {
                text: format!("demo: {other:?}"),
            }),
        }
    }

    /// Kiro is signed out until somebody signs in, and Codex takes its time.
    fn list(&self) -> Step {
        for provider in ProviderId::ALL {
            let signed_out = provider == ProviderId::Kiro && !self.kiro.load(Ordering::SeqCst);
            let answer = EngineEvent::Models {
                provider,
                models: if signed_out {
                    Vec::new()
                } else {
                    models(provider)
                },
                problem: signed_out.then(|| "Not signed in".into()),
            };
            if provider == ProviderId::Codex {
                let out = self.out.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_secs(8));
                    let _ = out.send(answer);
                });
            } else {
                self.send(answer)?;
            }
        }
        Ok(())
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
        name: &str,
        provider: ProviderId,
        model: &str,
        title: &str,
    ) -> Step {
        self.send(EngineEvent::LaneOpened {
            lane,
            name: name.into(),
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

    /// What a provider reports after a step.
    fn step(&self, lane: LaneId, tokens: (u64, u64), used: u64, window: u64, speed: f64) -> Step {
        let usage = Usage {
            input_tokens: tokens.0,
            output_tokens: tokens.1,
            ..Usage::default()
        };
        let window = Some(window);
        self.agent(lane, AgentEvent::Usage { usage })?;
        self.agent(lane, AgentEvent::Context { used, window })?;
        self.agent(
            lane,
            AgentEvent::Speed {
                tokens_per_second: speed,
            },
        )
    }

    fn stopped(&self) -> Step {
        for lane in 1..=2 {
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
            MAIN,
            AgentEvent::Thought {
                text: "Login touches the form, the session check and the artwork. None of them \
                       overlap, so they can run side by side."
                    .into(),
            },
        )?;
        self.wait(600)?;
        self.start(MAIN, "m1", "Read", "src/auth/session.rs")?;
        self.end(MAIN, "m1", true)?;
        self.start(MAIN, "m2", "Grep", "fn verify")?;
        self.end(MAIN, "m2", true)?;
        self.say(MAIN, PLAN)?;
        self.step(MAIN, (13_700, 2_100), 84_000, 200_000, 62.0)?;

        let form = "Build the login form with tests";
        self.open(
            1,
            "Gemini 4 Neon",
            ProviderId::Antigravity,
            "gemini-4-neon",
            form,
        )?;
        let hero = "Hero image: a shop window at night";
        self.open(2, "GPT-6.2-Sol", ProviderId::Codex, "gpt-6.2-sol", hero)?;
        self.start(1, "g1", "Read", "src/routes/mod.rs")?;
        self.end(1, "g1", true)?;
        self.start(
            2,
            "s1",
            "Image generation",
            "1024x1024, a shop window at night",
        )?;
        self.start(1, "g2", "Edit", "src/routes/login.rs")?;
        self.start(MAIN, "m3", "Edit", "src/auth/session.rs")?;
        self.end(MAIN, "m3", true)?;
        self.step(1, (42_800, 6_310), 51_200, 1_000_000, 148.0)?;
        self.wait(3_500)?;
        self.end(1, "g2", true)?;
        self.start(1, "g3", "Run command", "cargo test --package web login")?;
        self.end(2, "s1", true)?;
        let path = ".kd/assets/hero.png".into();
        self.agent(2, AgentEvent::Image { path })?;
        let saved = "Saved `.kd/assets/hero.png`, 1024x1024, no text in the picture.";
        self.close(2, LaneStatus::Done, saved)?;
        self.wait(2_500)?;
        self.end(1, "g3", true)?;
        let built = "Login form in `src/routes/login.rs`. **14 tests pass**.";
        self.close(1, LaneStatus::Done, built)?;
        self.say(MAIN, WRAP_UP)?;
        self.step(MAIN, (21_400, 640), 92_300, 200_000, 58.0)?;
        self.send(EngineEvent::TurnFinished { error: None })
    }
}
