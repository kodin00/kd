//! The only code that touches the real terminal. Kept tiny, because it cannot be unit tested.

use std::{
    env,
    io::{self, IsTerminal, stdout},
    panic,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::{Result, ensure};
use ratatui::{
    DefaultTerminal, Terminal,
    backend::CrosstermBackend,
    crossterm::{
        cursor::Show,
        event::{
            self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
            EnableMouseCapture, Event, KeyCode, KeyEventKind,
        },
        execute,
        terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
    },
};

use super::{Input, theme::Depth};

struct Keyboard;

impl Input for Keyboard {
    fn next(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        Ok(if event::poll(timeout)? {
            Some(event::read()?)
        } else {
            None
        })
    }

    fn suspend(&mut self, body: &mut dyn FnMut()) -> io::Result<()> {
        restore();
        body();
        println!("\nPress Enter to go back to kd.");
        // Raw mode first: it hands over keys that were typed without an Enter, to be dropped.
        enable_raw_mode()?;
        drain()?;
        while !is_enter(&event::read()?) {}
        enter()?;
        drain()
    }
}

fn is_enter(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.code == KeyCode::Enter && key.kind == KeyEventKind::Press)
}

/// Drops everything the user typed so far.
fn drain() -> io::Result<()> {
    while event::poll(Duration::ZERO)? {
        event::read()?;
    }
    Ok(())
}

/// Whether the terminal is set up and still has to be put back.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Puts the terminal back on every way out, panics included.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        restore();
    }
}

fn enter() -> io::Result<()> {
    ACTIVE.store(true, Ordering::SeqCst);
    enable_raw_mode()?;
    execute!(
        stdout(),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )
}

fn restore() {
    // Leaving the alternate screen twice would put the cursor on top of a panic report.
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let _ = execute!(
        stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
}

/// Runs `body` with the terminal set up for a full screen interface.
pub fn with(
    body: impl FnOnce(&mut DefaultTerminal, &mut dyn Input, Depth) -> Result<()>,
) -> Result<()> {
    ensure!(
        stdout().is_terminal(),
        "the interface needs a terminal on standard output"
    );
    // The report of a panic on this thread must land on the normal screen, so the terminal is
    // restored first. Other threads leave the interface running.
    let before = Arc::new(panic::take_hook());
    let (report, ui) = (Arc::clone(&before), thread::current().id());
    panic::set_hook(Box::new(move |info| {
        if thread::current().id() == ui {
            restore();
        }
        report(info);
    }));
    let result = {
        let _restore = Restore;
        enter()?;
        let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
        body(
            &mut terminal,
            &mut Keyboard,
            Depth::detect(|key| env::var(key).ok()),
        )
    };
    panic::set_hook(Box::new(move |info| before(info)));
    result
}
