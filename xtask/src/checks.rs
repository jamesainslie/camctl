//! The checks: `cargo xtask lint` (no build), `cargo xtask check` (builds,
//! macOS only), both as `cargo xtask ci`, and the git hooks that run them.

use std::collections::BTreeSet;
use std::io::{IsTerminal as _, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::changelog::{Changelog, workspace_version};
use crate::pre_push::{self, Checks};
use crate::proc::{
    all_passed, cargo, cargo_build, cargo_with, output, run, run_with, step, target_dir, tool,
};
use crate::{current_version, manifest, on_ci, read, repository, root, script, tools, utf8};

/// Every check CI runs: `lint`, then `check`.
pub fn ci() -> Result<()> {
    lint()?;
    check()
}

/// The lint steps are independent and quick, so all of them run and every
/// failure is reported at the end.
pub fn lint() -> Result<()> {
    lint_only(Checks::all())
}

/// The lint steps that `checks` asks for, in `lint`'s order. All of them
/// run, and every failure is reported at the end.
fn lint_only(checks: Checks) -> Result<()> {
    let shellcheck = tool("shellcheck");
    let mut results = Vec::new();
    if checks.rust {
        results.push(step("rustfmt", || {
            run("cargo", &["fmt", "--all", "--check"])
        }));
    }
    if checks.workspace {
        results.push(step("workspace rules", workspace_rules));
    }
    if checks.tools {
        results.push(step("pinned tools", require_tools));
    }
    if checks.workflows {
        results.push(step("workflows: actionlint and shellcheck", || {
            run(&tool("actionlint"), &[&format!("-shellcheck={shellcheck}")])
        }));
        results.push(step("workflows: zizmor", || {
            run(
                &tool("zizmor"),
                &[
                    "--offline",
                    "--no-progress",
                    "--persona",
                    "pedantic",
                    ".github",
                ],
            )
        }));
    }
    if checks.shell {
        results.push(step("shell scripts: shellcheck", || {
            let scripts = shell_scripts()?;
            let scripts: Vec<&str> = scripts.iter().map(String::as_str).collect();
            run(&shellcheck, &scripts)
        }));
    }
    if checks.dependencies {
        results.push(step("dependencies: cargo-deny", || {
            run(
                &tool("cargo-deny"),
                &["--locked", "check", "--deny", "warnings"],
            )
        }));
    }
    all_passed("lint", results)
}

/// Clippy on every target and feature, with warnings denied.
fn clippy() -> Result<()> {
    cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--all-features",
        "--locked",
        "--",
        "-D",
        "warnings",
    ])
}

/// The fast checks before a push (the pre-push hook): the lint steps and
/// Clippy that the pushed commits need, judged from the ref updates git
/// passes the hook on standard input. A push of documentation alone runs
/// none of them; a push whose changes cannot be listed runs them all.
/// `remote` is the remote git pushes to, the hook's first argument.
pub fn pre_push(remote: Option<&str>) -> Result<()> {
    let checks = if let Some(paths) = pushed_paths(remote) {
        pre_push::classify(paths.iter().map(String::as_str))
    } else {
        eprintln!("pre-push: could not list what the push changes; running every fast check");
        Checks::all()
    };
    if checks.is_empty() {
        eprintln!("pre-push: the push changes nothing the checks cover; skipping them");
        return Ok(());
    }
    if !checks.rust {
        eprintln!("pre-push: the push changes no Rust inputs; skipping rustfmt and Clippy");
    }
    lint_only(checks)?;
    if checks.rust {
        if cfg!(target_os = "macos") {
            step("clippy", clippy)?;
        } else {
            eprintln!("pre-push: Clippy builds the macOS-only crates, so it runs on macOS only");
        }
    }
    Ok(())
}

/// The paths the commits being pushed touch, from the pre-push hook's
/// standard input: for each ref, the commits not yet on the remote. `None`
/// when that cannot be worked out.
fn pushed_paths(remote: Option<&str>) -> Option<Vec<String>> {
    let mut stdin = std::io::stdin();
    if stdin.is_terminal() {
        return None;
    }
    let mut updates = String::new();
    stdin.read_to_string(&mut updates).ok()?;
    let mut paths = BTreeSet::new();
    for update in pre_push::parse_updates(&updates)? {
        // A new ref has no remote commit: compare with everything the
        // remote's branches already hold.
        let not = match &update.remote {
            Some(commit) => commit.clone(),
            None => format!("--remotes={}", remote?),
        };
        let changed = output(
            "git",
            &[
                "log",
                "--format=",
                "--name-only",
                "--no-renames",
                "-m",
                &update.local,
                "--not",
                &not,
            ],
        )
        .ok()?;
        paths.extend(changed.lines().filter(|l| !l.is_empty()).map(str::to_owned));
    }
    Some(paths.into_iter().collect())
}

