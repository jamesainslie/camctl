//! `cargo xtask hardware`: camctl's checks on a real camera.
//!
//! Tier 1 is the automated CLI suite, `crates/cli/tests/hardware.rs`,
//! whose tests are ignored unless asked for. Tier 2 is a table of guided
//! steps for camctl.app ([`crate::hardware_steps`]): the tester does
//! something, and each step is judged from evidence gathered as it runs
//! (new lines in the app's event log, the camera's position read with
//! camctl, whether the app runs, its idle wakeups) or, where that falls
//! short, by the tester. Both tiers end up in one Markdown report.
//!
//! The tester's terminal and the evidence sources sit behind
//! [`Console`] and [`Evidence`], so everything but the thin I/O at the
//! bottom of this file is tested with scripted answers and fake evidence.

use std::fmt::{self, Write as _};
use std::fs;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

pub use crate::hardware_parse::Pose;
use crate::hardware_parse::{self as parse, log_line, matches};
use crate::hardware_report::{self as report, AppTier, CliTier, Environment, Recovery};
use crate::hardware_steps;
use crate::proc::{self, output};

/// Physical setup shared by consecutive steps, so the tester plugs,
/// unplugs or turns the screen reader on once, and can skip it all.
#[derive(Debug)]
pub struct Group {
    pub id: &'static str,
    pub title: &'static str,
    /// What the group needs that the others do not.
    pub needs: &'static str,
}

/// How a step's result is decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judge {
    /// From the evidence when every finding holds; otherwise the tester
    /// sees the evidence and decides.
    Evidence,
    /// Always by the tester, with the evidence shown.
    Tester,
}

/// Evidence a step gathers.
#[derive(Debug, Clone, Copy)]
pub enum Probe {
    /// A line written to the app's log during the step matches this
    /// pattern ([`matches()`]: `*` for any text, `|` between alternatives).
    Log(&'static str),
    /// No line written during the step matches.
    NoLog(&'static str),
    /// The time from the first line matching `from` to the next matching
    /// `to`; passes when within `within` seconds, else it is shown.
    LogGap {
        from: &'static str,
        to: &'static str,
        within: f64,
    },
    /// Where the camera points before and after, shown.
    Pose,
    /// The camera ends where it began, within [`POSE_TOLERANCE`].
    PoseKept,
    /// Where the camera ends satisfies `ok`, described by `what`.
    PoseAfter {
        what: &'static str,
        ok: fn(&Pose) -> bool,
    },
    /// camctl.app is (or is not) running once the step is done.
    App { running: bool },
    /// camctl.app's idle wakeups over about 10 s, after the step, with
    /// the Mac's load: under heavy load top reads them low.
    Wakeups,
}

/// One check of the app, as the tester sees it.
#[derive(Debug)]
pub struct Step {
    /// Stable, for the report and for referring to the step.
    pub id: &'static str,
    /// The [`Group`] it belongs to.
    pub group: &'static str,
    pub title: &'static str,
    /// The items of the hardware check list it covers, as
    /// `section N` (`shell-fixes 6`).
    pub covers: &'static [&'static str],
    /// What to get ready first; evidence is marked after it.
    pub setup: Option<&'static str>,
    /// What the tester does.
    pub action: &'static str,
    /// What passing looks like.
    pub expect: &'static str,
    pub judge: Judge,
    pub probes: &'static [Probe],
}

/// What one probe found: whether it holds (`None` when it cannot say)
/// and what it saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub verdict: Option<bool>,
    pub text: String,
}

impl Finding {
    fn holds(holds: bool, text: String) -> Self {
        Self {
            verdict: Some(holds),
            text,
        }
    }

    fn shows(text: String) -> Self {
        Self {
            verdict: None,
            text,
        }
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mark = match self.verdict {
            Some(true) => "[ok]",
            Some(false) => "[no]",
            None => "[--]",
        };
        write!(f, "{mark} {}", self.text)
    }
}

/// A check's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
    Skipped,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skipped => "skipped",
        })
    }
}

/// Who decided a check's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Evidence,
    Tester,
    /// Nobody: the step did not run.
    NotRun,
}

impl fmt::Display for By {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Evidence => "evidence",
            Self::Tester => "tester",
            Self::NotRun => "",
        })
    }
}

/// How one step went.
#[derive(Debug)]
pub struct Outcome<'a> {
    pub step: &'a Step,
    pub verdict: Verdict,
    pub by: By,
    /// Each finding, as shown to the tester.
    pub evidence: Vec<String>,
    /// What the tester said, or why the step did not run.
    pub note: String,
}

/// Where the app's log stood when a step began.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogMark {
    /// Its length in bytes.
    pub len: u64,
    /// The file's inode, to tell a rotated log; `None` with no log yet.
    pub inode: Option<u64>,
}

