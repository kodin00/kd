//! The supply chain rules, as tests. Every version is exact, every action is a commit, and
//! nothing floats. When one of these fails, pin the version. Do not change the rule.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "helpers outside #[test] functions may panic too"
)]

use std::{
    fs,
    path::{Path, PathBuf},
};

use toml::{Table, Value};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read(name: impl AsRef<Path>) -> String {
    let path = root().join(name);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn read_toml(name: impl AsRef<Path>) -> Table {
    read(name).parse().unwrap()
}

/// Every file below `dir`, without build output, git's own files and kd's worktrees.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if path.is_dir() {
            if !matches!(name, "target" | ".git" | ".kd" | "dist") {
                found.extend(files(&path));
            }
        } else {
            found.push(path);
        }
    }
    found
}

/// The workflows and composite actions.
fn workflows() -> Vec<PathBuf> {
    files(&root().join(".github"))
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == "yml" || ext == "yaml")
        })
        .collect()
}

/// `1.2.3`, with an optional `-pre` or `+build`.
fn is_exact(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let numbers: Vec<_> = core.split('.').collect();
    numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
}

/// Dependencies in a manifest that are not pinned with `=x.y.z`.
fn loose_dependencies(manifest: &Table) -> Vec<String> {
    let mut loose = Vec::new();
    for (key, value) in manifest {
        let Value::Table(table) = value else { continue };
        if !key.ends_with("dependencies") {
            // `[target.'cfg(..)'.dependencies]` and `[workspace.dependencies]` sit deeper.
            loose.extend(loose_dependencies(table));
            continue;
        }
        for (name, spec) in table {
            let inherited = spec.get("workspace").and_then(Value::as_bool) == Some(true);
            let version = spec
                .as_str()
                .or_else(|| spec.get("version").and_then(Value::as_str));
            let exact = version
                .and_then(|v| v.strip_prefix('='))
                .is_some_and(is_exact);
            if !inherited && (!exact || spec.get("git").is_some()) {
                loose.push(format!("{name} = {spec}"));
            }
        }
    }
    loose
}

/// Tools in a mise config without an exact version, by name.
fn loose_tools(config: &Table) -> Vec<String> {
    let Some(tools) = config.get("tools").and_then(Value::as_table) else {
        return Vec::new();
    };
    tools
        .iter()
        .filter(|(_, spec)| {
            let version = spec
                .as_str()
                .or_else(|| spec.get("version").and_then(Value::as_str));
            !version.is_some_and(is_exact)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Why a `uses:` line is not a pin, if it is not one.
fn loose_action(line: &str) -> Option<&'static str> {
    let line = line.trim_start().trim_start_matches("- ").trim_start();
    let action = line.strip_prefix("uses:")?.trim();
    if action.starts_with("./") {
        return None;
    }
    let (action, comment) = action.split_once('#').unwrap_or((action, ""));
    let (_, revision) = action.trim().rsplit_once('@').unwrap_or_default();
    if revision.len() != 40
        || !revision
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Some("is not pinned to a full commit SHA");
    }
    if !comment.trim().strip_prefix('v').is_some_and(is_exact) {
        return Some("needs a comment with its exact version, like `# v1.2.3`");
    }
    None
}

/// Lines that name the floating version. `make_latest`, a release setting, is another word.
fn floating_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| {
            line.to_ascii_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word == "latest")
        })
        .collect()
}

#[test]
fn cargo_dependencies_are_exact() {
    let manifests: Vec<_> = files(root())
        .into_iter()
        .filter(|path| path.file_name().unwrap() == "Cargo.toml")
        .collect();
    assert!(!manifests.is_empty());
    for path in manifests {
        assert_eq!(
            loose_dependencies(&read_toml(&path)),
            Vec::<String>::new(),
            "pin these with `=x.y.z` in {}",
            path.display()
        );
    }
}

#[test]
fn loose_dependencies_are_found() {
    let manifest: Table = r#"
        [dependencies]
        exact = "=1.2.3"
        table = { version = "=1.2.3-rc.1+build.5" }
        inherited = { workspace = true }
        caret = "1.2.3"
        partial = "=1.2"
        any = "*"
        tilde = { version = "~1.2.3" }
        from-git = { git = "https://example.invalid", version = "=1.2.3" }
        by-path = { path = "../x" }
        two = "=1.2.3, <2"
        [dev-dependencies]
        dev = "1"
        [build-dependencies]
        build = ">=1.0.0"
        [target.'cfg(unix)'.dependencies]
        unix = "1"
        [workspace.dependencies]
        shared = "1"
    "#
    .parse()
    .unwrap();
    let mut names: Vec<_> = loose_dependencies(&manifest)
        .iter()
        .map(|line| line.split(' ').next().unwrap().to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "any", "build", "by-path", "caret", "dev", "from-git", "partial", "shared", "tilde",
            "two", "unix"
        ]
    );
}

#[test]
fn cargo_lock_pins_checksums() {
    let lock = read_toml("Cargo.lock");
    let packages = lock["package"].as_array().unwrap();
    assert!(packages.len() > 1);
    for package in packages {
        let Some(source) = package.get("source").and_then(Value::as_str) else {
            continue; // kd itself
        };
        assert_eq!(
            source, "registry+https://github.com/rust-lang/crates.io-index",
            "{package}"
        );
        assert!(package.get("checksum").is_some(), "{package}");
    }
}

