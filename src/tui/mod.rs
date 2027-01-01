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
pub mod text;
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

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::mpsc::channel};

    use ratatui::{
        backend::TestBackend,
        crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    };

    use super::*;
    use crate::event::{Decision, PermissionRequest, ToolKind};

    /// Plays key presses, one batch per wait. Runs a hook first, like an engine would.
    struct Script<F: FnMut(usize)> {
        steps: VecDeque<Vec<Event>>,
        waits: usize,
        hook: F,
    }

    impl<F: FnMut(usize)> Input for Script<F> {
        fn next(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
            if timeout > Duration::ZERO {
                (self.hook)(self.waits);
                self.waits += 1;
                std::thread::sleep(Duration::from_millis(1));
                let Some(step) = self.steps.pop_front() else {
                    return Err(io::Error::other("script is over"));
                };
                self.steps.push_front(step);
            }
            let event = self
                .steps
                .front_mut()
                .and_then(|step| (!step.is_empty()).then(|| step.remove(0)));
            if event.is_none() {
                self.steps.pop_front();
            }
            Ok(event)
        }
    }

    fn keys(text: &str) -> Vec<Event> {
        text.chars()
            .map(|c| match c {
                '\n' => KeyCode::Enter,
                c => KeyCode::Char(c),
            })
            .map(|code| Event::Key(KeyEvent::from(code)))
            .collect()
    }

    fn play(
        steps: Vec<Vec<Event>>,
        events: &Receiver<EngineEvent>,
        actions: &Sender<UiAction>,
        hook: impl FnMut(usize),
    ) -> (Result<()>, String) {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut input = Script {
            steps: steps.into(),
            waits: 0,
            hook,
        };
        let app = App::new(testing::boot(), theme::Depth::True, Instant::now());
        let result = drive(&mut terminal, &mut input, app, events, actions);
        (result, terminal.backend().to_string())
    }

    #[test]
    fn prompts_go_out_and_replies_come_in() {
        let (events_tx, events) = channel();
        let (actions, actions_rx) = channel();
        let (result, view) = play(
            vec![keys("hi\n"), vec![], keys("/quit\n")],
            &events,
            &actions,
            |wait| {
                if wait == 1 {
                    events_tx
                        .send(EngineEvent::Lane {
                            lane: 0,
                            agent: crate::event::AgentEvent::Text {
                                text: "halo bos".into(),
                            },
                        })
                        .unwrap();
                }
            },
        );
        result.unwrap();
        assert!(view.contains("halo bos"), "{view}");
        let sent: Vec<_> = actions_rx.try_iter().collect();
        assert_eq!(sent, [UiAction::Prompt("hi".into()), UiAction::Quit]);
    }

    #[test]
    fn type_ahead_does_not_approve_a_permission() {
        let (events_tx, events) = channel();
        let (actions, _actions_rx) = channel();
        let (reply, answer) = channel();
        let request = PermissionRequest {
            title: "Bash".into(),
            detail: "rm -rf /".into(),
            kind: ToolKind::Execute,
        };
        events_tx
            .send(EngineEvent::Permission {
                lane: 0,
                request,
                reply,
            })
            .unwrap();
        let (result, view) = play(vec![keys("yay\n"), vec![]], &events, &actions, |_| {});
        assert!(result.is_err());
        assert!(view.contains("rm -rf /"), "{view}");
        assert_eq!(answer.try_recv().ok(), None::<Decision>);
    }

    #[test]
    fn it_leaves_when_the_engine_does() {
        let (events_tx, events) = channel();
        let (actions, actions_rx) = channel();
        drop(events_tx);
        assert!(play(vec![], &events, &actions, |_| {}).0.is_ok());

        let (events_tx, events) = channel();
        drop(actions_rx);
        assert!(
            play(vec![keys("hi\n")], &events, &actions, |_| {})
                .0
                .is_ok()
        );
        // A queued prompt that cannot be delivered ends it too.
        let (actions, actions_rx) = channel();
        let mut actions_rx = Some(actions_rx);
        let (result, _) = play(
            vec![keys("a\nb\n"), vec![], vec![]],
            &events,
            &actions,
            |wait| {
                if wait == 1 {
                    actions_rx.take();
                    events_tx
                        .send(EngineEvent::TurnFinished { error: None })
                        .unwrap();
                }
            },
        );
        assert!(result.is_ok());
    }

    #[test]
    fn nothing_is_drawn_while_idle() {
        struct Counting(Vec<Option<Event>>, std::rc::Rc<std::cell::Cell<usize>>);
        impl Input for Counting {
            fn next(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
                if timeout == IDLE {
                    self.1.set(self.1.get() + 1);
                }
                self.0.pop().ok_or_else(|| io::Error::other("over"))
            }
        }
        let (_events_tx, events) = channel();
        let (actions, _actions_rx) = channel();
        let idle = std::rc::Rc::new(std::cell::Cell::new(0));
        let mut steps = vec![None; 40];
        // Skips the splash, then leaves the app alone.
        steps.push(Some(Event::Key(KeyEvent::new(
            KeyCode::Left,
            KeyModifiers::NONE,
        ))));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let app = App::new(testing::boot(), theme::Depth::True, Instant::now());
        let mut input = Counting(steps, idle.clone());
        assert!(drive(&mut terminal, &mut input, app, &events, &actions).is_err());
        assert!(idle.get() > 30);
        assert!(terminal.get_frame().count() <= 3);
    }

    #[test]
    fn run_refuses_without_a_terminal() {
        use std::io::IsTerminal;
        if io::stdout().is_terminal() {
            return;
        }
        let (_events_tx, events) = channel();
        let (actions, _actions_rx) = channel();
        let error = run(testing::boot(), &events, &actions).unwrap_err();
        assert!(error.to_string().contains("needs a terminal"));
    }
}
