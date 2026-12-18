//! Distribution: the release artifacts in `dist/` (`cargo xtask dist`),
//! signed and, given credentials, notarized, and the Homebrew cask and
//! formula that install them.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::proc::{cargo_build, output, run, run_masked, run_with};
use crate::{current_version, homebrew, root, script, utf8};

/// Run `step` up to `attempts` times, pausing between failures; the last
/// error if none succeeds.
fn retried<T>(
    attempts: u32,
    pause: std::time::Duration,
    mut step: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut tries = 1;
    loop {
        match step() {
            Ok(value) => return Ok(value),
            Err(e) if tries >= attempts => return Err(e),
            Err(e) => {
                eprintln!("{e:#}; trying again in {}s", pause.as_secs());
                std::thread::sleep(pause);
                tries += 1;
            }
        }
    }
}

/// How `notarytool` signs in to Apple's notary service.
#[derive(Debug, PartialEq, Eq)]
enum Notary {
    /// A keychain profile saved by `xcrun notarytool store-credentials`,
    /// named by `CAMCTL_NOTARY_PROFILE`: for releases built locally, with
    /// no password in the environment.
    Profile(String),
    /// `APPLE_ID`, `APPLE_TEAM_ID` and `APPLE_APP_PASSWORD`: for CI.
    AppleId {
        id: String,
        team: String,
        password: String,
    },
}

/// The notary credentials `var` provides, if complete. A profile wins;
/// an empty variable counts as unset.
fn notary(var: impl Fn(&str) -> Option<String>) -> Option<Notary> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    if let Some(profile) = set("CAMCTL_NOTARY_PROFILE") {
        return Some(Notary::Profile(profile));
    }
    Some(Notary::AppleId {
        id: set("APPLE_ID")?,
        team: set("APPLE_TEAM_ID")?,
        password: set("APPLE_APP_PASSWORD")?,
    })
}

/// The identity a release is signed with: `set` (`CAMCTL_SIGN_IDENTITY`)
/// when it names one, else the keychain's Apple Development certificate,
/// as `scripts/bundle.sh` picks, judged from `keychain`, the output of
/// `security find-identity -v -p codesigning`. A release is never signed
/// ad hoc: an error when `set` is `-`, or when it is unset or empty and the
/// keychain has no such certificate.
fn release_identity(set: Option<String>, keychain: &str) -> Result<String> {
    match set.filter(|id| !id.is_empty()) {
        Some(id) if id == "-" => anyhow::bail!(
            "a release must not be signed ad hoc; set CAMCTL_SIGN_IDENTITY to a signing identity, not -"
        ),
        Some(id) => Ok(id),
        None if keychain.contains("\"Apple Development") => Ok("Apple Development".to_owned()),
        None => anyhow::bail!(
            "no signing identity for a release: set CAMCTL_SIGN_IDENTITY, or add an Apple Development certificate to the keychain"
        ),
    }
}

