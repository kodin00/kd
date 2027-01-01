//! Skills installed for other harnesses, shared with the whole crew.

mod frontmatter;
mod plugins;

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

pub(crate) use self::frontmatter::one_line;
use crate::paths::Paths;

/// A larger `SKILL.md` is not a skill, it is a mistake or an attack on the context window.
const MAX_SKILL_BYTES: u64 = 1_000_000;
/// Headers fit in far less. Bodies are only read when a skill is used.
const HEAD_BYTES: u64 = 64 * 1024;
/// Directory entries looked at per root, so one huge root cannot hide the others.
const MAX_ENTRIES: usize = 2_000;
/// `root/skill` and `root/group/skill`.
const MAX_DEPTH: usize = 2;
const MAX_NAME_CHARS: usize = 128;
const INDEX_CHARS: usize = 200;

/// Where the supported harnesses look inside a repository.
const PROJECT_DIRS: [&str; 7] = [
    ".kd/skills",
    ".claude/skills",
    ".agents/skills",
    ".agent/skills",
    ".codex/skills",
    ".gemini/skills",
    ".kiro/skills",
];

/// A `SKILL.md` found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// Full path of the `SKILL.md`.
    pub path: PathBuf,
    /// Who installed it, for example `claude`, `codex`, `claude plugin` or `project`.
    pub source: String,
    /// The author set `disable-model-invocation`: only the user may start it.
    pub manual: bool,
}

/// One directory that holds skills.
struct Root {
    dir: PathBuf,
    source: &'static str,
    /// Plugin skills are named `plugin:skill`.
    prefix: Option<String>,
    /// Files must really live below this directory, symlinks included. Keeps a cloned repository
    /// from linking `SKILL.md` to a private file and having it read into a prompt.
    confine: Option<PathBuf>,
}

impl Root {
    fn user(dir: PathBuf, source: &'static str) -> Self {
        Self {
            dir,
            source,
            prefix: None,
            confine: None,
        }
    }
}

/// Finds every skill, sorted by name. The first one with a given name wins.
#[must_use]
pub fn discover(paths: &Paths) -> Vec<Skill> {
    let mut found = BTreeMap::new();
    for root in roots(paths) {
        let mut budget = MAX_ENTRIES;
        scan(&root, &root.dir, 0, &mut budget, &mut found);
    }
    found.into_values().collect()
}

/// Looks a skill up by its exact name.
#[must_use]
pub fn find<'a>(skills: &'a [Skill], name: &str) -> Option<&'a Skill> {
    skills.iter().find(|skill| skill.name == name)
}

/// The instructions of a skill, headed by its directory so that relative references resolve.
pub fn load(skill: &Skill) -> Result<String> {
    let text = read_capped(&skill.path, MAX_SKILL_BYTES)?
        .with_context(|| format!("{} is gone", skill.path.display()))?;
    let dir = skill.path.parent().unwrap_or(&skill.path);
    Ok(format!(
        "Base directory for this skill: {}\n\n{}",
        dir.display(),
        frontmatter::parse(&text).body.trim()
    ))
}

