//! `kd doctor`: what works, what does not, and what to type next.

use std::{process::ExitCode, thread};

use anyhow::Result;

use crate::{
    config::{Config, ProviderId},
    git::Repo,
    mcp::catalog,
    provider::auth::{self, Status},
    skills,
};

use super::App;

impl App<'_> {
    /// Fails when no provider can work.
    pub(super) fn doctor(&mut self) -> Result<ExitCode> {
        let config = Config::load(&self.paths)?;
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
        let mut ready = false;
        for (id, state) in found {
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
            ready |= usable;
            let mark = if usable {
                self.style.good("●")
            } else {
                self.style.dim("○")
            };
            let name = id.label();
            writeln!(
                self.out,
                "{mark} {}{}{fact}",
                self.style.strong(name),
                super::pad(name, 14)
            )?;
            if !hint.is_empty() {
                writeln!(self.out, "  {hint}")?;
            }
        }
        let (servers, mut warnings) = catalog::discover(&self.paths);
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
            return Ok(ExitCode::SUCCESS);
        }
        writeln!(
            self.out,
            "{} No provider is ready. Sign in to one: `kd login claude`",
            self.style.bad("✗")
        )?;
        Ok(ExitCode::FAILURE)
    }
}
