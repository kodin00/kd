//! Skills inside Claude Code plugins the user installed and enabled.

use std::{collections::BTreeMap, path::Path};

use serde_json::Value;

use super::{Root, is_inside, one_line, read_capped};
use crate::paths::Paths;

const MAX_JSON_BYTES: u64 = 4_000_000;

/// The skill directories of every enabled plugin, in a stable order.
pub(super) fn roots(paths: &Paths) -> Vec<Root> {
    let Some(registry) = read_json(&paths.claude.join("plugins/installed_plugins.json")) else {
        return Vec::new();
    };
    let Some(plugins) = registry["plugins"].as_object() else {
        return Vec::new();
    };
    let enabled = enabled(paths);
    plugins
        .iter()
        .filter(|(key, _)| enabled.get(*key) == Some(&true))
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .filter_map(|(key, installs)| plugin_roots(paths, key, installs))
        .flatten()
        .collect()
}

/// `enabledPlugins` from the settings files, later ones win like in Claude Code.
fn enabled(paths: &Paths) -> BTreeMap<String, bool> {
    let project = paths.project.join(".claude");
    [
        paths.claude.join("settings.json"),
        project.join("settings.json"),
        project.join("settings.local.json"),
    ]
    .iter()
    .filter_map(|file| read_json(file))
    .filter_map(|settings| settings["enabledPlugins"].as_object().cloned())
    .flatten()
    .map(|(key, value)| (key, value == Value::Bool(true)))
    .collect()
}

fn plugin_roots(paths: &Paths, key: &str, installs: &Value) -> Option<Vec<Root>> {
    let dir = installs
        .as_array()?
        .iter()
        .filter(|install| applies(paths, install))
        .filter_map(|install| install["installPath"].as_str())
        .map(|path| paths.project.join(path))
        .find(|path| path.is_dir())?;
    let manifest = read_json(&dir.join(".claude-plugin/plugin.json")).unwrap_or_default();
    let name = manifest["name"]
        .as_str()
        .or_else(|| key.split('@').next())
        .map(one_line)
        .filter(|name| !name.is_empty())?;
    let root = |sub: &str| Root {
        prefix: Some(name.clone()),
        confine: Some(dir.clone()),
        ..Root::user(dir.join(sub), "claude plugin")
    };
    let mut roots: Vec<Root> = declared(&manifest["skills"])
        .into_iter()
        .map(root)
        .filter(|root| is_inside(&root.dir, &dir))
        .collect();
    if dir.join("skills").is_dir() {
        roots.insert(0, root("skills"));
    } else if roots.is_empty() && dir.join("SKILL.md").is_file() {
        roots.push(root(""));
    }
    Some(roots)
}