/// The tester's terminal.
pub trait Console {
    /// Show `text`.
    fn say(&mut self, text: &str);
    /// Show `prompt` and read a line; `None` at the end of input.
    fn ask(&mut self, prompt: &str) -> Option<String>;
}

/// Where evidence comes from.
pub trait Evidence {
    fn log_mark(&mut self) -> LogMark;
    /// The log's lines written since `mark`.
    fn log_since(&mut self, mark: &LogMark) -> Result<Vec<String>>;
    /// Where the camera points now.
    fn pose(&mut self) -> Result<Pose>;
    /// camctl.app's process, if it runs.
    fn app_pid(&mut self) -> Result<Option<u32>>;
    /// The executable process `pid` runs, if it still runs.
    fn executable(&mut self, pid: u32) -> Result<Option<PathBuf>>;
    /// The process's idle wakeup count, sampled every
    /// [`WAKEUP_EVERY_SECS`], [`WAKEUP_SAMPLES`] times.
    fn wakeups(&mut self, pid: u32) -> Result<Vec<u64>>;
    /// How busy the Mac is.
    fn load(&mut self) -> Result<Load>;
}

/// How busy the Mac is: its 1-minute load average and its cores.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Load {
    pub one_minute: f64,
    pub cores: usize,
}

impl Load {
    /// Whether the load is over a quarter of the cores. top reads idle
    /// wakeups as 0 on a Mac that busy, whatever the app does (it read 0
    /// at a load of 237), so a low count proves nothing then.
    #[must_use]
    pub fn busy(&self) -> bool {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a core count is far inside f64's exact integer range"
        )]
        let cores = self.cores as f64;
        self.one_minute > cores / 4.0
    }
}

impl fmt::Display for Load {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "load {:.1} on {} cores", self.one_minute, self.cores)
    }
}

/// How far, in degrees or zoom units, a kept pose may drift: `GET_CUR`
/// reports whole degrees, and the motor settles within a degree or two.
pub const POSE_TOLERANCE: f64 = 3.0;

/// The wakeup sampling: every 2 s, six samples, so five intervals over
/// 10 s, each as long as the sync timer's period it is looking for.
pub const WAKEUP_EVERY_SECS: u64 = 2;
pub const WAKEUP_SAMPLES: usize = 6;

/// The most idle wakeups over the sample that pass without asking. A
/// 2-second timer shows about 5 in 10 s; other wakeups (AppKit, the
/// system) add to it, so only a count well under that passes by itself.
const WAKEUPS_ALLOWED: u64 = 2;

/// A log line's message matching `pattern`, if any.
fn find_line<'l>(pattern: &str, lines: &'l [String]) -> Option<&'l str> {
    lines
        .iter()
        .map(|l| log_line(l).message)
        .find(|m| matches(pattern, m))
}

fn log_finding(pattern: &str, lines: &Result<Vec<String>>) -> Finding {
    match lines {
        Err(e) => Finding::shows(format!("could not read the log: {e:#}")),
        Ok(lines) => match find_line(pattern, lines) {
            Some(m) => Finding::holds(true, format!("log has `{m}`")),
            None => Finding::holds(false, format!("log lacks `{pattern}`")),
        },
    }
}

fn no_log_finding(pattern: &str, lines: &Result<Vec<String>>) -> Finding {
    match lines {
        Err(e) => Finding::shows(format!("could not read the log: {e:#}")),
        Ok(lines) => match find_line(pattern, lines) {
            Some(m) => Finding::holds(false, format!("log has `{m}`, which it should not")),
            None => Finding::holds(true, format!("log has no `{pattern}`")),
        },
    }
}

fn gap_finding(from: &str, to: &str, within: f64, lines: &Result<Vec<String>>) -> Finding {
    let lines = match lines {
        Err(e) => return Finding::shows(format!("could not read the log: {e:#}")),
        Ok(lines) => lines,
    };
    let parsed: Vec<_> = lines.iter().map(|l| log_line(l)).collect();
    let start = parsed.iter().position(|l| matches(from, l.message));
    let gap = start.and_then(|i| {
        let begun = parsed[i].at?;
        let ended = parsed[i + 1..]
            .iter()
            .find(|l| matches(to, l.message))?
            .at?;
        Some(ended - begun)
    });
    match gap {
        None => Finding::shows(format!("log has no `{from}` followed by `{to}`")),
        Some(gap) => {
            let text = format!("`{from}` to `{to}`: {gap:.1} s");
            if gap <= within {
                Finding::holds(true, text)
            } else {
                Finding::shows(format!("{text}, over {within:.0} s"))
            }
        }
    }
}

fn show_pose(pose: &Result<Pose>) -> String {
    match pose {
        Ok(p) => p.to_string(),
        Err(e) => format!("unknown ({e:#})"),
    }
}

