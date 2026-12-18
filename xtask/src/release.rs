//! Changelog-driven releases: `cargo xtask release` prepares one on a
//! branch, `cargo xtask tag` tags it once merged, and `cargo xtask
//! verify-tag` checks a pushed tag.

use std::process::Command;

use anyhow::{Context, Result, bail};
use semver::Version;

use crate::changelog::{self, Changelog, set_workspace_version, workspace_version};
use crate::proc::{output, run};
use crate::{current_version, read, repository, root, write};

fn require_clean_tree() -> Result<()> {
    let status = output("git", &["status", "--porcelain"])?;
    if !status.is_empty() {
        bail!("the working tree has uncommitted changes:\n{status}");
    }
    Ok(())
}

fn tag_exists(tag: &str) -> bool {
    Command::new("git")
        .args(["rev-parse", "-q", "--verify", &format!("refs/tags/{tag}")])
        .current_dir(root())
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Fail unless `CHANGELOG.md` changed between `base` and HEAD.
pub fn changelog_check(base: &str) -> Result<()> {
    let changed = output("git", &["diff", "--name-only", &format!("{base}...HEAD")])?;
    if !changed.lines().any(|f| f == "CHANGELOG.md") {
        bail!(
            "CHANGELOG.md was not updated. Add an entry under ## [Unreleased], \
             or label the PR skip-changelog if it changes nothing user-visible."
        );
    }
    let log = Changelog::parse(&read("CHANGELOG.md")?)?;
    eprintln!(
        "CHANGELOG.md updated; next release would be {}",
        log.next_version(&current_version()?)
            .map_or_else(|e| format!("(none: {e})"), |v| v.to_string())
    );
    Ok(())
}

/// Print the release notes for `version`, or for the current version.
pub fn notes(version: Option<String>) -> Result<()> {
    let version = match version {
        Some(v) => Version::parse(v.trim_start_matches('v'))?,
        None => current_version()?,
    };
    let log = Changelog::parse(&read("CHANGELOG.md")?)?;
    let notes = log
        .notes(&version)
        .with_context(|| format!("CHANGELOG.md has no ## [{version}] section"))?;
    print!("{notes}");
    Ok(())
}

/// Cut the changelog, set the workspace version and commit, on the
/// current branch. With `dry_run`, only show what would happen.
pub fn release(version: Option<String>, dry_run: bool) -> Result<()> {
    if !dry_run {
        require_clean_tree()?;
    }
    let manifest = read("Cargo.toml")?;
    let current = workspace_version(&manifest)?;
    let log = Changelog::parse(&read("CHANGELOG.md")?)?;
    let next = match version {
        Some(v) => Version::parse(v.trim_start_matches('v'))?,
        None => log.next_version(&current)?,
    };
    if !log
        .unreleased()
        .is_some_and(changelog::Section::has_entries)
    {
        bail!("nothing to release: ## [Unreleased] has no entries");
    }
    let tag = format!("v{next}");
    if tag_exists(&tag) {
        bail!("tag {tag} already exists");
    }
    let date = output("date", &["+%Y-%m-%d"])?;
    let repo = repository()?;
    let cut = log.cut(&next, &date, &repo)?;
    // Refuse a release whose changelog `cargo xtask lint` would reject.
    let problems = Changelog::parse(&cut)?.problems(&next, &repo);
    if !problems.is_empty() {
        bail!(
            "releasing {tag} would leave CHANGELOG.md inconsistent:\n  - {}",
            problems.join("\n  - ")
        );
    }
    if dry_run {
        println!("would release {current} -> {next} ({tag}) on {date}");
        print!(
            "{}",
            Changelog::parse(&cut)?.notes(&next).unwrap_or_default()
        );
        return Ok(());
    }
    write("CHANGELOG.md", &cut)?;
    write("Cargo.toml", &set_workspace_version(&manifest, &next)?)?;
    // Bring the workspace packages' versions in Cargo.lock up to date.
    run("cargo", &["update", "--workspace", "--offline"])?;
    run("git", &["add", "CHANGELOG.md", "Cargo.toml", "Cargo.lock"])?;
    run("git", &["commit", "-m", &format!("chore(release): {tag}")])?;
    println!(
        "Prepared {tag}. Next: push this branch, open a PR, merge it, then run \
         `cargo xtask tag` on main and push the tag."
    );
    Ok(())
}

/// Tag HEAD with the version in Cargo.toml. Pushes nothing.
pub fn tag() -> Result<()> {
    require_clean_tree()?;
    let version = current_version()?;
    let log = Changelog::parse(&read("CHANGELOG.md")?)?;
    if log.notes(&version).is_none() {
        bail!("CHANGELOG.md has no ## [{version}] section; run `cargo xtask release` first");
    }
    let tag = format!("v{version}");
    if tag_exists(&tag) {
        bail!("tag {tag} already exists");
    }
    run(
        "git",
        &["tag", "-a", &tag, "-m", &format!("camctl {version}")],
    )?;
    println!("Tagged {tag}. Push it to publish: git push origin {tag}");
    Ok(())
}

/// Fail unless `tag` matches Cargo.toml and has a changelog section.
pub fn verify_tag(tag: &str) -> Result<()> {
    let version = current_version()?;
    if tag != format!("v{version}") {
        bail!("tag {tag} does not match Cargo.toml version {version}");
    }
    let log = Changelog::parse(&read("CHANGELOG.md")?)?;
    if log.notes(&version).is_none() {
        bail!("CHANGELOG.md has no ## [{version}] section");
    }
    eprintln!("{tag} matches Cargo.toml and CHANGELOG.md");
    Ok(())
}
