//! Helpers shared by the interface's tests.

use std::time::{Duration, Instant};

use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::Buffer,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
};

use crate::{
    config::ProviderId,
    event::{AgentEvent, EngineEvent, LaneId, LaneStatus, ModelInfo, UiAction},
};

use super::{Boot, render::render, state::App, theme::Depth};

pub fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

pub fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

pub fn model(provider: ProviderId, id: &str, name: &str) -> ModelInfo {
    ModelInfo {
        provider,
        id: id.into(),
        name: name.into(),
        about: String::new(),
        efforts: Vec::new(),
    }
}

pub fn boot() -> Boot {
    Boot {
        project: "shop".into(),
        branch: Some("master".into()),
        model: Some(model(
            ProviderId::Claude,
            "claude-opus-5-6",
            "Claude Opus 5.6",
        )),
        skills: vec!["deploy".into()],
        notices: vec!["boot warning".into()],
    }
}

pub fn app() -> (App, Instant) {
    let now = Instant::now();
    (App::new(boot(), Depth::True, now), now)
}

pub fn key(app: &mut App, code: KeyCode, mods: KeyModifiers, now: Instant) -> Vec<UiAction> {
    app.on_key(KeyEvent::new(code, mods), now)
}

pub fn press(app: &mut App, code: KeyCode, now: Instant) -> Vec<UiAction> {
    key(app, code, KeyModifiers::NONE, now)
}

pub fn ctrl(app: &mut App, c: char, now: Instant) -> Vec<UiAction> {
    key(app, KeyCode::Char(c), KeyModifiers::CONTROL, now)
}

pub fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        press(app, KeyCode::Char(c), now);
    }
}

/// Puts text in the composer and presses Enter.
pub fn send(app: &mut App, text: &str, now: Instant) -> Vec<UiAction> {
    app.composer.set(text);
    press(app, KeyCode::Enter, now)
}

pub fn agent(app: &mut App, lane: LaneId, agent: AgentEvent, now: Instant) {
    app.on_event(EngineEvent::Lane { lane, agent }, now);
}

pub fn open(app: &mut App, lane: LaneId, name: &str, now: Instant) {
    app.on_event(
        EngineEvent::LaneOpened {
            lane,
            name: name.into(),
            provider: ProviderId::Antigravity,
            model: Some("m1".into()),
            title: "the job".into(),
        },
        now,
    );
}

pub fn close(app: &mut App, lane: LaneId, status: LaneStatus, now: Instant) {
    app.on_event(
        EngineEvent::LaneClosed {
            lane,
            status,
            summary: "the report".into(),
        },
        now,
    );
}

/// The provider answers with the models it has.
pub fn offer(app: &mut App, provider: ProviderId, now: Instant) {
    let mut models = match provider {
        ProviderId::Claude => vec![
            model(provider, "claude-opus-5-6", "Claude Opus 5.6"),
            model(provider, "claude-sonnet-5-6", "Claude Sonnet 5.6"),
        ],
        ProviderId::Antigravity => vec![model(provider, "gemini-4-neon", "Gemini 4 Neon")],
        ProviderId::Kiro => vec![model(provider, "auto", "Kiro Auto")],
        ProviderId::Codex => vec![model(provider, "gpt-6.2-sol", "GPT-6.2-Sol")],
    };
    models[0].about = "Deep work".into();
    let event = EngineEvent::Models {
        provider,
        models,
        problem: None,
    };
    app.on_event(event, now);
}

/// Draws one frame.
pub fn frame(app: &App, width: u16, height: u16, now: Instant) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| render(app, frame, now))
        .unwrap()
        .buffer
        .clone()
}

/// Draws one frame and returns its text.
pub fn screen(app: &App, width: u16, height: u16, now: Instant) -> String {
    let buffer = frame(app, width, height, now);
    buffer
        .content
        .chunks(width.into())
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
        .collect()
}
