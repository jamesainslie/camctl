//! Running the real camctl binary against the connected camera, reading
//! where the camera points, and putting it back as each test found it.

use std::fmt::Write as _;
use std::os::fd::{FromRawFd as _, OwnedFd};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use super::json::{self, Aim, ControlRow, Listed};
use super::pick::{self, CAMERA_VAR};
use super::restore::{self, STOPS, Stage};
use super::settle::{self, Policy};

/// The camctl binary under test.
pub const BIN: &str = env!("CARGO_BIN_EXE_camctl");

/// The longest any single camctl run may take before it is killed.
const TIMEOUT: Duration = Duration::from_secs(30);

/// How far, in degrees or zoom units, a camera that should not have
/// moved may read from where it was. `GET_CUR` reports whole degrees.
pub const STILL: f64 = 1.0;

/// How close, in degrees or zoom units, a camera sent somewhere must come.
pub const NEAR: f64 = 1.5;

/// The tilt below which a Tiny 2 Lite is taken to be asleep: it sleeps
/// at about -84 degrees, after `camctl sleep` aims it at -80.
pub const ASLEEP_BELOW: f64 = -79.5;

/// How long a position may take to settle or reach its target: a zoom
/// across the Tiny 2 Lite's whole range takes about 4 s.
pub const SETTLE: Duration = Duration::from_secs(15);

/// A note in the test's output, for the report: what the test saw that
/// is worth knowing even when it passed. Run with `--show-output` to see
/// the notes of passing tests.
pub fn note(text: &str) {
    println!("hw-note: {text}");
}

/// A check that does not apply to this camera or setup, and why. The test
/// passes; the report lists it as skipped.
pub fn skip(text: &str) {
    println!("hw-skip: {text}");
}

/// Fail the test with `message`.
#[track_caller]
#[expect(
    clippy::panic,
    reason = "test support: failing the test is its job (clippy.toml lets tests panic, but sees this helper as shipped code)"
)]
pub fn fail(message: &str) -> ! {
    panic!("{message}")
}

/// How one camctl run ended.
#[derive(Debug, Clone)]
pub struct Run {
    /// The arguments, for messages.
    pub args: Vec<String>,
    /// The exit status, or `None` when a signal killed it.
    pub code: Option<i32>,
    /// The signal that killed it, if one did.
    pub signal: Option<i32>,
    /// Standard output, as bytes.
    pub stdout: Vec<u8>,
    /// Standard error.
    pub stderr: String,
    /// How long it ran.
    pub elapsed: Duration,
    /// Whether it outlived its timeout and was killed.
    pub timed_out: bool,
}

impl Run {
    /// Standard output as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// The run, for a failure message.
    pub fn describe(&self) -> String {
        let mut text = format!(
            "camctl {}: exit {:?}, signal {:?}, {} ms{}",
            self.args.join(" "),
            self.code,
            self.signal,
            self.elapsed.as_millis(),
            if self.timed_out { ", timed out" } else { "" }
        );
        let stdout = self.text();
        if !stdout.trim().is_empty() {
            let _ = write!(text, "\n  stdout: {}", stdout.trim());
        }
        if !self.stderr.trim().is_empty() {
            let _ = write!(text, "\n  stderr: {}", self.stderr.trim());
        }
        text
    }

    /// Fail unless it exited `code`.
    #[track_caller]
    pub fn expect_code(&self, code: i32) -> &Self {
        if self.code != Some(code) {
            fail(&format!("expected exit {code}; {}", self.describe()));
        }
        self
    }

    /// Fail unless standard error contains `text`.
    #[track_caller]
    pub fn expect_stderr(&self, text: &str) -> &Self {
        if !self.stderr.contains(text) {
            fail(&format!("expected {text:?} on stderr; {}", self.describe()));
        }
        self
    }
}

/// A camctl command with these arguments, its input closed and its output
/// captured.
pub fn command<S: AsRef<str>>(args: &[S]) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(args.iter().map(AsRef::as_ref))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// A camctl that is still running.
#[derive(Debug)]
pub struct Running {
    args: Vec<String>,
    pid: libc::pid_t,
    started: Instant,
    output: Receiver<std::io::Result<Output>>,
    done: bool,
}

/// Start `cmd`, whose arguments are `args`.
pub fn start<S: AsRef<str>>(mut cmd: Command, args: &[S]) -> Result<Running, String> {
    let args: Vec<String> = args.iter().map(|a| a.as_ref().to_owned()).collect();
    let started = Instant::now();
    let child = cmd
        .spawn()
        .map_err(|e| format!("could not start {BIN}: {e}"))?;
    let pid = libc::pid_t::try_from(child.id()).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        // The receiver may be gone when a test gave up on the run.
        let _ = tx.send(child.wait_with_output());
    });
    Ok(Running {
        args,
        pid,
        started,
        output: rx,
        done: false,
    })
}

