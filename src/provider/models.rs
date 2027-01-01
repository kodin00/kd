//! Which models a provider offers, asked of the vendor's own CLI, and what people call them.

use anyhow::{Result, bail};

use crate::{config::ProviderId, event::ModelInfo, process::Spec};

/// Lists the models this account may use, the provider's default first. Never opens a browser.
pub fn list(id: ProviderId, _spec: &Spec) -> Result<Vec<ModelInfo>> {
    bail!("{} cannot list its models yet", id.label())
}

/// The full name people know a model by, made from its id alone: `claude-opus-5-6` is
/// `Claude Opus 5.6`. An id of an unknown shape stays as it is.
#[must_use]
pub fn full_name(id: ProviderId, model: &str) -> String {
    // Claude Code marks the variant with a long context window like this.
    let (base, long) = match model.strip_suffix("[1m]") {
        Some(base) => (base, " (1M context)"),
        None => (model, ""),
    };
    let parts: Vec<&str> = base.split('-').collect();
    let name = match (id, parts.as_slice()) {
        (ProviderId::Claude, ["opus" | "sonnet" | "haiku" | "fable"]) => {
            format!("Claude {}", capital(base))
        }
        (ProviderId::Kiro, ["auto"]) => "Kiro Auto".into(),
        (_, ["gpt", rest @ ..]) if !rest.is_empty() => {
            let rest: Vec<_> = rest.iter().map(|part| capital(part)).collect();
            format!("GPT-{}", rest.join("-"))
        }
        (_, ["claude" | "gemini", rest @ ..]) if !rest.is_empty() => words(&parts),
        _ => return model.to_string(),
    };
    format!("{name}{long}")
}

/// The name to show for a listed model. Providers often leave their own name out of it, or repeat
/// the id.
pub(super) fn name_of(id: ProviderId, model: &str, given: &str) -> String {
    let full = full_name(id, model);
    let vendor = full.split([' ', '-']).next().unwrap_or_default();
    let complete = given
        .get(..vendor.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(vendor));
    if given.is_empty() || given == model || (full != model && !complete) {
        full
    } else {
        given.to_string()
    }
}

/// `["claude", "haiku", "4", "5", "20251001"]` as `Claude Haiku 4.5`.
fn words(parts: &[&str]) -> String {
    let number = |part: &str| part.chars().all(|c| c.is_ascii_digit() || c == '.');
    let mut name = String::new();
    let mut after_number = false;
    for part in parts {
        // A release date, or the alias for the newest one.
        if *part == "latest" || (part.len() == 8 && number(part)) {
            continue;
        }
        if !name.is_empty() {
            name.push(if after_number && number(part) {
                '.'
            } else {
                ' '
            });
        }
        after_number = number(part);
        name.push_str(&capital(part));
    }
    name
}

fn capital(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::super::testing::launch;
    use super::*;

    #[test]
    fn says_why_there_are_none() {
        let dir = tempfile::tempdir().unwrap();
        for id in ProviderId::ALL {
            let error = list(id, &launch(id, dir.path(), "exit 1").spec).unwrap_err();
            assert!(error.to_string().contains(id.label()), "{error}");
        }
    }

    #[test]
    fn listed_names_get_their_vendor() {
        use ProviderId::{Antigravity, Claude, Codex, Kiro};
        for (provider, id, given, name) in [
            (Claude, "claude-opus-5-6", "Opus 5.6", "Claude Opus 5.6"),
            (Codex, "gpt-6.2-sol", "GPT-6.2-Sol", "GPT-6.2-Sol"),
            (Antigravity, "gemini-4-neon", "Neon", "Gemini 4 Neon"),
            (
                Antigravity,
                "gemini-4-neon-high",
                "Gemini 4 Neon (High)",
                "Gemini 4 Neon (High)",
            ),
            (
                Kiro,
                "claude-opus-5.5",
                "claude-opus-5.5",
                "Claude Opus 5.5",
            ),
            (Kiro, "kimi-k3", "Kimi K3", "Kimi K3"),
            (Kiro, "kimi-k3", "", "kimi-k3"),
        ] {
            assert_eq!(name_of(provider, id, given), name);
        }
    }

    #[test]
    fn ids_become_full_names() {
        use ProviderId::{Antigravity, Claude, Codex, Kiro};
        for (provider, id, name) in [
            (Claude, "claude-opus-5-6", "Claude Opus 5.6"),
            (Claude, "claude-sonnet-5", "Claude Sonnet 5"),
            (Claude, "claude-haiku-4-5-20251001", "Claude Haiku 4.5"),
            (Claude, "claude-3-5-haiku-latest", "Claude 3.5 Haiku"),
            (
                Claude,
                "claude-opus-5-6[1m]",
                "Claude Opus 5.6 (1M context)",
            ),
            (Claude, "opus", "Claude Opus"),
            (Kiro, "claude-opus-5.5", "Claude Opus 5.5"),
            (Kiro, "auto", "Kiro Auto"),
            (Kiro, "kimi-k3", "kimi-k3"),
            (Codex, "gpt-6.2-sol", "GPT-6.2-Sol"),
            (Codex, "gpt-5.5", "GPT-5.5"),
            (Antigravity, "gemini-4-neon", "Gemini 4 Neon"),
            (Antigravity, "gemini-3.1-pro-high", "Gemini 3.1 Pro High"),
            (Codex, "opus", "opus"),
            (Codex, "gpt", "gpt"),
            (Claude, "", ""),
        ] {
            assert_eq!(full_name(provider, id), name);
        }
    }
}