/// Project installs only count in their own project.
fn applies(paths: &Paths, install: &Value) -> bool {
    match install["scope"].as_str() {
        Some("user" | "managed") => true,
        Some("project" | "local") => install["projectPath"]
            .as_str()
            .is_some_and(|path| same_dir(Path::new(path), &paths.project)),
        _ => false,
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// A plugin manifest may list one directory or several.
fn declared(skills: &Value) -> Vec<&str> {
    match skills {
        Value::String(one) => vec![one],
        Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// Plugins are optional extras, so an unreadable file just contributes nothing.
fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&read_capped(path, MAX_JSON_BYTES).ok()??).ok()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::skills::discover;

    struct Fixture {
        _dir: tempfile::TempDir,
        paths: Paths,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths::sandbox(dir.path());
            Self { _dir: dir, paths }
        }

        fn json(&self, path: &Path, value: &Value) {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, value.to_string()).unwrap();
        }

        fn registry(&self, value: &Value) {
            self.json(
                &self.paths.claude.join("plugins/installed_plugins.json"),
                value,
            );
        }

        fn enable(&self, plugins: &Value) {
            let settings = json!({ "enabledPlugins": plugins });
            self.json(&self.paths.claude.join("settings.json"), &settings);
        }

        fn skill(&self, dir: &str) {
            let dir = self.paths.home.join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"), "---\ndescription: d\n---\n").unwrap();
        }

        fn install(&self, dir: &str) -> Value {
            json!([{ "scope": "user", "installPath": self.paths.home.join(dir) }])
        }

        fn names(&self) -> Vec<String> {
            let skills = discover(&self.paths);
            assert!(skills.iter().all(|skill| skill.source == "claude plugin"));
            skills.into_iter().map(|skill| skill.name).collect()
        }
    }

    #[test]
    fn enabled_plugins_are_namespaced() {
        let fixture = Fixture::new();
        fixture.skill("p/one/skills/lint");
        fixture.skill("p/off/skills/no");
        fixture.skill("p/unset/skills/no");
        fixture.registry(&json!({ "version": 2, "plugins": {
            "one@market": fixture.install("p/one"),
            "off@market": fixture.install("p/off"),
            "unset@market": fixture.install("p/unset"),
            "gone@market": fixture.install("p/gone"),
            "odd@market": "not a list",
        }}));
        fixture.enable(&json!({
            "one@market": true, "off@market": false, "gone@market": true, "odd@market": true,
        }));
        assert_eq!(fixture.names(), ["one:lint"]);
    }

    #[test]
    fn project_settings_override_user_settings() {
        let fixture = Fixture::new();
        fixture.skill("p/one/skills/lint");
        fixture.registry(&json!({ "plugins": { "one@m": fixture.install("p/one") } }));
        fixture.enable(&json!({ "one@m": true }));
        fixture.json(
            &fixture.paths.project.join(".claude/settings.json"),
            &json!({ "enabledPlugins": { "one@m": false } }),
        );
        assert!(fixture.names().is_empty());
    }

    #[test]
    fn manifests_rename_and_add_directories_inside_the_plugin_only() {
        let fixture = Fixture::new();
        fixture.skill("p/one/skills/a");
        fixture.skill("p/one/extra/b");
        fixture.skill("p/outside/c");
        fixture.json(
            &fixture.paths.home.join("p/one/.claude-plugin/plugin.json"),
            &json!({ "name": "nice", "skills": ["./extra", "../outside", 1] }),
        );
        fixture.skill("p/two/only");
        fixture.json(
            &fixture.paths.home.join("p/two/.claude-plugin/plugin.json"),
            &json!({ "skills": "./only" }),
        );
        fixture.skill("p/three");
        fixture.registry(&json!({ "plugins": {
            "one@m": fixture.install("p/one"),
            "two@m": fixture.install("p/two"),
            "three@m": fixture.install("p/three"),
        }}));
        fixture.enable(&json!({ "one@m": true, "two@m": true, "three@m": true }));
        assert_eq!(
            fixture.names(),
            ["nice:a", "nice:b", "three:three", "two:only"]
        );
    }

    #[test]
    fn project_installs_stay_in_their_project() {
        let fixture = Fixture::new();
        fixture.skill("p/here/skills/a");
        fixture.skill("p/there/skills/b");
        let install = |dir: &str, project: &Path| {
            json!([{
                "scope": "project",
                "projectPath": project,
                "installPath": fixture.paths.home.join(dir),
            }])
        };
        let unscoped = json!([{ "installPath": fixture.paths.home.join("p/there") }]);
        fixture.registry(&json!({ "plugins": {
            "here@m": install("p/here", &fixture.paths.project),
            "there@m": install("p/there", Path::new("/elsewhere")),
            "unscoped@m": unscoped,
        }}));
        fixture.enable(&json!({ "here@m": true, "there@m": true, "unscoped@m": true }));
        assert_eq!(fixture.names(), ["here:a"]);
    }

    #[test]
    fn broken_registries_are_ignored() {
        let fixture = Fixture::new();
        fixture.registry(&json!({ "plugins": [] }));
        assert!(fixture.names().is_empty());
        let file = fixture.paths.claude.join("plugins/installed_plugins.json");
        fs::write(file, "{").unwrap();
        assert!(fixture.names().is_empty());
    }
}
