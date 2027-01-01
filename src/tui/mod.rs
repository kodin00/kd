//! The terminal interface.
//!
//! [`state::App`] is a plain value: events and keys go in, [`UiAction`]s come out, and
//! [`render::render`] draws it. [`drive`] is the loop between those and a terminal.

mod board;
mod command;
mod composer;
mod markdown;
mod modal;
mod render;
mod splash;
mod state;
mod terminal;
#[cfg(test)]
mod testing;
mod text;
mod theme;
mod transcript;

use std::{
    error::Error,
    io,
    sync::mpsc::{Receiver, Sender, TryRecvError},
    time::{Duration, Instant},
};

use anyhow::Result;
use ratatui::{Terminal, backend::Backend, crossterm::event::Event};

use crate::{
    config::Mode,
    event::{EngineEvent, UiAction},
};

use state::App;

/// What the interface needs to draw its first frame.
#[derive(Debug, Clone)]
pub struct Boot {
    pub theme: String,
    pub mode: Mode,
    pub project: String,
    /// `(role, spec)`, orchestrator first.
    pub crew: Vec<(String, String)>,
    /// Skill names, for `/` completion.
    pub skills: Vec<String>,
    /// Warnings to show on the splash screen.
    pub notices: Vec<String>,
}

/// Runs the interface until the user quits or the engine goes away.
pub fn run(boot: Boot, events: &Receiver<EngineEvent>, actions: &Sender<UiAction>) -> Result<()> {
    terminal::with(|terminal, input, depth| {
        let app = App::new(boot, depth, Instant::now());
        drive(terminal, input, app, events, actions)
    })
}

/// Where key presses come from.
trait Input {
    /// Waits up to `timeout` for the next one.
    fn next(&mut self, timeout: Duration) -> io::Result<Option<Event>>;
}

/// The longest the loop sleeps, and so the longest an engine event waits when nothing moves.
const IDLE: Duration = Duration::from_millis(50);
/// The same while the crew works, which caps streaming at about thirty frames a second.
const BUSY: Duration = Duration::from_millis(33);
/// Engine events and key presses applied per frame, so neither can starve the other.
const BATCH: usize = 512;

fn drive<B: Backend>(
    terminal: &mut Terminal<B>,
    input: &mut dyn Input,
    mut app: App,
    events: &Receiver<EngineEvent>,
    actions: &Sender<UiAction>,
) -> Result<()>
where
    B::Error: Error + Send + Sync + 'static,
{
    // The engine hanging up is a normal way to end.
    let send = |out: Vec<UiAction>| out.into_iter().all(|action| actions.send(action).is_ok());
    let mut drawn: Option<Instant> = None;
    let mut dirty = true;
    let mut moving = false;
    loop {
        for _ in 0..BATCH {
            match events.try_recv() {
                Ok(event) => {
                    dirty = true;
                    if !send(app.on_event(event, Instant::now())) {
                        return Ok(());
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }

        let now = Instant::now();
        let interval = app.frame_interval(now);
        let due = match (interval, drawn) {
            (Some(every), Some(last)) => now.saturating_duration_since(last) >= every,
            // One last frame after an animation ends, to settle it.
            (None, _) => moving,
            (Some(_), None) => true,
        };
        if dirty || due {
            let area = terminal
                .draw(|frame| render::render(&app, frame, now))?
                .area;
            let now = Instant::now();
            app.presented(area, now);
            drawn = Some(now);
            dirty = false;
            moving = interval.is_some();
        }

        let mut next = input.next(interval.map_or(IDLE, |every| every.min(BUSY)))?;
        for _ in 0..BATCH {
            let Some(event) = next else { break };
            if let Some(out) = app.on_input(&event, Instant::now()) {
                dirty = true;
                if !send(out) || app.quit {
                    return Ok(());
                }
            }
            next = input.next(Duration::ZERO)?;
        }
    }
}