/// The checks that build: Clippy, rustdoc and the tests with warnings
/// denied, then smoke tests of the CLI and the app bundle. macOS only.
pub fn check() -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("cargo xtask check builds the macOS-only crates; run it on macOS");
    }
    step("clippy", clippy)?;
    step("rustdoc", || {
        cargo_with(
            &[
                "doc",
                "--workspace",
                "--no-deps",
                "--document-private-items",
                "--locked",
            ],
            &[("RUSTDOCFLAGS", "-D warnings")],
        )
    })?;
    step("tests", || {
        cargo(&[
            "test",
            "--workspace",
            "--all-features",
            "--locked",
            "--no-fail-fast",
        ])
    })?;
    step("smoke test: CLI", smoke_cli)?;
    step("smoke test: app bundle", smoke_bundle)
}

/// The workspace manifests, the toolchain pin and the changelog agree with
/// each other and with the project's rules.
fn workspace_rules() -> Result<()> {
    let manifest = read("Cargo.toml")?;
    let members = manifest::members(&manifest)?;
    let mut problems = manifest::unlisted(&members, &crate_dirs()?);
    problems.extend(manifest::toolchain_problems(
        &manifest,
        &read("rust-toolchain.toml")?,
    )?);
    for member in &members {
        problems.extend(manifest::member_problems(
            member,
            &read(&format!("{member}/Cargo.toml"))?,
        )?);
    }
    let log = Changelog::parse(&read("CHANGELOG.md")?)?;
    problems.extend(log.problems(&workspace_version(&manifest)?, &repository()?));
    if !problems.is_empty() {
        bail!(
            "{} workspace rule(s) broken:\n  - {}",
            problems.len(),
            problems.join("\n  - ")
        );
    }
    eprintln!(
        "{} members, rust-toolchain.toml and CHANGELOG.md agree",
        members.len()
    );
    Ok(())
}

