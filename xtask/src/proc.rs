//! Running programs from the workspace root: commands echoed as they run,
//! cargo with the job limit, pinned tools, and named steps that report how
//! long they took.

use std::fmt::{self, Write as _};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::{on_ci, root};

/// Run `program` in the workspace root, with `envs` added to its
/// environment, and fail if it fails. Arguments listed in `secrets` show
/// as `***` in the echoed command and in errors.
pub fn run_masked(
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    secrets: &[&str],
) -> Result<()> {
    let mut shown = String::new();
    for (k, v) in envs {
        write!(shown, "{k}='{v}' ")?;
    }
    let shown_args: Vec<&str> = args
        .iter()
        .map(|a| if secrets.contains(a) { "***" } else { a })
        .collect();
    let shown_args = shown_args.join(" ");
    eprintln!("$ {shown}{program} {shown_args}");
    let status = Command::new(program)
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(root())
        .status()
        .with_context(|| format!("could not run {program}"))?;
    if !status.success() {
        bail!("{program} {shown_args} failed ({status})");
    }
    Ok(())
}

/// Run `program` in the workspace root with `envs` added to its
/// environment, and fail if it fails.
pub fn run_with(program: &str, args: &[&str], envs: &[(&str, &str)]) -> Result<()> {
    run_masked(program, args, envs, &[])
}

/// Run `program` in the workspace root, and fail if it fails.
pub fn run(program: &str, args: &[&str]) -> Result<()> {
    run_with(program, args, &[])
}

/// Run `program` in the workspace root and return its standard output,
/// trimmed; fail with its standard error if it fails.
pub fn output(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(root())
        .output()
        .with_context(|| format!("could not run {program}"))?;
    if !out.status.success() {
        bail!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Cargo parallelism: `CAMCTL_JOBS`, else unlimited on CI, else 3 (a shared
/// developer machine).
fn jobs() -> Option<String> {
    match std::env::var("CAMCTL_JOBS") {
        Ok(j) => Some(j),
        Err(_) if on_ci() => None,
        Err(_) => Some("3".to_owned()),
    }
}

/// `args` with the job limit inserted after the subcommand:
/// `cargo clippy -j 3 ...`.
fn with_jobs(args: &[&str]) -> Vec<String> {
    let mut all: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
    if let Some(j) = jobs() {
        all.splice(1..1, ["-j".to_owned(), j]);
    }
    all
}

/// Run cargo with `args`, the job limit and `envs` added to its
/// environment, and fail if it fails.
pub fn cargo_with(args: &[&str], envs: &[(&str, &str)]) -> Result<()> {
    let all = with_jobs(args);
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    run_with("cargo", &all, envs)
}

/// Run cargo with `args` and the job limit, and fail if it fails.
pub fn cargo(args: &[&str]) -> Result<()> {
    cargo_with(args, &[])
}

/// Run `cargo build` with `args` and return the executable it built for
/// the binary `bin`, as cargo reports it. That way `CARGO_TARGET_DIR`,
/// `build.target-dir` and `--target` all lead to the right file.
pub fn cargo_build(args: &[&str], bin: &str) -> Result<PathBuf> {
    let mut build = vec!["build", "--message-format=json-render-diagnostics"];
    build.extend_from_slice(args);
    let all = with_jobs(&build);
    eprintln!("$ cargo {}", all.join(" "));
    let out = Command::new("cargo")
        .args(&all)
        .current_dir(root())
        .stderr(Stdio::inherit())
        .output()
        .context("could not run cargo")?;
    if !out.status.success() {
        bail!("cargo {} failed ({})", all.join(" "), out.status);
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == bin)
        .find_map(|m| m["executable"].as_str().map(PathBuf::from))
        .with_context(|| format!("cargo built no executable named {bin}"))
}

/// Run cargo with `args`, the job limit and `envs` added to its
/// environment, echoing its standard output as it arrives (libtest prints
/// a test's name before it runs) and returning it with the exit status,
/// success or not. Standard error goes straight to the terminal.
pub fn cargo_tee(args: &[&str], envs: &[(&str, &str)]) -> Result<(ExitStatus, String)> {
    let all = with_jobs(args);
    let mut shown = String::new();
    for (k, v) in envs {
        write!(shown, "{k}='{v}' ")?;
    }
    eprintln!("$ {shown}cargo {}", all.join(" "));
    let mut child = Command::new("cargo")
        .args(&all)
        .envs(envs.iter().copied())
        .current_dir(root())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("could not run cargo")?;
    let Some(mut stdout) = child.stdout.take() else {
        let status = finish(&mut child, Err(io::Error::other("it was not piped")))?;
        bail!("cargo's output was not piped ({status})");
    };
    let mut captured = Vec::new();
    let read = tee(&mut stdout, &mut io::stdout(), &mut captured);
    drop(stdout);
    let status = finish(&mut child, read)?;
    Ok((status, String::from_utf8_lossy(&captured).into_owned()))
}

/// Copy `from` to `echo` and `captured` until it ends. Echoing is for
/// the tester's benefit, so its errors are ignored; the capture is what
/// counts.
fn tee(from: &mut dyn Read, echo: &mut dyn Write, captured: &mut Vec<u8>) -> io::Result<()> {
    let mut chunk = [0_u8; 4096];
    loop {
        let n = match from.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        captured.extend_from_slice(&chunk[..n]);
        let _ = echo.write_all(&chunk[..n]);
        let _ = echo.flush();
    }
}

/// Wait for `child` once its output has been `read`. When reading failed,
/// kill it first, so it never runs on unwatched or stays unreaped.
fn finish(child: &mut Child, read: io::Result<()>) -> Result<ExitStatus> {
    if let Err(e) = read {
        // Killing fails only when it has already exited; the wait reaps
        // it either way, and the read error is the one worth reporting.
        let _ = child.kill();
        let _ = child.wait();
        return Err(e).context("could not read cargo's output");
    }
    child.wait().context("could not wait for cargo")
}

/// Set by [`on_interrupt`] while [`Interrupts`] is held.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// The SIGINT handler: it only stores to a lock-free atomic, which is
/// async-signal-safe.
extern "C" fn on_interrupt(_signal: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// SIGINT (Ctrl-C) caught instead of fatal while this is held, so xtask
/// outlives a run it started and can clean up after it. Children started
/// meanwhile still get SIGINT at its default, because `exec` resets a
/// caught signal, so Ctrl-C stops them as before. Dropping it puts the
/// previous disposition back.
pub struct Interrupts {
    previous: libc::sigaction,
}

impl fmt::Debug for Interrupts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interrupts").finish_non_exhaustive()
    }
}

impl Interrupts {
    /// Catch SIGINT until dropped.
    pub fn catch() -> Result<Self> {
        INTERRUPTED.store(false, Ordering::SeqCst);
        // SAFETY: `sigaction` is a plain C struct, for which all zeroes
        // (no handler, an empty mask, no flags) is a valid value.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // Reads and waits carry on after the handler rather than failing.
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: as above.
        let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers are to live, initialised `sigaction`
        // values, and the handler is async-signal-safe.
        if unsafe { libc::sigaction(libc::SIGINT, &raw const action, &raw mut previous) } != 0 {
            return Err(io::Error::last_os_error()).context("could not catch SIGINT");
        }
        Ok(Self { previous })
    }

    /// Whether SIGINT came since [`Interrupts::catch`].
    #[must_use]
    #[expect(
        clippy::unused_self,
        reason = "asking the guard ties the answer to the time it is held"
    )]
    pub fn seen(&self) -> bool {
        INTERRUPTED.load(Ordering::SeqCst)
    }
}