impl Running {
    /// Send it `signal`: `false` when it has already exited, as camctl may
    /// have between two quick signals.
    pub fn signal(&self, signal: libc::c_int) -> bool {
        // SAFETY: kill(2) takes no pointers and only sends a signal. Once
        // camctl exits, the waiter thread reaps it and kill fails with
        // ESRCH; the pid is not reused that quickly.
        let rc = unsafe { libc::kill(self.pid, signal) };
        if rc == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return false;
        }
        fail(&format!(
            "could not signal camctl {}: {err}",
            self.args.join(" ")
        ));
    }

    /// Wait for it to exit, killing it after `timeout`.
    pub fn finish(&mut self, timeout: Duration) -> Result<Run, String> {
        let (output, timed_out) = if let Ok(output) = self.output.recv_timeout(timeout) {
            (output, false)
        } else {
            // SAFETY: as in `signal`; SIGKILL cannot be caught.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
            }
            let output = self
                .output
                .recv()
                .map_err(|_| "camctl's waiter went away".to_owned())?;
            (output, true)
        };
        self.done = true;
        let output = output.map_err(|e| format!("could not wait for camctl: {e}"))?;
        Ok(Run {
            args: self.args.clone(),
            code: output.status.code(),
            signal: output.status.signal(),
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            elapsed: self.started.elapsed(),
            timed_out,
        })
    }
}

impl Drop for Running {
    /// A run a test gave up on is interrupted, so a timed move sends its
    /// stop, and killed if that does not end it.
    fn drop(&mut self) {
        if !self.done {
            // SAFETY: as in `signal`.
            unsafe {
                libc::kill(self.pid, libc::SIGINT);
            }
            let _ = self.finish(Duration::from_secs(5));
        }
    }
}

/// Run camctl with exactly `args`.
pub fn try_run<S: AsRef<str>>(args: &[S]) -> Result<Run, String> {
    start(command(args), args)?.finish(TIMEOUT)
}

/// Run camctl with exactly `args`, failing the test if it cannot start.
pub fn run<S: AsRef<str>>(args: &[S]) -> Run {
    try_run(args).unwrap_or_else(|e| fail(&e))
}

/// Run camctl with exactly `args` and its standard output a terminal (a
/// pseudo-terminal whose other end stays open until camctl exits).
pub fn run_on_terminal<S: AsRef<str>>(args: &[S]) -> Run {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty(3) writes a descriptor into each pointer; the name,
    // termios and window size pointers may be null.
    let rc = unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        fail(&format!(
            "openpty failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: openpty(3) just opened both, and nothing else owns them.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    let mut cmd = command(args);
    cmd.stdout(Stdio::from(slave));
    let run = start(cmd, args)
        .and_then(|mut running| running.finish(TIMEOUT))
        .unwrap_or_else(|e| fail(&e));
    drop(master);
    run
}

/// Whether two readings agree within `tolerance`, both missing counting
/// as agreeing.
pub fn close(a: Option<f64>, b: Option<f64>, tolerance: f64) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= tolerance,
        (None, None) => true,
        _ => false,
    }
}

/// Whether two aims agree within `tolerance` on every axis.
pub fn same_aim(a: &Aim, b: &Aim, tolerance: f64) -> bool {
    close(a.right, b.right, tolerance)
        && close(a.up, b.up, tolerance)
        && close(a.zoom, b.zoom, tolerance)
}

/// The connected camera, found and checked awake, with what it was set
/// to before the test. Dropping it puts the camera back.
#[derive(Debug)]
pub struct Rig {
    /// The `-c` selector every run passes.
    pub selector: String,
    /// The camera it picks.
    pub camera: Listed,
    /// Every connected camera.
    pub cameras: Vec<Listed>,
    /// Every absolute control's value before the test, as `get` prints it.
    before: Vec<(String, String)>,
    /// The `*-move` controls the camera has, to stop before restoring.
    moves: Vec<String>,
}