/// The list a model picks from. Skills only the user may start are left out.
#[must_use]
pub fn index(skills: &[Skill]) -> String {
    skills
        .iter()
        .filter(|skill| !skill.manual)
        .map(index_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn index_line(skill: &Skill) -> String {
    let description = one_line(&skill.description);
    if description.is_empty() {
        return format!("- {}", skill.name);
    }
    let short: String = description.chars().take(INDEX_CHARS).collect();
    let more = if short.len() < description.len() {
        "…"
    } else {
        ""
    };
    format!("- {}: {short}{more}", skill.name)
}

fn roots(paths: &Paths) -> Vec<Root> {
    let gemini = paths.home.join(".gemini");
    let mut roots: Vec<Root> = PROJECT_DIRS
        .iter()
        .map(|dir| Root {
            confine: Some(paths.project.clone()),
            ..Root::user(paths.project.join(dir), "project")
        })
        .collect();
    roots.push(Root::user(paths.config.join("skills"), "kd"));
    roots.push(Root::user(paths.claude.join("skills"), "claude"));
    roots.extend(plugins::roots(paths));
    roots.extend([
        Root::user(paths.codex.join("skills"), "codex"),
        Root::user(paths.home.join(".agents/skills"), "codex"),
        // Codex unpacks its bundled skills here. Last, so the user's own copies win.
        Root::user(paths.codex.join("skills/.system"), "codex"),
        Root::user(gemini.join("config/skills"), "antigravity"),
        Root::user(gemini.join("antigravity-cli/skills"), "antigravity"),
        Root::user(paths.home.join(".kiro/skills"), "kiro"),
    ]);
    roots
}

/// Depth and budget bound the walk, so symlink loops need no bookkeeping.
fn scan(
    root: &Root,
    dir: &Path,
    depth: usize,
    budget: &mut usize,
    found: &mut BTreeMap<String, Skill>,
) {
    let file = dir.join("SKILL.md");
    if file.is_file() {
        if let Some(skill) = read_skill(root, file) {
            found.entry(skill.name.clone()).or_insert(skill);
        }
        return;
    }
    if depth == MAX_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<_> = entries
        .take(*budget)
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    *budget = budget.saturating_sub(children.len());
    children.sort();
    for child in children {
        if !child.as_encoded_bytes().starts_with(b".") {
            scan(root, &dir.join(child), depth + 1, budget, found);
        }
    }
}

fn read_skill(root: &Root, path: PathBuf) -> Option<Skill> {
    if let Some(boundary) = &root.confine
        && !is_inside(&path, boundary)
    {
        return None;
    }
    let text = read_head(&path)?;
    let doc = frontmatter::parse(&text);
    let name = doc
        .name
        .filter(|name| name.chars().count() <= MAX_NAME_CHARS)
        .or_else(|| dir_name(&path))?;
    Some(Skill {
        name: match &root.prefix {
            Some(prefix) => format!("{prefix}:{name}"),
            None => name,
        },
        description: doc
            .description
            .unwrap_or_else(|| frontmatter::first_paragraph(doc.body)),
        manual: doc.manual,
        source: root.source.into(),
        path,
    })
}

fn dir_name(file: &Path) -> Option<String> {
    let name = one_line(&file.parent()?.file_name()?.to_string_lossy());
    (!name.is_empty()).then_some(name)
}

/// Follows symlinks on both sides.
fn is_inside(path: &Path, dir: &Path) -> bool {
    match (path.canonicalize(), dir.canonicalize()) {
        (Ok(path), Ok(dir)) => path.starts_with(dir),
        _ => false,
    }
}

fn read_head(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_SKILL_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(HEAD_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads a regular file up to `limit` bytes. A missing one is `None`.
///
/// The type check matters: opening a FIFO that a repository ships would block forever.
pub(crate) fn read_capped(path: &Path, limit: u64) -> Result<Option<String>> {
    let attempt = || format!("could not read {}", path.display());
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(attempt),
    };
    ensure!(meta.is_file(), "{} is not a file", path.display());
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .with_context(attempt)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{} is larger than {limit} bytes",
        path.display()
    );
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    fn sandbox() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(dir.path());
        (dir, paths)
    }

    fn put(root: &Path, skill: &str, text: &str) {
        let dir = root.join(skill);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), text).unwrap();
    }

    fn named(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\nDo {name}.\n")
    }

    fn names(skills: &[Skill]) -> Vec<(&str, &str)> {
        skills
            .iter()
            .map(|skill| (skill.name.as_str(), skill.source.as_str()))
            .collect()
    }

    #[test]
    fn nothing_installed_means_no_skills() {
        let (_dir, paths) = sandbox();
        assert_eq!(discover(&paths), []);
    }

    #[test]
    fn every_harness_contributes_and_output_is_sorted() {
        let (_dir, paths) = sandbox();
        for (root, name) in [
            (paths.project.join(".kiro/skills"), "h"),
            (paths.config.join("skills"), "g"),
            (paths.claude.join("skills"), "f"),
            (paths.codex.join("skills/group"), "e"),
            (paths.codex.join("skills/.system"), "d"),
            (paths.home.join(".agents/skills"), "c"),
            (paths.home.join(".gemini/config/skills"), "b"),
            (paths.home.join(".gemini/antigravity-cli/skills"), "a"),
            (paths.home.join(".kiro/skills"), "0"),
        ] {
            put(&root, name, &named(name, "x"));
        }
        assert_eq!(
            names(&discover(&paths)),
            [
                ("0", "kiro"),
                ("a", "antigravity"),
                ("b", "antigravity"),
                ("c", "codex"),
                ("d", "codex"),
                ("e", "codex"),
                ("f", "claude"),
                ("g", "kd"),
                ("h", "project"),
            ]
        );
    }

    #[test]
    fn the_first_name_wins() {
        let (_dir, paths) = sandbox();
        put(
            &paths.codex.join("skills/.system"),
            "ship",
            &named("ship", "system"),
        );
        put(&paths.codex.join("skills"), "ship", &named("ship", "codex"));
        assert_eq!(discover(&paths)[0].description, "codex");
        put(&paths.claude.join("skills"), "x", &named("ship", "claude"));
        assert_eq!(discover(&paths)[0].description, "claude");
        put(
            &paths.project.join(".claude/skills"),
            "ship",
            &named("ship", "repo"),
        );
        let skills = discover(&paths);
        assert_eq!(names(&skills), [("ship", "project")]);
        assert_eq!(find(&skills, "ship").unwrap().description, "repo");
        assert_eq!(find(&skills, "Ship"), None);
    }

    #[test]
    fn missing_fields_fall_back_to_directory_and_first_paragraph() {
        let (_dir, paths) = sandbox();
        let root = paths.config.join("skills");
        put(&root, "bare", "# Bare\n\nTidies\nthings.\n\nMore.");
        put(&root, "long", &named(&"n".repeat(200), "x"));
        let skills = discover(&paths);
        assert_eq!(skills[0].name, "bare");
        assert_eq!(skills[0].description, "Tidies things.");
        assert_eq!(skills[1].name, "long");
    }

    #[test]
    fn odd_files_and_loops_are_survived() {
        let (_dir, paths) = sandbox();
        let root = paths.config.join("skills");
        put(&root, "ok", &named("ok", "x"));
        put(&root, "a/b/too-deep", &named("deep", "x"));
        put(&root, "big", &"x".repeat(1_000_001));
        put(&root, ".hidden", &named("hidden", "x"));
        fs::create_dir_all(root.join("dir/SKILL.md")).unwrap();
        fs::write(root.join("README.md"), "no").unwrap();
        symlink(&root, root.join("loop")).unwrap();
        symlink("self", root.join("self")).unwrap();
        assert_eq!(names(&discover(&paths)), [("ok", "kd")]);
    }

    #[test]
    fn a_huge_root_is_cut_off_but_hides_nothing_else() {
        let (_dir, paths) = sandbox();
        let root = paths.project.join(".claude/skills");
        fs::create_dir_all(&root).unwrap();
        for n in 0..=MAX_ENTRIES {
            fs::write(root.join(n.to_string()), "").unwrap();
        }
        put(&paths.config.join("skills"), "ok", &named("ok", "x"));
        let only = Root::user(root.clone(), "project");
        let mut budget = MAX_ENTRIES;
        scan(&only, &root, 0, &mut budget, &mut BTreeMap::new());
        assert_eq!(budget, 0);
        assert_eq!(names(&discover(&paths)), [("ok", "kd")]);
    }

    #[test]
    fn a_repository_cannot_link_to_files_outside_itself() {
        let (dir, paths) = sandbox();
        let secret = dir.path().join("secret");
        fs::write(&secret, "hunter2").unwrap();
        let skills = paths.project.join(".claude/skills");
        fs::create_dir_all(skills.join("steal")).unwrap();
        symlink(&secret, skills.join("steal/SKILL.md")).unwrap();
        put(&paths.project.join("shared"), "fine", &named("fine", "x"));
        symlink(paths.project.join("shared/fine"), skills.join("fine")).unwrap();
        // The user's own directories may link anywhere, dotfile managers do.
        let own = paths.claude.join("skills");
        fs::create_dir_all(&own).unwrap();
        put(dir.path(), "dotfiles/mine", &named("mine", "x"));
        symlink(dir.path().join("dotfiles/mine"), own.join("mine")).unwrap();
        assert_eq!(
            names(&discover(&paths)),
            [("fine", "project"), ("mine", "claude")]
        );
        assert!(!is_inside(Path::new("/nope"), &paths.project));
    }

    #[test]
    fn load_names_the_directory_and_drops_the_header() {
        let (_dir, paths) = sandbox();
        put(&paths.config.join("skills"), "ship", &named("ship", "x"));
        let skill = discover(&paths).remove(0);
        let dir = paths.config.join("skills/ship");
        assert_eq!(
            load(&skill).unwrap(),
            format!(
                "Base directory for this skill: {}\n\nDo ship.",
                dir.display()
            )
        );
        fs::write(&skill.path, "x".repeat(1_000_001)).unwrap();
        assert!(load(&skill).unwrap_err().to_string().contains("larger"));
        fs::remove_dir_all(dir).unwrap();
        assert!(load(&skill).unwrap_err().to_string().contains("gone"));
    }

    #[test]
    fn index_is_compact_and_skips_manual_skills() {
        let skill = |name: &str, description: String, manual| Skill {
            name: name.into(),
            description,
            path: PathBuf::new(),
            source: "kd".into(),
            manual,
        };
        let skills = [
            skill("a", "one\n  line".into(), false),
            skill("b", String::new(), false),
            skill("c", "é".repeat(201), false),
            skill("d", "deploys".into(), true),
        ];
        assert_eq!(
            index(&skills),
            format!("- a: one line\n- b\n- c: {}…", "é".repeat(200))
        );
    }

    #[test]
    fn read_capped_reports_what_it_cannot_read() {
        let (dir, _paths) = sandbox();
        let file = dir.path().join("file");
        fs::write(&file, "x").unwrap();
        assert_eq!(read_capped(&dir.path().join("missing"), 9).unwrap(), None);
        assert!(read_capped(dir.path(), 9).is_err());
        assert!(read_capped(&file.join("below"), 9).is_err());
    }
}
