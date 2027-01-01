//! Which project servers the user agreed to run.
//!
//! Approval is bound to the project, the name and a hash of the definition, so a later commit that
//! swaps the command has to be approved again.

use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, Permissions},
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
};

use anyhow::{Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{paths::Paths, skills::read_capped};

const MAX_BYTES: u64 = 4_000_000;

/// Approved definitions: project path, then server name, then hash.
#[derive(Default)]
pub(super) struct Store(BTreeMap<String, BTreeMap<String, String>>);

impl Store {
    /// A damaged file is an error, never an empty store: saving over it would lose approvals.
    pub(super) fn load(paths: &Paths) -> Result<Self> {
        let file = file(paths);
        let Some(text) = read_capped(&file, MAX_BYTES)? else {
            return Ok(Self::default());
        };
        serde_json::from_str(&text)
            .map(Self)
            .with_context(|| format!("{} is damaged", file.display()))
    }

    pub(super) fn allows(&self, paths: &Paths, name: &str, raw: &Value) -> bool {
        self.0
            .get(&project(paths))
            .and_then(|servers| servers.get(name))
            .is_some_and(|hash| *hash == digest(raw))
    }

    pub(super) fn allow(&mut self, paths: &Paths, name: &str, raw: &Value) {
        self.0
            .entry(project(paths))
            .or_default()
            .insert(name.into(), digest(raw));
    }

    pub(super) fn revoke(&mut self, paths: &Paths, name: &str) {
        let project = project(paths);
        if let Some(servers) = self.0.get_mut(&project) {
            servers.remove(name);
            if servers.is_empty() {
                self.0.remove(&project);
            }
        }
    }

    /// Replaces the file in one step. Another user must not read or plant approvals.
    pub(super) fn save(&self, paths: &Paths) -> Result<()> {
        let file = file(paths);
        let attempt = || format!("could not write {}", file.display());
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&paths.data)
            .and_then(|()| fs::set_permissions(&paths.data, Permissions::from_mode(0o700)))
            .with_context(attempt)?;
        // Created with mode 0600.
        let mut temp = tempfile::NamedTempFile::new_in(&paths.data).with_context(attempt)?;
        temp.write_all(&serde_json::to_vec_pretty(&self.0)?)
            .with_context(attempt)?;
        temp.persist(&file).with_context(attempt)?;
        Ok(())
    }
}

fn file(paths: &Paths) -> PathBuf {
    paths.data.join("trust.json")
}

/// Symlinked and real paths to a checkout are the same project.
fn project(paths: &Paths) -> String {
    paths
        .project
        .canonicalize()
        .unwrap_or_else(|_| paths.project.clone())
        .to_string_lossy()
        .into_owned()
}

/// Hashes the parsed value, so reformatting the file keeps the approval.
fn digest(raw: &Value) -> String {
    Sha256::digest(raw.to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sandbox() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(dir.path());
        (dir, paths)
    }

    #[test]
    fn approvals_survive_a_round_trip() {
        let (_dir, paths) = sandbox();
        let raw = json!({ "command": "x" });
        let mut store = Store::load(&paths).unwrap();
        assert!(!store.allows(&paths, "a", &raw));
        store.allow(&paths, "a", &raw);
        store.save(&paths).unwrap();

        let mut store = Store::load(&paths).unwrap();
        assert!(store.allows(&paths, "a", &raw));
        assert!(!store.allows(&paths, "b", &raw));
        assert!(!store.allows(&paths, "a", &json!({ "command": "y" })));
        let mut elsewhere = paths.clone();
        elsewhere.project = paths.home.clone();
        assert!(!store.allows(&elsewhere, "a", &raw));

        store.revoke(&elsewhere, "a");
        store.revoke(&paths, "a");
        assert!(!store.allows(&paths, "a", &raw));
        assert!(store.0.is_empty());
    }

    #[test]
    fn files_are_private_even_when_the_directory_was_not() {
        let (_dir, paths) = sandbox();
        fs::create_dir_all(&paths.data).unwrap();
        fs::set_permissions(&paths.data, Permissions::from_mode(0o755)).unwrap();
        Store::default().save(&paths).unwrap();
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(file(&paths)), 0o600);
        assert_eq!(mode(paths.data.clone()), 0o700);
    }

    #[test]
    fn damaged_or_unwritable_stores_are_reported() {
        let (_dir, paths) = sandbox();
        fs::create_dir_all(&paths.data).unwrap();
        fs::write(file(&paths), "{").unwrap();
        assert!(Store::load(&paths).is_err());

        let mut blocked = paths.clone();
        blocked.data = file(&paths);
        assert!(Store::default().save(&blocked).is_err());
    }

    #[test]
    fn digests_are_hex_and_ignore_formatting() {
        let compact: Value = serde_json::from_str(r#"{"a":1,"b":2}"#).unwrap();
        let spaced: Value = serde_json::from_str("{ \"a\": 1,\n \"b\": 2 }").unwrap();
        assert_eq!(digest(&compact), digest(&spaced));
        assert_eq!(
            digest(&json!({})),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
    }
}
