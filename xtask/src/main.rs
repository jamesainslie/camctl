//! camctl's task runner: `cargo xtask <task>`.
//!
//! Local runs and CI run the same tasks, so a green `cargo xtask ci` here
//! means a green CI there.

mod changelog;
mod checks;
mod commit_msg;
mod dist;
mod hardware;
mod hardware_parse;
mod hardware_report;
mod hardware_steps;
mod homebrew;
mod manifest;
mod pre_push;
mod proc;
mod release;
mod tools;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use semver::Version;

use crate::changelog::workspace_version;

#[derive(Parser)]
#[command(
    name = "cargo xtask",
    about = "camctl's build, check and release tasks"
)]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Every check CI runs: `lint`, then `check`.
    Ci,
    /// The checks that need no build: formatting, the workspace rules, the
    /// workflows, the shell scripts and the dependency policy.
    Lint,
    /// The checks that build, on macOS: Clippy, rustdoc and the tests with
    /// warnings denied, then smoke tests of the CLI and the app bundle.
    Check,
    /// Use the repository's git hooks: a format check and a Conventional
    /// Commits subject for each commit, and `cargo xtask pre-push` before
    /// each push.
    InstallHooks,
    /// The fast checks the pushed commits need (the pre-push hook): the
    /// matching lint steps, and Clippy when Rust inputs changed. Reads the
    /// ref updates git passes the hook on standard input.
    PrePush {
        /// The remote being pushed to, as git passes it to the hook.
        remote: Option<String>,
        /// The remote's URL, as git passes it to the hook (unused).
        url: Option<String>,
    },
    /// Fail unless the commit message in FILE has a Conventional Commits
    /// subject (the commit-msg hook).
    CommitMsg {
        /// The message file git passes to the commit-msg hook.
        file: PathBuf,
    },
    /// Fail unless CHANGELOG.md changed relative to `--base` (for PRs).
    ChangelogCheck {
        #[arg(long, default_value = "origin/main")]
        base: String,
    },
    /// Print the release notes for a version (default: the current one).
    Notes { version: Option<String> },
    /// Prepare a release on the current branch: cut the changelog, set the
    /// workspace version, and commit. Opens no PR and pushes nothing.
    Release {
        /// Override the version derived from the changelog.
        #[arg(long)]
        version: Option<String>,
        /// Show what would happen without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Tag HEAD with the version in Cargo.toml, after the release PR has
    /// merged. HEAD must be a clean checkout of `origin/main`, fetched
    /// first. Pushes nothing unless asked.
    Tag {
        /// Push the tag to origin, which publishes the release.
        #[arg(long)]
        push: bool,
    },
    /// Check that a pushed tag matches Cargo.toml and the changelog.
    VerifyTag { tag: String },
    /// Build and sign camctl.app with scripts/bundle.sh (a debug build by
    /// default), a debug build signed ad hoc when there is no signing
    /// certificate.
    App {
        /// Open the app once it is built.
        #[arg(long)]
        run: bool,
        /// Build with the release profile.
        #[arg(long)]
        release: bool,
    },
    /// Build the release artifacts into dist/.
    Dist,
    /// Write the Homebrew cask (the app) and formula (the CLI) for the
    /// current version into a clone of yaklabco/homebrew-tap.
    Homebrew {
        /// The tap clone to write into.
        #[arg(long)]
        tap: PathBuf,
        /// The release's checksums (default: dist/SHA256SUMS, as
        /// `cargo xtask dist` writes them).
        #[arg(long)]
        sums: Option<PathBuf>,
    },
    /// Check camctl on a real OBSBOT Tiny 2 Lite: the automated CLI
    /// suite (crates/cli/tests/hardware.rs), then the guided app checks,
    /// and write a Markdown report. Set `CAMCTL_HW_CAMERA` to a `-c`
    /// selector to check another camera.
    Hardware {
        /// Run one tier only.
        #[arg(long, value_enum)]
        only: Option<hardware::Tier>,
        /// Where to write the report (default: hardware-report.md in
        /// cargo's target directory).
        #[arg(long)]
        report: Option<PathBuf>,
    },
    /// Print the workspace version.
    Version,
}

/// The workspace root.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives inside the workspace")
        .to_path_buf()
}

/// `path` as UTF-8, or an error naming it.
fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("{} is not a UTF-8 path", path.display()))
}

/// A script in `scripts/`, by absolute path.
fn script(name: &str) -> Result<String> {
    Ok(utf8(&root().join("scripts").join(name))?.to_owned())
}

/// A workspace file, by path relative to the workspace root.
fn read(name: &str) -> Result<String> {
    std::fs::read_to_string(root().join(name)).with_context(|| format!("could not read {name}"))
}

/// Replace a workspace file, by path relative to the workspace root.
fn write(name: &str, text: &str) -> Result<()> {
    std::fs::write(root().join(name), text).with_context(|| format!("could not write {name}"))
}

/// The workspace version in Cargo.toml.
fn current_version() -> Result<Version> {
    workspace_version(&read("Cargo.toml")?)
}

/// The `[workspace.package] repository` URL, without a trailing slash.
fn repository() -> Result<String> {
    let manifest: toml::Table = read("Cargo.toml")?
        .parse()
        .context("could not parse Cargo.toml")?;
    manifest
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("repository"))
        .and_then(toml::Value::as_str)
        .map(|r| r.trim_end_matches('/').to_owned())
        .context("Cargo.toml has no [workspace.package] repository")
}

/// Whether this runs on CI.
fn on_ci() -> bool {
    std::env::var_os("CI").is_some()
}

fn main() -> Result<()> {
    match Cli::parse().task {
        Task::Ci => checks::ci(),
        Task::Lint => checks::lint(),
        Task::Check => checks::check(),
        Task::InstallHooks => checks::install_hooks(),
        Task::PrePush { remote, .. } => checks::pre_push(remote.as_deref()),
        Task::CommitMsg { file } => commit_msg::hook(&file),
        Task::ChangelogCheck { base } => release::changelog_check(&base),
        Task::Notes { version } => release::notes(version),
        Task::Release { version, dry_run } => release::release(version, dry_run),
        Task::Tag { push } => release::tag(push),
        Task::VerifyTag { tag } => release::verify_tag(&tag),
        Task::App { run, release } => dist::app(run, release),
        Task::Dist => dist::dist(),
        Task::Homebrew { tap, sums } => dist::homebrew_task(
            &tap,
            &sums.unwrap_or_else(|| root().join("dist").join("SHA256SUMS")),
        ),
        Task::Hardware { only, report } => hardware::run(only, report),
        Task::Version => {
            println!("{}", current_version()?);
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
