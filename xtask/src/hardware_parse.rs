//! What `cargo xtask hardware` reads, parsed without touching a camera:
//! libtest's output, camctl.app's event log, `top`'s wakeup samples,
//! camctl's JSON, and the times the report quotes.

use std::fmt;

use anyhow::{Context, Result};
use serde_json::Value;

/// How one libtest test ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestResult {
    Passed,
    Failed,
    Ignored,
}

/// One test from libtest's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRun {
    pub name: String,
    pub result: TestResult,
    /// Why it failed (its panic message) or was ignored; empty otherwise.
    pub detail: String,
}

/// The most lines of a failure's output kept as its detail.
const DETAIL_LINES: usize = 12;

/// A status libtest prints after `test NAME ... `, with the ignore reason.
fn status(text: &str) -> Option<(TestResult, String)> {
    let text = text.trim();
    match text {
        "ok" => Some((TestResult::Passed, String::new())),
        "FAILED" => Some((TestResult::Failed, String::new())),
        _ => text.strip_prefix("ignored").map(|reason| {
            let reason = reason.trim_start_matches(',').trim();
            (TestResult::Ignored, reason.to_owned())
        }),
    }
}

/// The tests in libtest's human output (`cargo test`, one thread), in the
/// order they ran. A test whose result never came, because the test
/// binary died under it, counts as failed. A failed test's detail is its
/// captured output, the panic message first.
pub fn libtest(out: &str) -> Vec<TestRun> {
    let mut runs: Vec<TestRun> = Vec::new();
    let mut pending: Option<String> = None;
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("test ")
            && let Some((name, tail)) = rest.split_once(" ... ")
        {
            let name = name.trim_end_matches(" - should panic").trim().to_owned();
            match status(tail) {
                Some((result, detail)) => runs.push(TestRun {
                    name,
                    result,
                    detail,
                }),
                None => pending = Some(name),
            }
            continue;
        }
        if let Some(name) = pending.take() {
            match status(line) {
                Some((result, detail)) => runs.push(TestRun {
                    name,
                    result,
                    detail,
                }),
                None => pending = Some(name),
            }
        }
    }
    if let Some(name) = pending {
        runs.push(TestRun {
            name,
            result: TestResult::Failed,
            detail: "did not finish: the test binary exited during it".to_owned(),
        });
    }
    for run in &mut runs {
        if run.result == TestResult::Failed
            && run.detail.is_empty()
            && let Some(output) = failure_output(out, &run.name)
        {
            run.detail = output;
        }
    }
    runs
}

/// The output libtest captured for the failed test `name`, from its
/// `---- NAME stdout ----` section.
fn failure_output(out: &str, name: &str) -> Option<String> {
    let header = format!("---- {name} stdout ----");
    let mut lines = out.lines().skip_while(|l| l.trim() != header);
    lines.next()?;
    let kept: Vec<&str> = lines
        .take_while(|l| !l.starts_with("---- ") && l.trim() != "failures:")
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("note: run with `RUST_BACKTRACE"))
        .take(DETAIL_LINES)
        .collect();
    (!kept.is_empty()).then(|| kept.join("\n"))
}

/// Whether `text` matches `pattern` as a whole, where `*` matches any run
/// of characters, none included.
pub fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    // Where the last `*` was, and where in the text it started matching.
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Whether `message` matches any of `pattern`'s `|`-separated
/// alternatives, each a [`glob`].
pub fn matches(pattern: &str, message: &str) -> bool {
    pattern.split('|').any(|alt| glob(alt, message))
}

/// One line of camctl.app's event log.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogLine<'a> {
    /// When it was written, in seconds on a scale fit for differences, if
    /// the line starts with the log's `YYYY-MM-DD HH:MM:SS.mmm` stamp.
    pub at: Option<f64>,
    /// The message after the stamp, or the whole line without one.
    pub message: &'a str,
}

/// Split a log line, as `crates/app/src/events.rs` writes it, into its
/// time and message.
pub fn log_line(line: &str) -> LogLine<'_> {
    let stamped = line
        .get(..23)
        .and_then(stamp)
        .zip(line.get(23..).and_then(|rest| rest.strip_prefix(' ')));
    match stamped {
        Some((at, message)) => LogLine {
            at: Some(at),
            message,
        },
        None => LogLine {
            at: None,
            message: line,
        },
    }
}

/// Days from 1970-01-01 to a date in the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD HH:MM:SS.mmm` as seconds since 1970 in the same (local)
/// zone, or `None` if it is not one.
fn stamp(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let shape = b.len() == 23
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b' '
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b'.';
    if !shape {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(range)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let days = days_from_civil(num(0..4)?, num(5..7)?, num(8..10)?);
    let secs = days * 86_400 + num(11..13)? * 3600 + num(14..16)? * 60 + num(17..19)?;
    let millis = num(20..23)?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "log times are well inside f64's exact integer range"
    )]
    let at = secs as f64 + millis as f64 / 1000.0;
    Some(at)
}

