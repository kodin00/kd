//! Signing in, by handing the terminal to the vendor's own login command.
//!
//! kd never sees a password, code or token. It only asks the CLI afterwards whether it is happy.

use std::{
    io::Read,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::{
    config::ProviderId,
    process::{Spec, start},
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// What a provider says about its sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    SignedIn,
    SignedOut,
    /// The CLI has no way to tell without starting a session.
    Unknown,
}

/// Where to get a provider's CLI.
#[must_use]
pub const fn docs(id: ProviderId) -> &'static str {
    match id {
        ProviderId::Claude => "https://code.claude.com/docs/en/setup",
        ProviderId::Antigravity => "https://antigravity.google",
        ProviderId::Kiro => "https://kiro.dev/docs/cli/",
        ProviderId::Codex => "https://github.com/openai/codex",
    }
}

/// Login methods per provider, default first.
#[must_use]
pub const fn methods(id: ProviderId) -> &'static [(&'static str, &'static [&'static str])] {
    match id {
        ProviderId::Claude => &[
            ("subscription", &["auth", "login", "--claudeai"]),
            ("console", &["auth", "login", "--console"]),
            ("sso", &["auth", "login", "--sso"]),
        ],
        ProviderId::Antigravity => &[("google", &["acp", "--login"])],
        ProviderId::Kiro => &[
            ("browser", &["login"]),
            ("device", &["login", "--use-device-flow"]),
        ],
        ProviderId::Codex => &[
            ("chatgpt", &["login"]),
            ("device", &["login", "--device-auth"]),
        ],
    }
}

/// The vendor command that signs in with the given method.
pub fn login_args(id: ProviderId, method: Option<&str>) -> Result<&'static [&'static str]> {
    let all = methods(id);
    let wanted = method.unwrap_or(all[0].0);
    all.iter()
        .find(|(name, _)| *name == wanted)
        .map(|(_, args)| *args)
        .with_context(|| {
            let names: Vec<_> = all.iter().map(|(name, _)| *name).collect();
            format!(
                "{} has no `{wanted}` login. Pick one of: {}",
                id.label(),
                names.join(", ")
            )
        })
}

/// The vendor command that signs out.
pub fn logout_args(id: ProviderId) -> Result<&'static [&'static str]> {
    Ok(match id {
        ProviderId::Claude => &["auth", "logout"],
        ProviderId::Kiro | ProviderId::Codex => &["logout"],
        ProviderId::Antigravity => {
            bail!("Antigravity signs out from its own app: run `agy`, then /logout")
        }
    })
}

/// Runs a vendor command on the user's terminal.
pub fn hand_over(spec: &Spec, args: &[&str]) -> Result<ExitStatus> {
    start(&mut spec.clone().args(args).command())
        .and_then(|mut child| child.wait())
        .with_context(|| format!("could not start {}", spec.program.display()))
}

/// Asks the CLI whether it is signed in. Never opens a browser.
#[must_use]
pub fn status(id: ProviderId, spec: &Spec) -> Status {
    status_within(id, spec, PROBE_TIMEOUT)
}

pub(super) fn status_within(id: ProviderId, spec: &Spec, patience: Duration) -> Status {
    let args: &[&str] = match id {
        ProviderId::Claude => &["auth", "status", "--json"],
        ProviderId::Kiro => &["whoami", "--format", "json"],
        ProviderId::Codex => &["login", "status"],
        ProviderId::Antigravity => return Status::Unknown,
    };
    let Some((ok, output)) = probe(spec.clone().args(args).command(), patience) else {
        return Status::Unknown;
    };
    let json: Value = serde_json::from_str(&output).unwrap_or_else(|_| {
        // Kiro may print more after its JSON line.
        serde_json::from_str(output.trim_start().lines().next().unwrap_or_default())
            .unwrap_or_default()
    });
    let signed_in = match id {
        ProviderId::Claude => ok && json["loggedIn"] == true,
        ProviderId::Kiro => {
            ok && !json.is_null() && json.get("account").is_none_or(|a| !a.is_null())
        }
        _ => ok,
    };
    if signed_in {
        Status::SignedIn
    } else {
        Status::SignedOut
    }
}

/// The CLI's version line, if it runs at all.
#[must_use]
pub fn version(spec: &Spec) -> Option<String> {
    let (ok, output) = probe(spec.clone().args(["--version"]).command(), PROBE_TIMEOUT)?;
    ok.then(|| output.lines().next().unwrap_or_default().trim().to_string())
}

/// Runs a short command without a terminal. `None` when it will not start or hangs.
fn probe(mut command: Command, patience: Duration) -> Option<(bool, String)> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = start(&mut command).ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stdout.by_ref().take(256 * 1024).read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    });
    let deadline = Instant::now() + patience;
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    Some((status.success(), reader.join().ok()?))
}

#[cfg(test)]
mod tests {
    use super::super::testing::launch;
    use super::*;

    fn with(id: ProviderId, body: &str) -> Status {
        let dir = tempfile::tempdir().unwrap();
        status(id, &launch(id, dir.path(), body).spec)
    }

    #[test]
    fn reads_every_status_dialect() {
        for (id, body, expected) in [
            (
                ProviderId::Claude,
                r#"echo '{"loggedIn": true}'"#,
                Status::SignedIn,
            ),
            (
                ProviderId::Claude,
                r#"echo '{"loggedIn": false}'; exit 1"#,
                Status::SignedOut,
            ),
            (
                ProviderId::Kiro,
                r#"echo '{"accountType":"Social"}'; echo 'Profile: x'"#,
                Status::SignedIn,
            ),
            (
                ProviderId::Kiro,
                r#"echo '{"account":null}'; exit 1"#,
                Status::SignedOut,
            ),
            (
                ProviderId::Kiro,
                r#"echo '{"account":null}'"#,
                Status::SignedOut,
            ),
            (ProviderId::Codex, "exit 0", Status::SignedIn),
            (ProviderId::Codex, "exit 1", Status::SignedOut),
            (ProviderId::Antigravity, "exit 0", Status::Unknown),
        ] {
            assert_eq!(with(id, body), expected, "{id}: {body}");
        }
        let missing = Spec {
            program: "/no/such".into(),
            cwd: "/".into(),
            ..Spec::default()
        };
        assert_eq!(status(ProviderId::Claude, &missing), Status::Unknown);
    }

    #[test]
    fn login_commands_are_the_vendors_own() {
        assert_eq!(
            login_args(ProviderId::Claude, None).unwrap(),
            ["auth", "login", "--claudeai"]
        );
        assert_eq!(
            login_args(ProviderId::Codex, Some("device")).unwrap(),
            ["login", "--device-auth"]
        );
        assert!(
            login_args(ProviderId::Kiro, Some("sso"))
                .unwrap_err()
                .to_string()
                .contains("browser")
        );
        for id in ProviderId::ALL {
            assert!(docs(id).starts_with("https://") && login_args(id, None).is_ok());
            assert_eq!(logout_args(id).is_err(), id == ProviderId::Antigravity);
        }
    }

    #[test]
    fn hands_over_and_reads_versions() {
        let dir = tempfile::tempdir().unwrap();
        let spec = launch(
            ProviderId::Claude,
            dir.path(),
            r#"[ "$1" = --version ] && echo "2.1.0 (x)" || exit 4"#,
        )
        .spec;
        assert_eq!(hand_over(&spec, &["auth"]).unwrap().code(), Some(4));
        assert_eq!(version(&spec).as_deref(), Some("2.1.0 (x)"));
    }
}
