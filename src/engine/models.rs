//! Which model the user means, and which one they picked last.

use std::{fs, path::PathBuf, thread};

use anyhow::{Result, bail};

use super::{Shared, lock};
use crate::{
    config::{Config, ProviderId},
    event::{EngineEvent, ModelInfo},
    paths::Paths,
    process::Spec,
    provider,
    session::{Choice, write_private},
};

/// What one provider offers, or why it offers nothing.
pub type Offer = (ProviderId, Result<Vec<ModelInfo>, String>);

/// Asks one provider's CLI for its models.
pub fn ask(config: &Config, paths: &Paths, path: &str, id: ProviderId) -> Result<Vec<ModelInfo>> {
    let settings = config.provider(id);
    let spec = Spec {
        program: provider::locate(id, &settings, paths, path)?,
        args: Vec::new(),
        env: provider::environment(id, &settings),
        cwd: paths.project.clone(),
    };
    provider::models::list(id, &spec)
}

/// Asks several providers at the same time.
pub fn ask_all(config: &Config, paths: &Paths, path: &str, ids: &[ProviderId]) -> Vec<Offer> {
    thread::scope(|scope| {
        let asked: Vec<_> = ids
            .iter()
            .map(|&id| (id, scope.spawn(move || ask(config, paths, path, id))))
            .collect();
        asked
            .into_iter()
            .map(|(id, answer)| {
                let models = answer.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!(
                        "could not read the models of {}",
                        id.label()
                    ))
                });
                (id, models.map_err(|error| format!("{error:#}")))
            })
            .collect()
    })
}

impl Shared {
    /// Tells the interface what every provider offers, each as soon as it answers.
    pub(super) fn refresh_models(self: &std::sync::Arc<Self>) {
        for provider in ProviderId::ALL {
            let shared = std::sync::Arc::clone(self);
            thread::spawn(move || {
                let config = lock(&shared.config).clone();
                let found = ask(&config, &shared.paths, &shared.path, provider);
                let (models, problem) = match found {
                    Ok(models) => {
                        lock(&shared.offers).insert(provider, models.clone());
                        (models, None)
                    }
                    Err(error) => {
                        lock(&shared.offers).remove(&provider);
                        (Vec::new(), Some(format!("{error:#}")))
                    }
                };
                shared.emit(EngineEvent::Models {
                    provider,
                    models,
                    problem,
                });
            });
        }
    }

    /// The models of these providers. Only asks the ones that have not answered before.
    pub(super) fn offers(&self, ids: &[ProviderId]) -> Vec<Offer> {
        let known = lock(&self.offers).clone();
        let missing: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| !known.contains_key(id))
            .collect();
        let config = lock(&self.config).clone();
        let asked = ask_all(&config, &self.paths, &self.path, &missing);
        for (id, models) in &asked {
            if let Ok(models) = models {
                lock(&self.offers).insert(*id, models.clone());
            }
        }
        let known = known.into_iter().map(|(id, models)| (id, Ok(models)));
        let all: Vec<Offer> = known.chain(asked).collect();
        ids.iter()
            .filter_map(|id| all.iter().find(|(other, _)| other == id).cloned())
            .collect()
    }

    /// Finds the model for `provider[:model][/effort]` or for a name such as `opus 5.6`.
    pub(super) fn resolve(&self, wanted: &str) -> Result<Choice> {
        let (provider, rest) = match wanted.split_once(':') {
            Some((name, rest)) if name.parse::<ProviderId>().is_ok() => (name.parse().ok(), rest),
            _ => match wanted.parse::<ProviderId>() {
                Ok(id) => (Some(id), ""),
                Err(_) => (None, wanted),
            },
        };
        let (name, effort) = match rest.rsplit_once('/') {
            Some((name, effort)) => (name.trim(), Some(effort.trim().to_lowercase())),
            None => (rest.trim(), None),
        };
        if provider.is_none() && name.is_empty() {
            bail!("say which model, for example `claude:opus`");
        }
        let ids = provider.map_or(ProviderId::ALL.to_vec(), |id| vec![id]);
        let offers = self.offers(&ids);
        let models: Vec<_> = offers
            .iter()
            .filter_map(|(_, models)| models.as_ref().ok())
            .flatten()
            .collect();
        let model = match (find(&models, name), provider) {
            (Some(model), _) => model.clone(),
            // The user may know a model that the list leaves out.
            (None, Some(id)) if !models.is_empty() && !name.contains(char::is_whitespace) => {
                ModelInfo {
                    provider: id,
                    id: name.to_string(),
                    name: name.to_string(),
                    about: String::new(),
                    efforts: Vec::new(),
                }
            }
            _ => {
                let problems: Vec<_> = offers
                    .into_iter()
                    .filter_map(|(_, models)| models.err())
                    .collect();
                bail!(
                    "no model like `{wanted}`. {}",
                    if problems.is_empty() {
                        "See `/model` or `kd models`".to_string()
                    } else {
                        problems.join("\n")
                    }
                );
            }
        };
        if let Some(effort) = &effort
            && !model.efforts.is_empty()
            && !model.efforts.contains(effort)
        {
            bail!(
                "{} has no `{effort}` effort. It takes: {}",
                model.name,
                model.efforts.join(", ")
            );
        }
        Ok(Choice { model, effort })
    }
}