fn pose_finding(before: &Result<Pose>, after: &Result<Pose>) -> Finding {
    Finding::shows(format!(
        "camera before: {}; after: {}",
        show_pose(before),
        show_pose(after)
    ))
}

fn kept_finding(before: &Result<Pose>, after: &Result<Pose>) -> Finding {
    let text = format!(
        "camera before: {}; after: {}",
        show_pose(before),
        show_pose(after)
    );
    let (Ok(was), Ok(now)) = (before, after) else {
        return Finding::shows(text);
    };
    let close = |from: Option<f64>, to: Option<f64>| Some((from? - to?).abs() <= POSE_TOLERANCE);
    match (
        close(was.right, now.right),
        close(was.up, now.up),
        close(was.zoom, now.zoom),
    ) {
        (Some(r), Some(u), Some(z)) => Finding::holds(
            r && u && z,
            format!("{text} (kept within {POSE_TOLERANCE:.0})"),
        ),
        _ => Finding::shows(text),
    }
}

fn pose_after_finding(what: &str, ok: fn(&Pose) -> bool, after: &Result<Pose>) -> Finding {
    match after {
        Ok(p) => Finding::holds(ok(p), format!("camera after: {p}; expected {what}")),
        Err(e) => Finding::shows(format!("could not read the camera: {e:#}")),
    }
}

fn app_finding(running: bool, pid: &Result<Option<u32>>) -> Finding {
    match pid {
        Err(e) => Finding::shows(format!("could not look for camctl.app: {e:#}")),
        Ok(Some(pid)) => Finding::holds(running, format!("camctl.app is running (pid {pid})")),
        Ok(None) => Finding::holds(!running, "camctl.app is not running".to_owned()),
    }
}

/// The wakeups `samples`, judged only when the Mac's `load` is known and
/// light enough for top to count them.
fn wakeups_finding(samples: &[u64], load: &Result<Load>) -> Finding {
    if samples.len() < 2 {
        return Finding::shows(format!(
            "top gave {} wakeup sample(s); two or more are needed",
            samples.len()
        ));
    }
    let deltas: Vec<u64> = samples
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .collect();
    let total: u64 = deltas.iter().sum();
    let secs = WAKEUP_EVERY_SECS * deltas.len() as u64;
    let shown: Vec<String> = deltas.iter().map(u64::to_string).collect();
    let plural = if total == 1 { "" } else { "s" };
    let mut text = format!(
        "{total} idle wakeup{plural} in {secs} s (per {WAKEUP_EVERY_SECS} s: {})",
        shown.join(", ")
    );
    if deltas.iter().all(|&d| d > 0) {
        // Writing to a String cannot fail.
        let _ = write!(text, "; it woke in every {WAKEUP_EVERY_SECS} s interval");
    }
    let load = match load {
        Ok(load) => *load,
        Err(e) => {
            return Finding::shows(format!(
                "{text}; could not read the load average ({e:#}), and top undercounts under load, so check Activity Monitor's Idle Wake Ups"
            ));
        }
    };
    let _ = write!(text, " ({load})");
    if load.busy() {
        return Finding::shows(format!(
            "{text}; the Mac is busy (over a quarter of its cores), and top undercounts wakeups under load, so check Activity Monitor's Idle Wake Ups"
        ));
    }
    if total <= WAKEUPS_ALLOWED {
        Finding::holds(true, text)
    } else {
        Finding::shows(format!(
            "{text}; more than {WAKEUPS_ALLOWED}, so check Activity Monitor's Idle Wake Ups"
        ))
    }
}

/// What the tester said at a prompt that waits for them.
enum Go {
    Ready,
    Skip,
    Quit,
}

/// Wait for Enter (ready), `s` (skip) or `q` (quit); the end of input
/// quits.
fn go(console: &mut dyn Console, prompt: &str) -> Go {
    loop {
        let Some(line) = console.ask(prompt) else {
            return Go::Quit;
        };
        match line.trim().to_lowercase().as_str() {
            "" => return Go::Ready,
            "s" | "skip" => return Go::Skip,
            "q" | "quit" => return Go::Quit,
            _ => console.say("Press Enter, or type s to skip or q to quit."),
        }
    }
}

/// The tester's verdict on a step, or that they quit.
fn verdict(console: &mut dyn Console) -> Option<Verdict> {
    loop {
        let line = console.ask("Result? p pass, f fail, s skip, q quit: ")?;
        match line.trim().to_lowercase().as_str() {
            "p" | "pass" => return Some(Verdict::Pass),
            "f" | "fail" => return Some(Verdict::Fail),
            "s" | "skip" => return Some(Verdict::Skipped),
            "q" | "quit" => return None,
            _ => console.say("Type p, f, s or q."),
        }
    }
}

