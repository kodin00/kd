//! Which models a provider offers, asked of the vendor's own CLI.

use anyhow::{Result, bail};

use crate::{config::ProviderId, event::ModelInfo, process::Spec};

/// Lists the models this account may use, the provider's default first. Never opens a browser.
pub fn list(id: ProviderId, _spec: &Spec) -> Result<Vec<ModelInfo>> {
    bail!("{} cannot list its models yet", id.label())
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
}
