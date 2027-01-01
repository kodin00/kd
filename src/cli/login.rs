//! Signing in and out. The vendor's own command does it; kd only hands over the terminal.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::{
    config::{Config, ProviderId},
    event::{AgentEvent, Decision, PermissionRequest},
    process::Spec,
    provider::{
        self, Host, Launch,
        acp::Acp,
        auth::{self, Status},
    },
};

use super::App;

/// Nobody is watching while a sign-in is checked, and it may not take forever.
struct Quiet {
    until: Instant,
}

impl Host for Quiet {
    fn emit(&self, _: AgentEvent) {}

    fn ask(&self, _: PermissionRequest) -> Decision {
        Decision::Deny
    }

    fn cancelled(&self) -> bool {
        Instant::now() > self.until
    }
}

impl App<'_> {
    /// How to start a provider's CLI in this project.
    pub(super) fn vendor(&self, config: &Config, id: ProviderId) -> Result<Spec> {
        let config = config.provider(id);
        Ok(Spec {
            program: provider::locate(id, &config, &self.paths, &self.path)?,
            args: Vec::new(),
            env: provider::environment(id, &config),
            cwd: self.paths.project.clone(),
        })
    }

    pub(super) fn login(&mut self, id: ProviderId, method: Option<&str>) -> Result<()> {
        let args = auth::login_args(id, method)?;
        let (config, _) = Config::load(&self.paths)?;
        let spec = self.vendor(&config, id)?;
        let name = id.label();
        writeln!(
            self.out,
            "Handing over to {name}. kd never sees your credentials."
        )?;
        self.out.flush()?;
        if !auth::hand_over(&spec, args)?.success() {
            bail!("{name} did not finish signing in");
        }
        match auth::status(id, &spec) {
            Status::SignedIn => {}
            Status::SignedOut => bail!("{name} still says you are signed out"),
            Status::Unknown => self.try_out(id, spec)?,
        }
        writeln!(self.out, "{} {name} is ready. Gas!", self.style.good("✓"))?;
        Ok(())
    }

    /// Opens a session to find out whether a sign-in works, for a CLI that cannot say.
    fn try_out(&self, id: ProviderId, spec: Spec) -> Result<()> {
        if id != ProviderId::Antigravity {
            bail!(
                "{} did not answer when asked whether you are signed in",
                id.label()
            );
        }
        let scratch = tempfile::tempdir()?;
        Acp::new(Launch {
            provider: id,
            spec,
            model: None,
            effort: None,
            instructions: String::new(),
            resume: None,
            spent: 0.0,
            mcp: Vec::new(),
            socket: None,
            trusted: false,
            project: self.paths.project.clone(),
            kd: self.kd.clone(),
            scratch: scratch.path().to_path_buf(),
            codex_home: self.paths.codex.clone(),
        })
        .verify(&Quiet {
            until: Instant::now() + Duration::from_secs(60),
        })
    }

    pub(super) fn logout(&mut self, id: ProviderId) -> Result<()> {
        let args = auth::logout_args(id)?;
        let (config, _) = Config::load(&self.paths)?;
        if !auth::hand_over(&self.vendor(&config, id)?, args)?.success() {
            bail!("{} did not finish signing out", id.label());
        }
        writeln!(
            self.out,
            "{} signed out of {}",
            self.style.good("✓"),
            id.label()
        )?;
        Ok(())
    }
}