/// Every directory under `crates/` with a manifest, as `crates/<name>`.
fn crate_dirs() -> Result<Vec<String>> {
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(root().join("crates")).context("could not list crates/")? {
        let entry = entry?;
        if entry.path().join("Cargo.toml").is_file() {
            dirs.push(format!("crates/{}", entry.file_name().to_string_lossy()));
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// The tools pinned in mise.toml are installed, at exactly those versions
/// on CI. Every problem is reported, not just the first.
fn require_tools() -> Result<()> {
    let pins = tools::pins(&read("mise.toml")?)?;
    let mut problems = Vec::new();
    for pin in &pins {
        let out = Command::new(tool(&pin.name))
            .arg("--version")
            .current_dir(root())
            .output();
        let found = match out {
            Ok(out) if out.status.success() => {
                tools::reported_version(&String::from_utf8_lossy(&out.stdout))
            }
            _ => {
                problems.push(format!(
                    "{} is not installed (mise.toml pins {})",
                    pin.name, pin.version
                ));
                continue;
            }
        };
        if found.as_ref() == Some(&pin.version) {
            eprintln!("{} {}", pin.name, pin.version);
            continue;
        }
        let found = found.map_or_else(|| "an unknown version".to_owned(), |v| v.to_string());
        let mismatch = format!(
            "{} is {found}, but mise.toml pins {}",
            pin.name, pin.version
        );
        if on_ci() {
            problems.push(mismatch);
        } else {
            eprintln!("warning: {mismatch}; run `mise install` so local checks match CI");
        }
    }
    if !problems.is_empty() {
        bail!(
            "{}; install the pinned tools with `mise install`",
            problems.join("; ")
        );
    }
    Ok(())
}

/// The shell scripts to lint: `scripts/*.sh` and the git hooks.
fn shell_scripts() -> Result<Vec<String>> {
    let mut scripts = Vec::new();
    for (dir, only_sh) in [("scripts", true), (".githooks", false)] {
        for entry in
            std::fs::read_dir(root().join(dir)).with_context(|| format!("could not list {dir}/"))?
        {
            let path = entry?.path();
            if path.is_file() && (!only_sh || path.extension().is_some_and(|e| e == "sh")) {
                let name = path.file_name().context("a script has no name")?;
                scripts.push(format!("{dir}/{}", name.to_string_lossy()));
            }
        }
    }
    scripts.sort();
    Ok(scripts)
}

/// The CLI builds, reports the workspace version, and its argument
/// definitions hold up for every subcommand.
fn smoke_cli() -> Result<()> {
    let camctl = cargo_build(&["--locked", "--package", "camctl-cli"], "camctl")?;
    let camctl = utf8(&camctl)?;
    let want = format!("camctl {}", current_version()?);
    let got = output(camctl, &["--version"])?;
    if got != want {
        bail!("camctl --version printed {got:?}, expected {want:?}");
    }
    for command in [
        "list", "controls", "formats", "get", "set", "point", "home", "sleep", "wake",
    ] {
        output(camctl, &[command, "--help"])?;
    }
    eprintln!("{got}; every subcommand's --help works");
    Ok(())
}

/// The app bundles and signs (ad hoc, under the target directory, never
/// touching dist/), and its Info.plist has what macOS needs to run it.
fn smoke_bundle() -> Result<()> {
    let dir = target_dir()?.join("smoke");
    run_with(
        &script("bundle.sh")?,
        &["debug"],
        &[
            ("CAMCTL_SIGN_IDENTITY", "-"),
            ("CAMCTL_BUNDLE_DIR", utf8(&dir)?),
        ],
    )?;
    let app = dir.join("camctl.app");
    run(
        "codesign",
        &["--verify", "--strict", "--verbose=2", utf8(&app)?],
    )?;
    let plist = app.join("Contents/Info.plist");
    let plist = utf8(&plist)?;
    run("plutil", &["-lint", plist])?;
    let extract = |key: &str| {
        output("plutil", &["-extract", key, "raw", "-o", "-", plist])
            .with_context(|| format!("Info.plist has no {key}"))
    };
    let version = current_version()?.to_string();
    for (key, want) in [
        ("CFBundleIdentifier", "us.ainslies.camctl"),
        ("CFBundleExecutable", "camctl"),
        ("CFBundlePackageType", "APPL"),
        ("CFBundleShortVersionString", version.as_str()),
        ("CFBundleVersion", version.as_str()),
        ("LSUIElement", "true"),
    ] {
        let got = extract(key)?;
        if got != want {
            bail!("Info.plist {key} is {got:?}, expected {want:?}");
        }
    }
    if extract("NSCameraUsageDescription")?.is_empty() {
        bail!(
            "Info.plist needs an NSCameraUsageDescription, or macOS kills the app when it opens the camera"
        );
    }
    let exe = app.join("Contents/MacOS/camctl");
    let mode = std::fs::metadata(&exe)
        .with_context(|| format!("{} is missing", exe.display()))?
        .permissions()
        .mode();
    if mode & 0o111 == 0 {
        bail!("{} is not executable", exe.display());
    }
    eprintln!("{} is signed and its Info.plist is complete", app.display());
    Ok(())
}

/// Point this clone's `core.hooksPath` at `.githooks`. Each hook there ends
/// by running the global hook of the same name, so global hooks keep
/// working.
pub fn install_hooks() -> Result<()> {
    for hook in ["pre-commit", "pre-push", "commit-msg", "run-global"] {
        let path = root().join(".githooks").join(hook);
        let mode = std::fs::metadata(&path)
            .with_context(|| format!("{} is missing", path.display()))?
            .permissions()
            .mode();
        if mode & 0o111 == 0 {
            bail!("{} is not executable", path.display());
        }
    }
    let local = Command::new("git")
        .args(["config", "--local", "--get", "core.hooksPath"])
        .current_dir(root())
        .output()
        .context("could not run git")?;
    let local = String::from_utf8_lossy(&local.stdout).trim().to_owned();
    if !local.is_empty() && local != ".githooks" {
        bail!(
            "this clone already sets core.hooksPath to {local}; unset it first \
             (git config --local --unset core.hooksPath) if .githooks should replace it"
        );
    }
    run("git", &["config", "--local", "core.hooksPath", ".githooks"])?;
    println!(
        "git now runs .githooks/pre-commit (a format check) and .githooks/commit-msg \
         (a Conventional Commits subject) for each commit, and \
         .githooks/pre-push (cargo xtask pre-push) before each push. Each then \
         runs the global hook of the same name, if there is one. Undo with \
         `git config --local --unset core.hooksPath`."
    );
    Ok(())
}