/// An exact id or name first, then the first model that has every word. Providers list their
/// newest models first.
fn find<'a>(models: &[&'a ModelInfo], wanted: &str) -> Option<&'a ModelInfo> {
    let plain = |text: &str| text.to_lowercase().replace(['-', '_'], " ");
    let wanted = plain(wanted);
    models
        .iter()
        .find(|model| plain(&model.id) == wanted || plain(&model.name) == wanted)
        .or_else(|| {
            models.iter().find(|model| {
                let all = plain(&format!("{} {} {}", model.name, model.id, model.provider));
                wanted.split_whitespace().all(|word| all.contains(word))
            })
        })
        .copied()
}

fn file(paths: &Paths) -> PathBuf {
    paths.data.join("model.json")
}

/// The model the user picked last, in any project.
pub fn last(paths: &Paths) -> Option<Choice> {
    serde_json::from_slice(&fs::read(file(paths)).ok()?).ok()
}

pub fn remember(paths: &Paths, choice: &Choice) -> Result<()> {
    write_private(&file(paths), &serde_json::to_vec_pretty(choice)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: ProviderId, id: &str, name: &str) -> ModelInfo {
        ModelInfo {
            provider,
            id: id.into(),
            name: name.into(),
            about: String::new(),
            efforts: Vec::new(),
        }
    }

    #[test]
    fn finds_the_model_people_mean() {
        let all = [
            model(ProviderId::Claude, "claude-opus-5-6", "Claude Opus 5.6"),
            model(ProviderId::Claude, "claude-opus-5", "Claude Opus 5"),
            model(ProviderId::Antigravity, "gemini-4-neon", "Gemini 4 Neon"),
            model(ProviderId::Codex, "gpt-6.2-sol", "GPT-6.2-Sol"),
        ];
        let all: Vec<_> = all.iter().collect();
        for (wanted, id) in [
            ("opus", "claude-opus-5-6"),
            ("Claude Opus 5", "claude-opus-5"),
            ("claude-opus-5-6", "claude-opus-5-6"),
            ("neon", "gemini-4-neon"),
            ("gemini neon", "gemini-4-neon"),
            ("codex sol", "gpt-6.2-sol"),
            ("", "claude-opus-5-6"),
        ] {
            assert_eq!(find(&all, wanted).unwrap().id, id, "{wanted}");
        }
        assert_eq!(find(&all, "llama"), None);
    }

    #[test]
    fn the_last_pick_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(dir.path());
        assert_eq!(last(&paths), None);
        let choice = Choice {
            model: model(ProviderId::Kiro, "auto", "Auto"),
            effort: Some("high".into()),
        };
        remember(&paths, &choice).unwrap();
        assert_eq!(last(&paths), Some(choice));
    }
}