impl Rig {
    /// Find the camera (`CAMCTL_HW_CAMERA`, or the first Tiny 2 Lite),
    /// check it is awake, and record its controls. Fails fast, saying
    /// what to do, when there is no camera or it is asleep.
    pub fn new() -> Rig {
        let listed = run(&["--json", "list"]);
        listed.expect_code(0);
        let cameras = json::parse_list(&listed.text()).unwrap_or_else(|e| fail(&e));
        let chosen = std::env::var(CAMERA_VAR).ok();
        let (selector, camera) =
            pick::choose(&cameras, chosen.as_deref()).unwrap_or_else(|e| fail(&e));
        let mut rig = Rig {
            selector,
            camera,
            cameras,
            before: Vec::new(),
            moves: Vec::new(),
        };
        let aim = rig.aim();
        match aim.up {
            Some(up) if up > ASLEEP_BELOW => {}
            Some(up) => fail(&format!(
                "the camera is asleep (tilt {up} degrees); open camctl.app's preview so the camera wakes, then run the suite again"
            )),
            None => fail("the camera does not report its tilt, so the suite cannot drive it"),
        }
        let rows = rig.controls();
        rig.moves = rows
            .iter()
            .filter(|r| STOPS.iter().any(|(key, _)| *key == r.key))
            .map(|r| r.key.clone())
            .collect();
        rig.before = restore::readable(&rows);
        rig
    }

    /// `args` after `-c SELECTOR`.
    pub fn args<S: AsRef<str>>(&self, args: &[S]) -> Vec<String> {
        let mut all = vec!["-c".to_owned(), self.selector.clone()];
        all.extend(args.iter().map(|a| a.as_ref().to_owned()));
        all
    }

    /// Run camctl on this camera.
    pub fn camctl<S: AsRef<str>>(&self, args: &[S]) -> Run {
        run(&self.args(args))
    }

    /// Run camctl on this camera, failing unless it exits 0; its output.
    #[track_caller]
    pub fn ok<S: AsRef<str>>(&self, args: &[S]) -> String {
        self.camctl(args).expect_code(0).text()
    }

    /// Start camctl on this camera without waiting for it, with SIGINT
    /// ignored when `ignore_interrupt` (as `trap '' INT` leaves it).
    pub fn spawn<S: AsRef<str>>(&self, args: &[S], ignore_interrupt: bool) -> Running {
        let args = self.args(args);
        let mut cmd = command(&args);
        if ignore_interrupt {
            let ignore = || {
                // SAFETY: SIG_IGN installs no handler; the ignored
                // disposition survives exec, as a shell's trap leaves it.
                unsafe {
                    libc::signal(libc::SIGINT, libc::SIG_IGN);
                }
                Ok(())
            };
            // SAFETY: `ignore` runs in the child between fork and exec, and
            // calls only signal(3), which is async-signal-safe; it touches
            // no memory shared with the parent.
            unsafe {
                cmd.pre_exec(ignore);
            }
        }
        start(cmd, &args).unwrap_or_else(|e| fail(&e))
    }

    /// `camctl --json controls`.
    pub fn controls(&self) -> Vec<ControlRow> {
        self.try_controls().unwrap_or_else(|e| fail(&e))
    }

    fn try_controls(&self) -> Result<Vec<ControlRow>, String> {
        let run = try_run(&self.args(&["--json", "controls"]))?;
        if run.code != Some(0) {
            return Err(run.describe());
        }
        json::parse_controls(&run.text())
    }

    /// `camctl --json get KEY`.
    pub fn get(&self, key: &str) -> ControlRow {
        json::parse_control(&self.ok(&["--json", "get", key])).unwrap_or_else(|e| fail(&e))
    }

    /// The control's range as whole numbers.
    pub fn range(&self, key: &str) -> (i64, i64) {
        let row = self.get(key);
        let number = |v: Option<&String>| -> i64 {
            v.and_then(|t| t.parse().ok())
                .unwrap_or_else(|| fail(&format!("{key} reports no whole-number range: {row:?}")))
        };
        (number(row.min.as_ref()), number(row.max.as_ref()))
    }

    /// One reading of where the camera points.
    pub fn read_aim(&self) -> Result<Aim, String> {
        let run = try_run(&self.args(&["--json", "point"]))?;
        if run.code != Some(0) {
            return Err(run.describe());
        }
        json::parse_aim_json(&run.text())
    }

    /// The camera's own pan and tilt, and its zoom, read once:
    /// `get pan-tilt` and `get zoom`.
    pub fn read_pose(&self) -> Result<(f64, f64, f64), String> {
        let read = |key: &str| -> Result<String, String> {
            let run = try_run(&self.args(&["get", key]))?;
            if run.code != Some(0) {
                return Err(run.describe());
            }
            Ok(run.text())
        };
        let (pan, tilt) = json::parse_pan_tilt(&read("pan-tilt")?)?;
        let zoom = read("zoom")?;
        let zoom = zoom
            .trim()
            .parse()
            .map_err(|_| format!("zoom {zoom:?} is not a number"))?;
        Ok((pan, tilt, zoom))
    }

    /// Where the camera points once it has stopped moving.
    pub fn aim(&self) -> Aim {
        self.try_aim()
            .unwrap_or_else(|e| fail(&format!("waiting for the camera to settle: {e}")))
    }

