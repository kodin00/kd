//! `kd doctor`: what works, what does not, and what to type next.

use std::{process::ExitCode, thread};

use anyhow::Result;

use crate::{
    config::ProviderId,
    git::Repo,
    mcp::catalog,
    provider::auth::{self, Status},
    skills,
};

use super::{App, Flags};

impl App<'_> {
    /// Fails when the orchestrator cannot work.
    pub(super) fn doctor(&mut self, flags: &Flags) -> Result<ExitCode> {
        let (config, mut warnings) = self.config(flags)?;
        // Every probe starts a vendor CLI, and some take a second to wake up.
        let found: Vec<_> = thread::scope(|scope| {
            let probes = ProviderId::ALL.map(|id| {
                let spec = self.vendor(&config, id);
                scope.spawn(move || {
                    let spec = spec.ok()?;
                    Some((auth::version(&spec)?, auth::status(id, &spec)))
                })
            });
            ProviderId::ALL
                .into_iter()
                .zip(probes.map(|probe| probe.join().ok().flatten()))
                .collect()
        });
        let lead = config.lead().provider;
        let mut ready = false;
        for (id, state) in found {
            let seats: Vec<_> = config
                .crew
                .iter()
                .filter(|(_, role)| role.provider == id)
                .map(|(name, _)| name.as_str())
                .collect();
            let seats = seats.join(", ");
            let (fact, hint) = match &state {
                None => (
                    self.style.dim("not installed"),
                    format!("See {}", auth::docs(id)),
                ),
                Some((version, status)) => {
                    let (word, hint) = match status {
                        Status::SignedIn => (self.style.good("signed in"), String::new()),
                        Status::SignedOut => (
                            self.style.bad("signed out"),
                            format!("Run `kd login {}`", id.id()),
                        ),
                        Status::Unknown => (
                            self.style.warn("sign-in unknown"),
                            format!("`kd login {}` signs in and checks", id.id()),
                        ),
                    };
                    (
                        format!(
                            "{word}  {}",
                            self.style.dim(&crate::tui::text::one_line(version))
                        ),
                        hint,
                    )
                }
            };
            let usable = state.is_some_and(|(_, status)| status != Status::SignedOut);
            ready |= usable && id == lead;
            let mark = match (usable, seats.is_empty()) {
                (true, _) => self.style.good("●"),
                (false, true) => self.style.dim("○"),
                (false, false) => self.style.bad("●"),
            };
            let name = id.label();
            writeln!(
                self.out,
                "{mark} {}{}{fact}",
                self.style.strong(name),
                super::pad(name, 14)
            )?;
            if !seats.is_empty() {
                writeln!(self.out, "  {}", self.style.dim(&format!("seats: {seats}")))?;
            }
            if !hint.is_empty() {
                writeln!(self.out, "  {hint}")?;
            }
        }
        let (servers, complaints) = catalog::discover(&self.paths);
        warnings.extend(complaints);
        let waiting = servers.iter().filter(|server| !server.trusted).count();
        writeln!(
            self.out,
            "\n{} skills, {} MCP servers{}",
            skills::discover(&self.paths).len(),
            servers.len() - waiting,
            if waiting > 0 {
                format!(", {waiting} waiting for your trust (`kd mcp`)")
            } else {
                String::new()
            }
        )?;
        if Repo::find(&self.paths.project).is_none() {
            warnings.push("This is not a git repository, so there is no undo and workers share one directory.".into());
        }
        self.warn(&warnings)?;
        if ready {
            writeln!(
                self.out,
                "{} {} can lead. Kerjain dong!",
                self.style.good("✓"),
                lead.label()
            )?;
            return Ok(ExitCode::SUCCESS);
        }
        let hint = "sign in, or seat another one with `--crew mandor=<provider>`";
        writeln!(
            self.out,
            "{} {} leads the crew but is not ready: {hint}",
            self.style.bad("✗"),
            lead.label()
        )?;
        Ok(ExitCode::FAILURE)
    }
}