#[test]
fn mise_tools_are_exact_and_locked() {
    let config = read_toml("mise.toml");
    assert_eq!(loose_tools(&config), Vec::<String>::new());
    assert!(is_exact(config["min_version"].as_str().unwrap()));

    let lock = read_toml("mise.lock");
    for (name, spec) in config["tools"].as_table().unwrap() {
        let locked = lock["tools"]
            .get(name)
            .and_then(|entries| entries.get(0))
            .unwrap_or_else(|| panic!("{name} is not in mise.lock, run `mise lock`"));
        assert_eq!(
            locked["version"], spec["version"],
            "{name}, run `mise lock`"
        );

        // Downloads carry a checksum for every platform they are configured for.
        let platforms = spec.get("platforms").and_then(Value::as_table);
        for platform in platforms.into_iter().flat_map(Table::keys) {
            let checksum = locked
                .get(format!("platforms.{platform}"))
                .and_then(|entry| entry.get("checksum"))
                .and_then(Value::as_str);
            assert!(
                checksum.is_some_and(|sum| sum.starts_with("sha256:")),
                "{name} has no checksum for {platform} in mise.lock"
            );
        }
    }
}

#[test]
fn loose_tools_are_found() {
    let config: Table = r#"
        [tools]
        exact = "1.2.3"
        table = { version = "1.2.3" }
        floating = "latest"
        major = "1"
        prefix = { version = "prefix:1.2" }
        several = ["1.2.3", "1.2.4"]
        missing = { os = ["linux"] }
    "#
    .parse()
    .unwrap();
    let mut names = loose_tools(&config);
    names.sort();
    assert_eq!(names, ["floating", "major", "missing", "prefix", "several"]);
}

#[test]
fn rust_is_the_same_everywhere() {
    let mise = read_toml("mise.toml");
    let version = mise["tools"]["rust"]["version"].clone();
    assert_eq!(
        read_toml("rust-toolchain.toml")["toolchain"]["channel"],
        version
    );
    assert_eq!(read_toml("Cargo.toml")["package"]["rust-version"], version);
}

#[test]
fn mise_is_the_same_everywhere() {
    let config = read_toml("mise.toml");
    let wanted = format!("version: {}", config["min_version"].as_str().unwrap());
    for path in workflows() {
        let text = read(&path);
        for step in text.split("uses: jdx/mise-action@").skip(1) {
            let version = step
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with("version:"));
            assert_eq!(version, Some(wanted.as_str()), "{}", path.display());
        }
    }
}

#[test]
fn actions_are_commits() {
    let mut pins = 0;
    for path in workflows() {
        for line in read(&path).lines() {
            pins += usize::from(line.contains("uses:"));
            if let Some(problem) = loose_action(line) {
                panic!("{}: `{}` {problem}", path.display(), line.trim());
            }
        }
    }
    assert!(pins > 0);
}

#[test]
fn loose_actions_are_found() {
    let sha = "3d3c42e5aac5ba805825da76410c181273ba90b1";
    for line in [
        "- uses: a/b@v1",
        "uses: a/b@v1.2.3 # v1.2.3",
        "uses: a/b@master",
        "uses: a/b",
        "uses: docker://alpine:3",
        "uses: a/b@3d3c42e # v1.2.3",
        &format!("uses: a/b@{sha}"),
        &format!("uses: a/b@{sha} # v1"),
        &format!("uses: a/b@{sha} # main"),
        &format!("uses: a/b@{} # v1.2.3", sha.to_uppercase()),
    ] {
        assert!(loose_action(line).is_some(), "{line}");
    }
    for line in [
        &format!("      - uses: a/b/c@{sha} # v1.2.3"),
        "uses: ./.github/actions/x",
        "run: echo uses",
    ] {
        assert_eq!(loose_action(line), None, "{line}");
    }
}

#[test]
fn workflows_start_with_no_rights() {
    for path in workflows() {
        let text = read(&path);
        if !text.contains("\njobs:") {
            continue; // dependabot.yml
        }
        let name = path.display();
        assert!(
            text.contains("\npermissions:\n  contents: read\n\n"),
            "{name}: start from `contents: read`, widen it per job"
        );
        assert_eq!(
            text.matches("uses: actions/checkout@").count(),
            text.matches("persist-credentials: false").count(),
            "{name}: a checkout must not leave its token behind"
        );
    }
}

#[test]
fn nothing_floats() {
    let mut paths = workflows();
    paths.extend(files(&root().join("scripts")));
    paths.extend(files(&root().join(".githooks")));
    paths.extend(["install.sh", "mise.toml", "rust-toolchain.toml"].map(|name| root().join(name)));
    for path in paths {
        assert_eq!(
            floating_lines(&read(&path)),
            Vec::<&str>::new(),
            "name the version in {}",
            path.display()
        );
    }
}

#[test]
fn floating_versions_are_found() {
    let text =
        "runs-on: ubuntu-latest\nurl/releases/latest/download\nV=Latest\nmake_latest: true\nlater";
    assert_eq!(
        floating_lines(text),
        [
            "runs-on: ubuntu-latest",
            "url/releases/latest/download",
            "V=Latest"
        ]
    );
}

#[test]
fn installer_asks_for_this_version() {
    let manifest = read_toml("Cargo.toml");
    let version = manifest["package"]["version"].as_str().unwrap();
    assert!(
        read("install.sh").contains(&format!("\nDEFAULT_VERSION=v{version}\n")),
        "DEFAULT_VERSION in install.sh is not v{version}"
    );
}

#[test]
fn the_coverage_bar_stays() {
    let config = read_toml("mise.toml");
    let command = config["tasks"]["coverage"]["run"].as_str().unwrap();
    assert!(command.contains("--fail-under-lines 90 "), "{command}");
    assert!(
        command.contains(r"'(^|/)(src/main\.rs|src/tui/terminal\.rs|examples/.*)$'"),
        "write tests instead of excluding files: {command}"
    );
}
