//! When kd answers a permission question itself, and when the user has to.

use std::path::{Component, Path, PathBuf};

use crate::{
    config::Mode,
    event::{Decision, ToolKind},
};

/// Editing these can run code later or change what kd allows, so "edit freely" excludes them.
const SENSITIVE: [&str; 8] = [
    ".git",
    ".kd",
    ".claude",
    ".codex",
    ".gemini",
    ".kiro",
    ".githooks",
    ".mcp.json",
];

/// Decides from the mode alone. `None` means ask the user.
#[must_use]
pub fn decide(mode: Mode, kind: ToolKind, paths: &[PathBuf], project: &Path) -> Option<Decision> {
    let inside = !paths.is_empty() && paths.iter().all(|path| is_inside(path, project));
    match (mode, kind) {
        (Mode::Yolo, _) => Some(Decision::Once),
        (_, ToolKind::Read) if inside => Some(Decision::Once),
        (Mode::Plan, ToolKind::Read) | (Mode::Ask, _) => None,
        (Mode::Plan, _) => Some(Decision::Deny),
        (Mode::Edits, ToolKind::Edit)
            if inside && !paths.iter().any(|p| is_sensitive(p, project)) =>
        {
            Some(Decision::Once)
        }
        (Mode::Edits, _) => None,
    }
}

/// True when `path` stays inside `project` after resolving `..` and every symlink that exists.
fn is_inside(path: &Path, project: &Path) -> bool {
    let Ok(root) = project.canonicalize() else {
        return false;
    };
    let mut resolved = PathBuf::new();
    for part in project.join(path).components() {
        match part {
            Component::ParentDir => {
                resolved.pop();
            }
            part => resolved.push(part),
        }
        if let Ok(real) = resolved.canonicalize() {
            resolved = real;
        } else if resolved.is_symlink() {
            // A dangling link: writing through it would land somewhere we cannot check.
            return false;
        }
    }
    resolved.starts_with(root)
}

fn is_sensitive(path: &Path, project: &Path) -> bool {
    let full = project.join(path);
    let relative = full.strip_prefix(project).unwrap_or(&full);
    relative.components().any(|part| {
        SENSITIVE
            .iter()
            .any(|name| part.as_os_str().eq_ignore_ascii_case(name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn check(mode: Mode, kind: ToolKind, path: &str, project: &Path) -> Option<Decision> {
        decide(mode, kind, &[PathBuf::from(path)], project)
    }

    #[test]
    fn modes_map_to_answers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let yes = Some(Decision::Once);
        assert_eq!(check(Mode::Yolo, ToolKind::Execute, "x", root), yes);
        assert_eq!(check(Mode::Plan, ToolKind::Read, "x", root), yes);
        assert_eq!(
            check(Mode::Plan, ToolKind::Edit, "x", root),
            Some(Decision::Deny)
        );
        assert_eq!(
            check(Mode::Plan, ToolKind::Execute, "x", root),
            Some(Decision::Deny)
        );
        assert_eq!(check(Mode::Ask, ToolKind::Edit, "x", root), None);
        assert_eq!(check(Mode::Edits, ToolKind::Edit, "src/x.rs", root), yes);
        assert_eq!(check(Mode::Edits, ToolKind::Execute, "x", root), None);
        assert_eq!(decide(Mode::Edits, ToolKind::Edit, &[], root), None);
    }

    #[test]
    fn leaving_the_project_always_asks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        fs::create_dir_all(root.join("src")).unwrap();
        symlink("/etc", root.join("link")).unwrap();
        symlink("/nonexistent/target", root.join("dangling")).unwrap();
        for path in [
            "../x",
            "src/../../x",
            "/etc/passwd",
            "link/passwd",
            "dangling",
        ] {
            assert_eq!(
                check(Mode::Edits, ToolKind::Edit, path, &root),
                None,
                "{path}"
            );
            assert_eq!(
                check(Mode::Plan, ToolKind::Read, path, &root),
                None,
                "{path}"
            );
        }
        assert_eq!(
            check(Mode::Edits, ToolKind::Edit, "x", &root.join("gone")),
            None
        );
    }

    #[test]
    fn config_that_runs_code_always_asks() {
        let dir = tempfile::tempdir().unwrap();
        for path in [
            ".git/hooks/pre-commit",
            ".Claude/settings.json",
            "a/.mcp.json",
            ".kd/config.toml",
        ] {
            assert_eq!(
                check(Mode::Edits, ToolKind::Edit, path, dir.path()),
                None,
                "{path}"
            );
        }
    }
}
