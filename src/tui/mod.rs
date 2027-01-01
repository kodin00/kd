//! The terminal interface.

mod board;
mod command;
mod composer;
mod markdown;
mod modal;
mod render;
mod splash;
mod state;
#[cfg(test)]
mod testing;
mod text;
mod theme;
mod transcript;

use std::sync::mpsc::{Receiver, Sender};

use anyhow::Result;

use crate::{
    config::Mode,
    event::{EngineEvent, UiAction},
};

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

/// Runs the interface until the user quits.
pub fn run(
    _boot: Boot,
    _events: &Receiver<EngineEvent>,
    _actions: &Sender<UiAction>,
) -> Result<()> {
    Ok(())
}