/// The text written to the log since a mark at byte `mark`. `same_file`
/// is whether `camctl.log` is still the file the mark was taken on; when
/// it is not, the log passed its size limit and moved to `camctl.log.1`
/// (`rotated`), so its tail past the mark comes first. A log cut shorter
/// than the mark by hand is read whole.
pub fn since(rotated: Option<&[u8]>, current: &[u8], mark: u64, same_file: bool) -> String {
    let mark = usize::try_from(mark).unwrap_or(usize::MAX);
    if same_file {
        let new = current.get(mark..).unwrap_or(current);
        return String::from_utf8_lossy(new).into_owned();
    }
    let mut text = rotated
        .and_then(|r| r.get(mark..))
        .map(|tail| String::from_utf8_lossy(tail).into_owned())
        .unwrap_or_default();
    text.push_str(&String::from_utf8_lossy(current));
    text
}

/// The idle wakeup counts, one per sample, from
/// `top -l N -pid PID -stats pid,idlew`. top prints each process's total
/// since it started, so differences between samples are the wakeups in
/// between.
pub fn top_samples(out: &str) -> Vec<u64> {
    let mut samples = Vec::new();
    let mut lines = out.lines();
    while let Some(line) = lines.next() {
        if line.split_whitespace().next() != Some("PID") {
            continue;
        }
        let count = lines
            .next()
            .and_then(|row| row.split_whitespace().nth(1))
            .map(|n| n.trim_end_matches(['+', '-']))
            .and_then(|n| n.parse().ok());
        if let Some(count) = count {
            samples.push(count);
        }
    }
    samples
}

/// Where the camera points, as `camctl --json point` prints it: degrees
/// right and up, and zoom, each `None` when the camera did not say.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub right: Option<f64>,
    pub up: Option<f64>,
    pub zoom: Option<f64>,
}

impl fmt::Display for Pose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let show = |v: Option<f64>| v.map_or_else(|| "?".to_owned(), |v| v.to_string());
        write!(
            f,
            "right {} up {} zoom {}",
            show(self.right),
            show(self.up),
            show(self.zoom)
        )
    }
}

/// Parse `camctl --json point`'s output.
pub fn pose(json: &str) -> Result<Pose> {
    let v: Value = serde_json::from_str(json).context("camctl point printed invalid JSON")?;
    let field = |k: &str| v.get(k).and_then(Value::as_f64);
    if !v.is_object() {
        anyhow::bail!("camctl point printed no object: {json}");
    }
    Ok(Pose {
        right: field("right"),
        up: field("up"),
        zoom: field("zoom"),
    })
}

/// A camera as `camctl --json list` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub index: usize,
    pub name: String,
    pub vendor_id: String,
    pub product_id: String,
    pub location: String,
}

impl fmt::Display for Listed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}:{}, location {})",
            self.name, self.vendor_id, self.product_id, self.location
        )
    }
}

/// Parse `camctl --json list`'s output.
pub fn cameras(json: &str) -> Result<Vec<Listed>> {
    let v: Value = serde_json::from_str(json).context("camctl list printed invalid JSON")?;
    let list = v.as_array().context("camctl list printed no array")?;
    list.iter()
        .map(|c| {
            let text = |k: &str| {
                c.get(k)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .with_context(|| format!("camctl list gave a camera without {k}"))
            };
            let index = c
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|i| usize::try_from(i).ok())
                .context("camctl list gave a camera without an index")?;
            Ok(Listed {
                index,
                name: text("name")?,
                vendor_id: text("vendor_id")?,
                product_id: text("product_id")?,
                location: text("location")?,
            })
        })
        .collect()
}

/// The Tiny 2 Lite's USB vendor and product IDs.
pub const TINY_2_LITE: &str = "3564:fef9";

/// The camera a `-c` selector picks, as camctl picks it: an index, a
/// `VID:PID`, a `0x` location, a whole name, or part of a name, in any
/// case. Without a selector, the first Tiny 2 Lite.
pub fn select<'a>(cams: &'a [Listed], selector: Option<&str>) -> Option<&'a Listed> {
    let s = selector.unwrap_or(TINY_2_LITE).trim().to_lowercase();
    if let Ok(index) = s.parse::<usize>() {
        return cams.iter().find(|c| c.index == index);
    }
    if let Some((vid, pid)) = s.split_once(':') {
        return cams.iter().find(|c| {
            c.vendor_id.eq_ignore_ascii_case(vid) && c.product_id.eq_ignore_ascii_case(pid)
        });
    }
    if s.starts_with("0x") {
        return cams.iter().find(|c| c.location.eq_ignore_ascii_case(&s));
    }
    cams.iter()
        .find(|c| c.name.to_lowercase() == s)
        .or_else(|| cams.iter().find(|c| c.name.to_lowercase().contains(&s)))
}

/// A moment as `YYYY-MM-DD HH:MM UTC (HH:MM ET)`, with the date on both
/// sides when they fall on different days. `utc` and `et` are the same
/// moment as `YYYY-MM-DD HH:MM` in each zone.
pub fn when(utc: &str, et: &str) -> String {
    let date = |s: &str| s.split_whitespace().next().unwrap_or_default().to_owned();
    if date(utc) == date(et) {
        let time = et.split_whitespace().nth(1).unwrap_or(et);
        format!("{utc} UTC ({time} ET)")
    } else {
        format!("{utc} UTC ({et} ET)")
    }
}

/// The first process ID `pgrep` printed.
pub fn first_pid(out: &str) -> Option<u32> {
    out.lines().next()?.trim().parse().ok()
}

#[cfg(test)]
#[path = "hardware_parse_tests.rs"]
mod tests;