impl Drop for Interrupts {
    fn drop(&mut self) {
        // SAFETY: `previous` is the disposition `sigaction` filled in when
        // this was made; a null pointer asks for no copy of the current one.
        let restored = unsafe {
            libc::sigaction(libc::SIGINT, &raw const self.previous, std::ptr::null_mut())
        };
        if restored != 0 {
            eprintln!("could not restore SIGINT: {}", io::Error::last_os_error());
        }
    }
}

/// Cargo's target directory, as cargo itself resolves it.
pub fn target_dir() -> Result<PathBuf> {
    let metadata = output(
        "cargo",
        &["metadata", "--format-version", "1", "--no-deps", "--locked"],
    )?;
    let metadata: serde_json::Value =
        serde_json::from_str(&metadata).context("cargo metadata printed invalid JSON")?;
    metadata["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .context("cargo metadata has no target_directory")
}

/// The command for a pinned tool. When mise is installed, that is mise's
/// install of the version mise.toml pins, regardless of what else is on
/// PATH (cargo and rustup put `~/.cargo/bin` first). Otherwise it is the
/// tool on PATH.
pub fn tool(name: &str) -> String {
    Command::new("mise")
        .args(["which", name])
        .current_dir(root())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| name.to_owned())
}

/// A workflow command's message, escaped as GitHub Actions requires.
fn escape_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// A workflow command's property value, which also may not hold `:` or `,`.
fn escape_property(s: &str) -> String {
    escape_data(s).replace(':', "%3A").replace(',', "%2C")
}

/// Run one named step, as a collapsible group in GitHub Actions logs, and
/// report how long it took.
pub fn step(name: &str, f: impl FnOnce() -> Result<()>) -> Result<()> {
    let actions = std::env::var_os("GITHUB_ACTIONS").is_some();
    if actions {
        eprintln!("::group::{name}");
    } else {
        eprintln!("\n==> {name}");
    }
    let start = Instant::now();
    let result = f();
    let took = start.elapsed().as_secs_f64();
    if actions {
        eprintln!("::endgroup::");
    }
    match &result {
        Ok(()) => eprintln!("ok: {name} ({took:.1}s)"),
        Err(e) if actions => eprintln!(
            "::error title={}::{}",
            escape_property(&format!("{name} failed")),
            escape_data(&format!("{e:#}"))
        ),
        Err(_) => eprintln!("FAILED: {name} ({took:.1}s)"),
    }
    result.with_context(|| format!("{name} failed"))
}

/// Fail with every error in `results`, so independent steps all report.
pub fn all_passed(what: &str, results: impl IntoIterator<Item = Result<()>>) -> Result<()> {
    let failed: Vec<String> = results
        .into_iter()
        .filter_map(Result::err)
        .map(|e| format!("{e:#}"))
        .collect();
    if failed.is_empty() {
        return Ok(());
    }
    bail!(
        "{} {what} step(s) failed:\n  - {}",
        failed.len(),
        failed.join("\n  - ")
    )
}

#[cfg(test)]
#[path = "proc_tests.rs"]
mod tests;