/// Build the release artifacts into dist/: the app zip (notarized when
/// credentials are present), the CLI tarball and their checksums.
pub fn dist() -> Result<()> {
    // Before the long build: a release signed ad hoc would pass every step
    // up to notarization, or ship unnotarized without it.
    let keychain =
        output("security", &["find-identity", "-v", "-p", "codesigning"]).unwrap_or_default();
    let identity = release_identity(std::env::var("CAMCTL_SIGN_IDENTITY").ok(), &keychain)?;
    let version = current_version()?;
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    let dist = root().join("dist");
    std::fs::create_dir_all(&dist)?;

    // Pinned to dist/, whatever CAMCTL_BUNDLE_DIR the caller has set, and
    // to the identity checked above.
    run_with(
        &script("bundle.sh")?,
        &["release"],
        &[
            ("CAMCTL_BUNDLE_DIR", "dist"),
            ("CAMCTL_SIGN_IDENTITY", &identity),
        ],
    )?;
    let cli = cargo_build(
        &["--release", "--locked", "--package", "camctl-cli"],
        "camctl",
    )?;
    let cli_dir = cli.parent().context("the CLI has no parent directory")?;

    let app_zip = format!("dist/camctl-{version}-macos-{arch}.zip");
    let zip_app = |to: &str| {
        run(
            "ditto",
            &["-c", "-k", "--keepParent", "dist/camctl.app", to],
        )
    };
    zip_app(&app_zip)?;

    // Notarize when credentials are present: a keychain profile locally,
    // the Apple ID secrets on CI.
    if let Some(credentials) = notary(|name| std::env::var(name).ok()) {
        match &credentials {
            Notary::Profile(profile) => run(
                "xcrun",
                &[
                    "notarytool",
                    "submit",
                    &app_zip,
                    "--keychain-profile",
                    profile,
                    "--wait",
                ],
            )?,
            Notary::AppleId { id, team, password } => run_masked(
                "xcrun",
                &[
                    "notarytool",
                    "submit",
                    &app_zip,
                    "--apple-id",
                    id,
                    "--team-id",
                    team,
                    "--password",
                    password,
                    "--wait",
                ],
                &[],
                &[password],
            )?,
        }
        // Apple's ticket service lags the notary's "Accepted" by a few
        // seconds to a minute; stapling before then fails (Error 68).
        retried(6, std::time::Duration::from_secs(15), || {
            run("xcrun", &["stapler", "staple", "dist/camctl.app"])
        })?;
        std::fs::remove_file(root().join(&app_zip))?;
        zip_app(&app_zip)?;
    } else {
        eprintln!("no notarization credentials; the app is signed but not notarized");
    }

    let cli_tar = format!("dist/camctl-cli-{version}-macos-{arch}.tar.gz");
    run("tar", &["-czf", &cli_tar, "-C", utf8(cli_dir)?, "camctl"])?;

    let sums = output("shasum", &["-a", "256", &app_zip, &cli_tar])?;
    // Name the files without the dist/ prefix, as users will see them.
    let mut sums = sums.replace("dist/", "");
    sums.push('\n');
    std::fs::write(dist.join("SHA256SUMS"), sums)?;
    println!("{app_zip}\n{cli_tar}\ndist/SHA256SUMS");
    Ok(())
}

/// The cargo profile `cargo xtask app` builds: debug, for a quick
/// rebuild, unless `release` asks for an optimized one.
fn bundle_profile(release: bool) -> &'static str {
    if release { "release" } else { "debug" }
}

/// Where `scripts/bundle.sh` puts camctl.app, relative to the workspace
/// root unless absolute: in `dir` (`CAMCTL_BUNDLE_DIR`), or in dist/ when
/// that is unset or empty, as the script does.
fn bundled_app(dir: Option<String>) -> PathBuf {
    let dir = dir
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "dist".to_owned());
    Path::new(&dir).join("camctl.app")
}

/// Where `cargo xtask app` puts camctl.app, as [`bundled_app`] finds it
/// from `CAMCTL_BUNDLE_DIR`.
pub fn bundle() -> PathBuf {
    bundled_app(std::env::var("CAMCTL_BUNDLE_DIR").ok())
}

/// Build and sign camctl.app with `scripts/bundle.sh`, as a debug build
/// unless `release`, and with `open`, launch it. Without a signing
/// certificate the script signs a debug build ad hoc and says so, and a
/// release build fails.
pub fn app(open: bool, release: bool) -> Result<()> {
    run(&script("bundle.sh")?, &[bundle_profile(release)])?;
    if open {
        let app = bundle();
        run("open", &[utf8(&app)?])?;
    }
    Ok(())
}

/// Write the Homebrew cask and formula for the current version into the
/// tap clone `tap`, from the checksums in `sums`.
pub fn homebrew_task(tap: &Path, sums: &Path) -> Result<()> {
    let version = current_version()?;
    let sums =
        std::fs::read_to_string(sums).with_context(|| format!("reading {}", sums.display()))?;
    for path in homebrew::write(tap, &version, &sums)? {
        println!("{}", path.display());
    }
    Ok(())
}

#[cfg(test)]
#[path = "dist_tests.rs"]
mod tests;