/// The step's result from its findings alone, if they settle it: a step
/// judged by evidence passes when every finding holds. Anything else is
/// for the tester, so evidence that falls short never fails a step by
/// itself (the tester may have done the step differently).
fn decide(judge: Judge, findings: &[Finding]) -> Option<Verdict> {
    let all_hold = !findings.is_empty() && findings.iter().all(|f| f.verdict == Some(true));
    (judge == Judge::Evidence && all_hold).then_some(Verdict::Pass)
}

/// Gather the findings for `step`, the tester having done it.
fn gather(
    step: &Step,
    mark: &LogMark,
    before: Option<&Result<Pose>>,
    console: &mut dyn Console,
    evidence: &mut dyn Evidence,
) -> Vec<Finding> {
    let needs_log = step
        .probes
        .iter()
        .any(|p| matches!(p, Probe::Log(_) | Probe::NoLog(_) | Probe::LogGap { .. }));
    let lines = if needs_log {
        evidence.log_since(mark)
    } else {
        Ok(Vec::new())
    };
    let needs_pose = step
        .probes
        .iter()
        .any(|p| matches!(p, Probe::Pose | Probe::PoseKept | Probe::PoseAfter { .. }));
    let after = needs_pose.then(|| evidence.pose());
    let unread = || Err(anyhow::anyhow!("not read"));
    let before = before.map_or_else(unread, |b| match b {
        Ok(p) => Ok(*p),
        Err(e) => Err(anyhow::anyhow!("{e:#}")),
    });
    let after = after.unwrap_or_else(unread);
    let mut findings = Vec::new();
    for probe in step.probes {
        findings.push(match *probe {
            Probe::Log(p) => log_finding(p, &lines),
            Probe::NoLog(p) => no_log_finding(p, &lines),
            Probe::LogGap { from, to, within } => gap_finding(from, to, within, &lines),
            Probe::Pose => pose_finding(&before, &after),
            Probe::PoseKept => kept_finding(&before, &after),
            Probe::PoseAfter { what, ok } => pose_after_finding(what, ok, &after),
            Probe::App { running } => app_finding(running, &evidence.app_pid()),
            Probe::Wakeups => match evidence.app_pid() {
                Ok(Some(pid)) => {
                    console.say(&format!(
                        "Sampling camctl.app's wakeups for about {} s; leave the preview hidden.",
                        WAKEUP_EVERY_SECS * (WAKEUP_SAMPLES as u64 - 1)
                    ));
                    match evidence.wakeups(pid) {
                        Ok(samples) => wakeups_finding(&samples, &evidence.load()),
                        Err(e) => Finding::shows(format!("could not sample wakeups: {e:#}")),
                    }
                }
                Ok(None) => Finding::shows(
                    "camctl.app is not running, so its wakeups cannot be sampled".to_owned(),
                ),
                Err(e) => Finding::shows(format!("could not look for camctl.app: {e:#}")),
            },
        });
    }
    findings
}

fn not_run<'a>(step: &'a Step, why: &str) -> Outcome<'a> {
    Outcome {
        step,
        verdict: Verdict::Skipped,
        by: By::NotRun,
        evidence: Vec::new(),
        note: why.to_owned(),
    }
}

const QUIT: &str = "not run: the tester quit";

/// Run one step. `None` when the tester quit at it.
fn run_step<'a>(
    step: &'a Step,
    number: usize,
    total: usize,
    console: &mut dyn Console,
    evidence: &mut dyn Evidence,
) -> Option<Outcome<'a>> {
    console.say(&format!(
        "\n[{number}/{total}] {} ({}; covers {})",
        step.title,
        step.id,
        step.covers.join(", ")
    ));
    if let Some(setup) = step.setup {
        console.say(&format!("First: {setup}"));
        match go(console, "Press Enter when ready (s skip, q quit): ") {
            Go::Ready => {}
            Go::Skip => return Some(not_run(step, "skipped by the tester")),
            Go::Quit => return None,
        }
    }
    let mark = evidence.log_mark();
    let wants_before = step
        .probes
        .iter()
        .any(|p| matches!(p, Probe::Pose | Probe::PoseKept));
    let before = wants_before.then(|| evidence.pose());
    if let Some(before) = &before {
        console.say(&format!("Camera now: {}", show_pose(before)));
    }
    console.say(&format!("Do: {}", step.action));
    console.say(&format!("Expect: {}", step.expect));
    match go(console, "Press Enter when done (s skip, q quit): ") {
        Go::Ready => {}
        Go::Skip => return Some(not_run(step, "skipped by the tester")),
        Go::Quit => return None,
    }
    let findings = gather(step, &mark, before.as_ref(), console, evidence);
    for finding in &findings {
        console.say(&format!("  {finding}"));
    }
    let evidence_text: Vec<String> = findings.iter().map(ToString::to_string).collect();
    if let Some(verdict) = decide(step.judge, &findings) {
        console.say(&format!("{verdict} (from the evidence)"));
        return Some(Outcome {
            step,
            verdict,
            by: By::Evidence,
            evidence: evidence_text,
            note: String::new(),
        });
    }
    let Some(verdict) = verdict(console) else {
        return Some(Outcome {
            step,
            verdict: Verdict::Skipped,
            by: By::NotRun,
            evidence: evidence_text,
            note: "the tester quit at this step".to_owned(),
        });
    };
    let note = match verdict {
        Verdict::Fail => console
            .ask("What did you see? (Enter to leave it out): ")
            .unwrap_or_default()
            .trim()
            .to_owned(),
        Verdict::Skipped => "skipped by the tester".to_owned(),
        Verdict::Pass => String::new(),
    };
    Some(Outcome {
        step,
        verdict,
        by: By::Tester,
        evidence: evidence_text,
        note,
    })
}

