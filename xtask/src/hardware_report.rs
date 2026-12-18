//! The Markdown report `cargo xtask hardware` writes: the environment,
//! then a row per check with its result and evidence, ready to paste into
//! a pull request.

use std::fmt::Write as _;

use crate::hardware::{By, Outcome, Verdict};
use crate::hardware_parse::{TestResult, TestRun};

/// Tier 1, as the report and the terminal show it. xtask adds its job
/// limit (`-j`) when it runs it.
pub const TIER1: &str =
    "cargo test -p camctl-cli --test hardware -- --ignored --test-threads=1 --show-output";

/// Where and on what the checks ran.
#[derive(Debug)]
pub struct Environment {
    /// When, in UTC and US Eastern.
    pub date: String,
    /// The macOS version and build.
    pub macos: String,
    /// `camctl --version`.
    pub camctl: String,
    /// The commit checked, short.
    pub commit: String,
    /// The camera's name, VID:PID and location.
    pub camera: String,
    /// The `-c` selector every camctl call used.
    pub selector: String,
}

/// How the CLI tier went.
#[derive(Debug)]
pub enum CliTier {
    /// It did not run, and why.
    NotRun(String),
    Ran {
        /// Whether `cargo test` succeeded.
        success: bool,
        /// Its exit status, as shown.
        status: String,
        tests: Vec<TestRun>,
        /// How the camera was put back, when the run stopped without
        /// doing so itself.
        recovery: Option<Recovery>,
    },
}

/// Putting the camera back from tier 1's snapshot after a run that left
/// it changed.
#[derive(Debug)]
pub struct Recovery {
    /// Whether it worked: the restore test passed and the snapshot is gone.
    pub restored: bool,
    /// What happened, and how to retry when it did not work.
    pub detail: String,
}

/// How the app tier went.
#[derive(Debug)]
pub enum AppTier<'a> {
    /// It did not run, and why.
    NotRun(String),
    Ran(Vec<Outcome<'a>>),
}

/// Checks by result.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

impl Tally {
    fn add(&mut self, verdict: Verdict) {
        match verdict {
            Verdict::Pass => self.passed += 1,
            Verdict::Fail => self.failed += 1,
            Verdict::Skipped => self.skipped += 1,
        }
    }
}

/// The CLI tier's rows: check, result, evidence. A `cargo test` that
/// failed with no failed test (it did not build, or the binary died)
/// gets a row of its own, and so does putting the camera back after it.
fn cli_rows(cli: &CliTier) -> Vec<(String, Verdict, String)> {
    let CliTier::Ran {
        success,
        status,
        tests,
        recovery,
    } = cli
    else {
        return Vec::new();
    };
    let mut rows: Vec<(String, Verdict, String)> = tests
        .iter()
        .map(|t| {
            let verdict = match t.result {
                TestResult::Passed => Verdict::Pass,
                TestResult::Failed => Verdict::Fail,
                TestResult::Ignored | TestResult::Skipped => Verdict::Skipped,
            };
            (t.name.clone(), verdict, t.detail.clone())
        })
        .collect();
    if !success && !rows.iter().any(|r| r.1 == Verdict::Fail) {
        rows.push((
            "cargo test".to_owned(),
            Verdict::Fail,
            format!("cargo test failed ({status}); its output above the report says why"),
        ));
    }
    if let Some(recovery) = recovery {
        rows.push((
            "restore_from_snapshot (recovery)".to_owned(),
            if recovery.restored {
                Verdict::Pass
            } else {
                Verdict::Fail
            },
            recovery.detail.clone(),
        ));
    }
    rows
}

/// Count every check in both tiers.
pub fn tally(cli: &CliTier, app: &AppTier<'_>) -> Tally {
    let mut tally = Tally::default();
    for (_, verdict, _) in cli_rows(cli) {
        tally.add(verdict);
    }
    if let AppTier::Ran(outcomes) = app {
        for outcome in outcomes {
            tally.add(outcome.verdict);
        }
    }
    tally
}

/// Text made safe for a Markdown table cell: pipes escaped, line breaks
/// as `<br>`.
fn cell(text: &str) -> String {
    text.trim()
        .replace('|', "\\|")
        .replace("\r\n", "\n")
        .replace('\n', "<br>")
}

/// The report.
pub fn markdown(env: &Environment, cli: &CliTier, app: &AppTier<'_>) -> String {
    let mut md = String::new();
    let t = tally(cli, app);
    // Writing to a String cannot fail.
    let _ = writeln!(md, "## Hardware checks\n");
    let _ = writeln!(md, "| | |\n|---|---|");
    let _ = writeln!(md, "| Date | {} |", cell(&env.date));
    let _ = writeln!(md, "| macOS | {} |", cell(&env.macos));
    let _ = writeln!(
        md,
        "| camctl | {} ({}) |",
        cell(&env.camctl),
        cell(&env.commit)
    );
    let _ = writeln!(md, "| Camera | {} |", cell(&env.camera));
    let _ = writeln!(md, "| Selector | `-c {}` |", cell(&env.selector));
    let _ = writeln!(
        md,
        "\n**{} passed, {} failed, {} skipped.**",
        t.passed, t.failed, t.skipped
    );

    let _ = writeln!(md, "\n### CLI checks (tier 1)\n\n`{TIER1}`\n");
    match cli {
        CliTier::NotRun(why) => {
            let _ = writeln!(md, "Not run: {}", cell(why));
        }
        CliTier::Ran { .. } => {
            let _ = writeln!(md, "| Check | Result | Evidence |\n|---|---|---|");
            for (name, verdict, detail) in cli_rows(cli) {
                let _ = writeln!(md, "| {} | {verdict} | {} |", cell(&name), cell(&detail));
            }
        }
    }

    let _ = writeln!(md, "\n### App checks (tier 2, guided)\n");
    match app {
        AppTier::NotRun(why) => {
            let _ = writeln!(md, "Not run: {}", cell(why));
        }
        AppTier::Ran(outcomes) => {
            let _ = writeln!(
                md,
                "| Step | Check | Covers | Result | Judged by | Evidence |\n|---|---|---|---|---|---|"
            );
            for o in outcomes {
                let mut evidence = o.evidence.join("\n");
                if !o.note.is_empty() {
                    if !evidence.is_empty() {
                        evidence.push('\n');
                    }
                    if o.by == By::NotRun {
                        evidence.push_str(&o.note);
                    } else {
                        let _ = write!(evidence, "Tester: {}", o.note);
                    }
                }
                let _ = writeln!(
                    md,
                    "| {} | {} | {} | {} | {} | {} |",
                    o.step.id,
                    cell(o.step.title),
                    cell(&o.step.covers.join(", ")),
                    o.verdict,
                    o.by,
                    cell(&evidence)
                );
            }
        }
    }
    md
}

#[cfg(test)]
#[path = "hardware_report_tests.rs"]
mod tests;
