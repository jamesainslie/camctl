//! What the pre-push hook checks: only what the pushed commits could
//! break. `cargo xtask pre-push` reads the ref updates git passes the hook,
//! lists the paths the new commits touch, and runs the matching subset of
//! `cargo xtask lint` and Clippy. CI and `cargo xtask ci` still run
//! everything.

/// The checks a push needs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent check to run"
)]
pub struct Checks {
    /// rustfmt and Clippy, for Rust sources and anything that changes how
    /// they build.
    pub rust: bool,
    /// The workspace rules: manifests, toolchain pin and changelog.
    pub workspace: bool,
    /// cargo-deny, for a change to the dependencies or their policy.
    pub dependencies: bool,
    /// shellcheck on the scripts and git hooks.
    pub shell: bool,
    /// actionlint and zizmor on the workflows.
    pub workflows: bool,
    /// The pinned tool versions in mise.toml.
    pub tools: bool,
}

impl Checks {
    /// Every check: for a push whose changes are not known.
    #[must_use]
    pub fn all() -> Self {
        Self {
            rust: true,
            workspace: true,
            dependencies: true,
            shell: true,
            workflows: true,
            tools: true,
        }
    }

    /// Whether the push needs no checks at all.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }
}

/// The file name: the part of `path` after its last `/`.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether a change to `path` can change what rustfmt or Clippy report,
/// or how the workspace builds: Rust sources, Cargo manifests and lock
/// files, the toolchain, lint, format and dependency policies, cargo's
/// configuration, `scripts/`, which bundle the app, and anything else under
/// `crates/` or `xtask/` but documentation (`*.md`), since `include_bytes!`,
/// `include_str!` and build scripts can read any file there.
fn is_rust_input(path: &str) -> bool {
    let name = file_name(path);
    std::path::Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("rs"))
        || name.starts_with("Cargo.")
        || matches!(
            name,
            "rust-toolchain.toml"
                | "rust-toolchain"
                | "clippy.toml"
                | ".clippy.toml"
                | "deny.toml"
                | "rustfmt.toml"
                | ".rustfmt.toml"
        )
        || path.starts_with("scripts/")
        || path.starts_with(".cargo/")
        || ((path.starts_with("crates/") || path.starts_with("xtask/"))
            && !std::path::Path::new(path)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md")))
}

/// The checks that changes to `paths` (relative to the workspace root)
/// need.
pub fn classify<'a>(paths: impl IntoIterator<Item = &'a str>) -> Checks {
    let mut checks = Checks::default();
    for path in paths {
        let name = file_name(path);
        if is_rust_input(path) {
            checks.rust = true;
            checks.workspace = true;
        }
        if path == "CHANGELOG.md" {
            checks.workspace = true;
        }
        if name.starts_with("Cargo.") || name == "deny.toml" {
            checks.dependencies = true;
        }
        if path.starts_with("scripts/") || path.starts_with(".githooks/") {
            checks.shell = true;
        }
        if path.starts_with(".github/") {
            checks.workflows = true;
        }
        if path == "mise.toml" {
            checks.tools = true;
        }
    }
    checks
}

/// One ref git is about to push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    /// The commit (or tag object) being pushed.
    pub local: String,
    /// The commit the remote ref names now; `None` for a new ref.
    pub remote: Option<String>,
}

/// Whether `s` is a full SHA-1 or SHA-256 object name.
fn is_object_name(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The updates in the pre-push hook's standard input, one per line as
/// `<local ref> <local object> <remote ref> <remote object>`. Deletions
/// push no commits, so they are left out. `None` when any line is not in
/// that form, so the caller can fall back to every check.
pub fn parse_updates(stdin: &str) -> Option<Vec<Update>> {
    let mut updates = Vec::new();
    for line in stdin.lines().filter(|l| !l.trim().is_empty()) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_, local, _, remote] = fields[..] else {
            return None;
        };
        if !is_object_name(local) || !is_object_name(remote) {
            return None;
        }
        let zero = |s: &str| s.bytes().all(|b| b == b'0');
        if zero(local) {
            continue;
        }
        updates.push(Update {
            local: local.to_owned(),
            remote: (!zero(remote)).then(|| remote.to_owned()),
        });
    }
    Some(updates)
}

#[cfg(test)]
#[path = "pre_push_tests.rs"]
mod tests;