/// Run `steps` group by group, in the order of `groups`, asking before
/// each group whether to run it. Every step gets an outcome, run or not.
pub fn run_app<'a>(
    groups: &[Group],
    steps: &'a [Step],
    console: &mut dyn Console,
    evidence: &mut dyn Evidence,
) -> Vec<Outcome<'a>> {
    let total = steps.len();
    let mut outcomes = Vec::with_capacity(total);
    let mut quit = false;
    for group in groups {
        let members: Vec<&Step> = steps.iter().filter(|s| s.group == group.id).collect();
        if members.is_empty() {
            continue;
        }
        if quit {
            outcomes.extend(members.iter().map(|s| not_run(s, QUIT)));
            continue;
        }
        console.say(&format!(
            "\n== {} ({} step{})\nNeeds: {}",
            group.title,
            members.len(),
            if members.len() == 1 { "" } else { "s" },
            group.needs
        ));
        match go(
            console,
            "Press Enter to run this group, s to skip it, q to quit: ",
        ) {
            Go::Ready => {}
            Go::Skip => {
                outcomes.extend(members.iter().map(|s| not_run(s, "group skipped")));
                continue;
            }
            Go::Quit => {
                quit = true;
                outcomes.extend(members.iter().map(|s| not_run(s, QUIT)));
                continue;
            }
        }
        for step in members {
            if quit {
                outcomes.push(not_run(step, QUIT));
                continue;
            }
            let number = outcomes.len() + 1;
            if let Some(outcome) = run_step(step, number, total, console, evidence) {
                outcomes.push(outcome);
            } else {
                quit = true;
                outcomes.push(not_run(step, QUIT));
            }
        }
    }
    outcomes
}

/// `path` through any symlinks, or as it is if it cannot be resolved: a
/// checkout under a linked directory runs from where the link points, so
/// paths are resolved before one is compared with another.
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Tell the tester what the app checks need, whether camctl.app runs,
/// and whether it is a build of this checkout: one whose executable lies
/// under a path in `ours` (the workspace, and the bundle `cargo xtask
/// app` makes). Returns whether to go on.
pub fn intro(console: &mut dyn Console, evidence: &mut dyn Evidence, ours: &[PathBuf]) -> bool {
    console.say(
        "\nApp checks (tier 2). Each step says what to do and what to expect. camctl\n\
         reads the app's log (~/Library/Logs/camctl/camctl.log), the camera's position\n\
         and the app's wakeups as evidence; where that settles a step it passes by\n\
         itself, otherwise answer p (pass), f (fail), s (skip) or q (quit). Steps that\n\
         need the same setup (unplugging, two cameras, VoiceOver) are grouped, and a\n\
         group can be skipped as a whole. Camera permission is reset last.",
    );
    match evidence.app_pid() {
        Ok(Some(pid)) => {
            console.say(&format!("camctl.app is running (pid {pid})."));
            // An older install answers the steps with an older app's log.
            if let Ok(Some(exe)) = evidence.executable(pid)
                && !ours.iter().any(|dir| exe.starts_with(dir))
            {
                console.say(&format!(
                    "It runs {}, which is not a build of this checkout, so the\n\
                     steps would test another version. Quit it and run\n\
                     `cargo xtask app --run`; the installed app is only for the\n\
                     signed group.",
                    exe.display()
                ));
            }
        }
        _ => console.say(
            "camctl.app is not running. Open the installed app, or build and open one\n\
             with `cargo xtask app --run`, and show its preview.",
        ),
    }
    matches!(
        go(console, "Press Enter to start the app checks, q to stop: "),
        Go::Ready
    )
}

// The command and the real evidence sources.

/// A tier to run alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Tier {
    /// The automated CLI suite.
    Cli,
    /// The guided app checks.
    App,
}