    fn try_aim(&self) -> Result<Aim, String> {
        settle::settle(
            || self.read_aim(),
            |a, b| same_aim(a, b, 0.0),
            &Policy::position(SETTLE),
            thread::sleep,
        )
    }

    /// Where the camera points once a reading is `wanted` and the camera
    /// has then stopped moving. `what` names the wait in a failure.
    pub fn aim_until(&self, what: &str, wanted: impl Fn(&Aim) -> bool) -> Aim {
        settle::until(
            || self.read_aim(),
            wanted,
            &Policy::position(SETTLE),
            thread::sleep,
        )
        .unwrap_or_else(|e| fail(&format!("waiting for {what}: {e}")));
        self.aim()
    }

    /// Wait for the camera to reach `target` on the axes it gives.
    pub fn aim_at(&self, target: Aim) -> Aim {
        let near = |want: Option<f64>, got: Option<f64>| want.is_none() || close(want, got, NEAR);
        self.aim_until(&format!("the camera to reach {target:?}"), |a| {
            near(target.right, a.right) && near(target.up, a.up) && near(target.zoom, a.zoom)
        })
    }

    /// Wait for the zoom to read `zoom`.
    pub fn zoom_at(&self, zoom: i64) -> Aim {
        #[expect(
            clippy::cast_precision_loss,
            reason = "zoom positions are small whole numbers"
        )]
        let zoom = zoom as f64;
        self.aim_at(Aim {
            right: None,
            up: None,
            zoom: Some(zoom),
        })
    }

    /// Wait until the camera reads differently from `from` by at least a
    /// degree or a zoom unit on any axis, for at most `timeout`. `false`
    /// when it did not.
    pub fn moved_from(&self, from: &Aim, timeout: Duration) -> bool {
        settle::until(
            || self.read_aim(),
            |a| !same_aim(a, from, STILL - 0.01),
            &Policy::position(timeout),
            thread::sleep,
        )
        .is_ok()
    }

    /// Fail unless the camera, once settled, still points where `before`
    /// says. Waits a moment first, so a move that was wrongly started has
    /// begun.
    pub fn assert_still(&self, before: &Aim, what: &str) {
        thread::sleep(Duration::from_millis(300));
        let after = self.aim();
        if !same_aim(before, &after, STILL) {
            fail(&format!(
                "{what} moved the camera from {before:?} to {after:?}"
            ));
        }
    }

    /// Fail unless the camera has stopped: settled, and still there a
    /// second later. The settled position.
    pub fn assert_stopped(&self, what: &str) -> Aim {
        let first = self.aim();
        thread::sleep(Duration::from_secs(1));
        let second = self.aim();
        if !same_aim(&first, &second, STILL) {
            fail(&format!(
                "after {what} the camera kept moving: {first:?}, then {second:?} a second later"
            ));
        }
        second
    }

    /// Centre the camera and zoom out, so small moves have room either
    /// way; where it then points.
    pub fn base_pose(&self) -> Aim {
        let (min, _) = self.range("zoom");
        self.ok(&["point", "0", "0"]);
        self.ok(&["set", "zoom", &min.to_string()]);
        #[expect(
            clippy::cast_precision_loss,
            reason = "zoom positions are small whole numbers"
        )]
        let zoom = min as f64;
        self.aim_at(Aim {
            right: Some(0.0),
            up: Some(0.0),
            zoom: Some(zoom),
        })
    }

    /// Put back what the test changed: stop any move, then write each
    /// control whose value changed, automatic controls first and the pose
    /// last, and wait for the camera to settle. Failures are noted, never
    /// raised: this runs while a failed test unwinds.
    fn restore(&self) -> Result<(), String> {
        for (key, stop) in STOPS {
            if self.moves.iter().any(|m| m == key) {
                let run = try_run(&self.args(&["set", key, stop]))?;
                if run.code != Some(0) {
                    note(&format!("restore: stopping {key}: {}", run.describe()));
                }
            }
        }
        let mut now = restore::readable(&self.try_controls()?);
        for stage in [Stage::Automatic, Stage::Manual, Stage::Pose] {
            let writes = restore::plan(&self.before, &now, stage);
            for (key, value) in &writes {
                let run = try_run(&self.args(&["set", key, value]))?;
                if run.code != Some(0) {
                    note(&format!("restore: {}", run.describe()));
                }
            }
            if stage == Stage::Automatic && !writes.is_empty() {
                // The manual controls may have changed with their owners.
                now = restore::readable(&self.try_controls()?);
            }
        }
        self.try_aim().map(drop)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Err(e) = self.restore() {
            // Printing, not panicking: a panic while unwinding aborts.
            eprintln!("hw-note: could not put the camera back as it was: {e}");
        }
    }
}