/// Tier 1's cargo arguments; xtask adds its job limit. `--show-output`
/// keeps a passing test's `hw-skip:` and `hw-note:` lines for the report.
pub const TIER1_ARGS: [&str; 9] = [
    "test",
    "-p",
    "camctl-cli",
    "--test",
    "hardware",
    "--",
    "--ignored",
    "--test-threads=1",
    "--show-output",
];

/// The cargo arguments that put the camera back from tier 1's snapshot,
/// after a run that stopped without doing so.
pub const RESTORE_ARGS: [&str; 11] = [
    "test",
    "-p",
    "camctl-cli",
    "--test",
    "hardware",
    "--",
    "--ignored",
    "--exact",
    "restore_from_snapshot",
    "--test-threads=1",
    "--show-output",
];

/// The variable telling tier 1 where to keep the camera's starting state
/// while it runs. It deletes the file once it has put the camera back, so
/// a file left behind means a run stopped with the camera changed.
pub const SNAPSHOT_VAR: &str = "CAMCTL_HW_SNAPSHOT";

/// Runs cargo with these arguments and these variables added to its
/// environment.
pub type RunCargo<'a> = dyn FnMut(&[&str], &[(&str, &str)]) -> Result<CargoRun> + 'a;

/// What one cargo run gave.
#[derive(Debug)]
pub struct CargoRun {
    pub success: bool,
    /// Its exit status, as shown.
    pub status: String,
    /// Its standard output.
    pub out: String,
}

/// Which tiers run: `None` to run one, or why it does not.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    cli: Option<&'static str>,
    app: Option<&'static str>,
}

/// The tiers to run for `--only`, given whether standard input is a
/// terminal (the app tier needs a tester to answer).
fn plan(only: Option<Tier>, interactive: bool) -> Result<Plan> {
    let cli = (only == Some(Tier::App)).then_some("--only app");
    let app = match only {
        Some(Tier::Cli) => Some("--only cli"),
        Some(Tier::App) if !interactive => {
            bail!("the app checks need a tester: run them in a terminal")
        }
        _ if !interactive => Some("standard input is not a terminal, so no tester could answer"),
        _ => None,
    };
    Ok(Plan { cli, app })
}

/// Run the hardware checks and write the report.
pub fn run(only: Option<Tier>, report_path: Option<PathBuf>) -> Result<()> {
    let interactive = std::io::stdin().is_terminal();
    let plan = plan(only, interactive)?;
    let camctl = proc::cargo_build(&["-p", "camctl-cli", "--bin", "camctl"], "camctl")?;
    let chosen = std::env::var(parse::CAMERA_VAR).ok();
    let (environment, selector) = environment(&camctl, chosen.as_deref())?;
    eprintln!("Checking {} with -c {selector}", environment.camera);
    let target = proc::target_dir()?;
    let mut console = Terminal;

    let mut interrupted = false;
    let cli = if let Some(why) = plan.cli {
        CliTier::NotRun(why.to_owned())
    } else {
        let (cli, stopped) = cli_tier(&mut console, interactive, &target)?;
        interrupted = stopped;
        cli
    };
    let app = if let Some(why) = plan.app {
        AppTier::NotRun(why.to_owned())
    } else if interrupted {
        AppTier::NotRun("stopped with Ctrl-C during the CLI checks".to_owned())
    } else {
        let mut evidence = System::new(camctl, selector)?;
        let root = crate::root();
        let ours = [real(&root), real(&root.join(crate::dist::bundle()))];
        if intro(&mut console, &mut evidence, &ours) {
            AppTier::Ran(run_app(
                hardware_steps::GROUPS,
                hardware_steps::STEPS,
                &mut console,
                &mut evidence,
            ))
        } else {
            AppTier::NotRun("stopped before the app checks".to_owned())
        }
    };

    let path = report_path.unwrap_or_else(|| target.join("hardware-report.md"));
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    fs::write(&path, report::markdown(&environment, &cli, &app))
        .with_context(|| format!("could not write {}", path.display()))?;
    let t = report::tally(&cli, &app);
    eprintln!(
        "\n{} passed, {} failed, {} skipped. Report: {}",
        t.passed,
        t.failed,
        t.skipped,
        path.display()
    );
    if t.failed > 0 {
        bail!(
            "{} hardware check(s) failed; see {}",
            t.failed,
            path.display()
        );
    }
    Ok(())
}

/// Run tier 1, showing its output as it comes, and read each test's
/// result from libtest's output. Ctrl-C stops the tests but not xtask,
/// which puts the camera back if they left it changed and writes the
/// report; the second value says whether that happened.
fn cli_tier(
    console: &mut dyn Console,
    interactive: bool,
    target: &Path,
) -> Result<(CliTier, bool)> {
    console.say(&format!(
        "\nCLI checks (tier 1): {}\n\
         They move the camera, and a sleeping Tiny 2 Lite ignores pan and tilt until\n\
         an app opens its video, so show camctl.app's preview first. The app only\n\
         reads the camera while idle, so it does not fight the CLI. Ctrl-C stops\n\
         them, and the camera is put back as it was.",
        report::TIER1
    ));
    if interactive {
        match go(
            console,
            "Press Enter to run them, s to skip them, q to quit: ",
        ) {
            Go::Ready => {}
            Go::Skip => return Ok((CliTier::NotRun("skipped by the tester".to_owned()), false)),
            Go::Quit => bail!("stopped by the tester"),
        }
    }
    let snapshot = target.join("hardware-snapshot.json");
    let interrupts = proc::Interrupts::catch()?;
    let cli = run_cli(
        &mut |args: &[&str], envs: &[(&str, &str)]| {
            let (status, out) = proc::cargo_tee(args, envs)?;
            Ok(CargoRun {
                success: status.success(),
                status: status.to_string(),
                out,
            })
        },
        &snapshot,
    )?;
    Ok((cli, interrupts.seen()))
}

/// Run tier 1 with `cargo`, telling it to keep its snapshot at
/// `snapshot`. When the run fails (a test failed, the binary died, or
/// Ctrl-C stopped it) and the snapshot is still there, the camera was
/// left changed, so run the test that puts it back from the snapshot,
/// and record how that went.
fn run_cli(cargo: &mut RunCargo<'_>, snapshot: &Path) -> Result<CliTier> {
    let path = snapshot.display().to_string();
    let envs = [(SNAPSHOT_VAR, path.as_str())];
    let run = cargo(&TIER1_ARGS, &envs)?;
    let recovery = if !run.success && snapshot.exists() {
        eprintln!("\nTier 1 stopped with the camera changed; putting it back from {path}.");
        // A restore that cannot run is recorded, so the report still
        // shows tier 1's results and how to put the camera back.
        let restore = cargo(&RESTORE_ARGS, &envs).unwrap_or_else(|e| CargoRun {
            success: false,
            status: format!("could not run it: {e:#}"),
            out: String::new(),
        });
        Some(recovery(&run.status, &restore, snapshot.exists(), &path))
    } else {
        None
    };
    Ok(CliTier::Ran {
        success: run.success,
        status: run.status,
        tests: parse::libtest(&run.out),
        recovery,
    })
}

/// How putting the camera back went, from the `restore` run and whether
/// the snapshot at `path` is still there (tier 1 deletes it once the
/// camera is back). `stopped` is how tier 1 ended.
fn recovery(stopped: &str, restore: &CargoRun, kept: bool, path: &str) -> Recovery {
    let test = parse::libtest(&restore.out)
        .into_iter()
        .find(|t| t.name == "restore_from_snapshot");
    let said = test.as_ref().map(|t| t.detail.as_str()).unwrap_or_default();
    let restored = restore.success && !kept;
    let mut detail = if restored {
        format!("tier 1 stopped ({stopped}) with the camera changed; put it back from {path}")
    } else {
        format!(
            "tier 1 stopped ({stopped}) with the camera changed, and putting it back failed ({})",
            restore.status
        )
    };
    if !said.is_empty() {
        let _ = write!(detail, ": {said}");
    }
    if !restored && kept {
        let _ = write!(
            detail,
            "\nIts starting state is still in {path}; put it back with `{SNAPSHOT_VAR}={path} cargo {}`",
            RESTORE_ARGS.join(" ")
        );
    }
    Recovery { restored, detail }
}

/// The tester's terminal: standard output and input.
struct Terminal;

impl Console for Terminal {
    fn say(&mut self, text: &str) {
        println!("{text}");
    }

    fn ask(&mut self, prompt: &str) -> Option<String> {
        print!("{prompt}");
        // A prompt that does not show is harmless; the read still works.
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line),
        }
    }
}

/// A command's standard output, trimmed; an error with its standard
/// error if it fails.
fn capture(command: &mut Command) -> Result<String> {
    let shown = format!("{command:?}");
    let out = command
        .output()
        .with_context(|| format!("could not run {shown}"))?;
    if !out.status.success() {
        bail!(
            "{shown} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Where and on what the checks run, and the `-c` selector that picks
/// the camera: `chosen` (from `CAMCTL_HW_CAMERA`), or else the first Tiny
/// 2 Lite's location. Fails when no camera, or more than one, matches.
fn environment(camctl: &Path, chosen: Option<&str>) -> Result<(Environment, String)> {
    let list = capture(Command::new(camctl).args(["--json", "list"]))?;
    let cameras = parse::cameras(&list)?;
    let (selector, camera) = parse::choose(&cameras, chosen)?;
    let macos = format!(
        "{} ({})",
        output("sw_vers", &["-productVersion"])?,
        output("sw_vers", &["-buildVersion"])?
    );
    let mut commit = output("git", &["rev-parse", "--short", "HEAD"])?;
    if !output("git", &["status", "--porcelain"])?.is_empty() {
        commit.push_str(", with uncommitted changes");
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("the clock is before 1970")?
        .as_secs()
        .to_string();
    let format = "+%Y-%m-%d %H:%M";
    let utc = capture(Command::new("date").args(["-u", "-r", &secs, format]))?;
    let et = capture(
        Command::new("date")
            .env("TZ", "America/New_York")
            .args(["-r", &secs, format]),
    )?;
    let environment = Environment {
        date: parse::when(&utc, &et),
        macos,
        camctl: capture(Command::new(camctl).arg("--version"))?,
        commit,
        camera: camera.to_string(),
        selector: selector.clone(),
    };
    Ok((environment, selector))
}

/// Evidence from this Mac: the app's log, camctl, pgrep and top.
struct System {
    camctl: PathBuf,
    selector: String,
    /// `~/Library/Logs/camctl/camctl.log`, as `crates/app/src/events.rs`
    /// writes it.
    log: PathBuf,
}

impl System {
    fn new(camctl: PathBuf, selector: String) -> Result<Self> {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(Self {
            camctl,
            selector,
            log: PathBuf::from(home).join("Library/Logs/camctl/camctl.log"),
        })
    }
}

impl Evidence for System {
    fn log_mark(&mut self) -> LogMark {
        fs::metadata(&self.log)
            .map(|m| LogMark {
                len: m.len(),
                inode: Some(m.ino()),
            })
            .unwrap_or_default()
    }

    fn log_since(&mut self, mark: &LogMark) -> Result<Vec<String>> {
        let (current, inode) = match fs::File::open(&self.log) {
            Ok(mut file) => {
                let inode = file.metadata().map(|m| m.ino()).ok();
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut file, &mut bytes)
                    .with_context(|| format!("could not read {}", self.log.display()))?;
                (bytes, inode)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), None),
            Err(e) => {
                return Err(e).with_context(|| format!("could not open {}", self.log.display()));
            }
        };
        let same = mark.inode.is_some() && inode == mark.inode;
        // With no log at the mark, nothing before it was rotated away.
        let rotated = (mark.inode.is_some() && !same)
            .then(|| fs::read(self.log.with_extension("log.1")).ok())
            .flatten();
        let text = parse::since(rotated.as_deref(), &current, mark.len, same);
        Ok(text.lines().map(str::to_owned).collect())
    }

    fn pose(&mut self) -> Result<Pose> {
        let json =
            capture(Command::new(&self.camctl).args(["-c", &self.selector, "--json", "point"]))?;
        parse::pose(&json)
    }

    fn app_pid(&mut self) -> Result<Option<u32>> {
        // The bundle's executable, or a bare `cargo run -p camctl-app`.
        for args in [
            ["-f", r"camctl\.app/Contents/MacOS/camctl"],
            ["-x", "camctl-app"],
        ] {
            let out = Command::new("pgrep")
                .args(args)
                .output()
                .context("could not run pgrep")?;
            // pgrep exits 1 when nothing matches.
            match out.status.code() {
                Some(0) => return Ok(parse::first_pid(&String::from_utf8_lossy(&out.stdout))),
                Some(1) => {}
                _ => bail!(
                    "pgrep failed ({}): {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            }
        }
        Ok(None)
    }

    fn executable(&mut self, pid: u32) -> Result<Option<PathBuf>> {
        // macOS's ps gives the full path as the command name.
        let out = Command::new("ps")
            .args(["-o", "comm=", "-p", &pid.to_string()])
            .output()
            .context("could not run ps")?;
        let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Ok((out.status.success() && !path.is_empty()).then(|| real(Path::new(&path))))
    }

    fn wakeups(&mut self, pid: u32) -> Result<Vec<u64>> {
        let out = capture(Command::new("top").args([
            "-l",
            &WAKEUP_SAMPLES.to_string(),
            "-s",
            &WAKEUP_EVERY_SECS.to_string(),
            "-pid",
            &pid.to_string(),
            "-stats",
            "pid,idlew",
        ]))?;
        Ok(parse::top_samples(&out))
    }

    fn load(&mut self) -> Result<Load> {
        let out = capture(Command::new("sysctl").args(["-n", "vm.loadavg"]))?;
        let one_minute = parse::load_average(&out)
            .with_context(|| format!("sysctl vm.loadavg printed {out:?}"))?;
        let cores = std::thread::available_parallelism()
            .context("could not count the cores")?
            .get();
        Ok(Load { one_minute, cores })
    }
}

#[cfg(test)]
#[path = "hardware_tests.rs"]
mod tests;
