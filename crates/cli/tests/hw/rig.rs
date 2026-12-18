//! Running the real camctl binary against the connected camera, reading
//! where the camera points, and putting it back as each test found it.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::json::{self, Aim, ControlRow, Listed};
use super::pick::{self, CAMERA_VAR};
use super::restore::{self, STOPS, Stage};
use super::settle::{self, Policy, Wall};
use super::snapshot::{self, SNAPSHOT_VAR, Snapshot};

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

/// How soon after camctl exits a move it stopped must have come to rest,
/// four agreeing reads included. A move camctl never stopped runs on to
/// its end stop: about 4 s for a zoom across its range.
const STOP_WINDOW: Duration = Duration::from_millis(1500);

/// How many times a restore tries to read the controls before it gives
/// up on knowing what changed.
const READ_TRIES: usize = 3;

/// The default directory for the snapshot: Cargo's scratch directory for
/// integration tests, or else the workspace's target directory.
const SNAPSHOT_DIR: &str = match option_env!("CARGO_TARGET_TMPDIR") {
    Some(dir) => dir,
    None => concat!(env!("CARGO_MANIFEST_DIR"), "/../../target"),
};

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
    /// Standard output, as bytes: what reached the terminal, for
    /// [`run_on_terminal`].
    pub stdout: Vec<u8>,
    /// Standard error.
    pub stderr: String,
    /// How long it ran.
    pub elapsed: Duration,
    /// When it was seen to exit.
    pub ended: Instant,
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

    /// Fail unless nothing reached standard output.
    #[track_caller]
    pub fn expect_no_stdout(&self) -> &Self {
        if !self.stdout.is_empty() {
            fail(&format!("expected no output; {}", self.describe()));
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

/// A pipe drained on its own thread, so camctl never blocks writing to
/// it: everything it carried.
type Drain = JoinHandle<io::Result<Vec<u8>>>;

fn drain(pipe: Option<impl io::Read + Send + 'static>) -> Option<Drain> {
    pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).map(|_| bytes)
        })
    })
}

fn drained(drain: Option<Drain>) -> Result<Vec<u8>, String> {
    match drain {
        None => Ok(Vec::new()),
        Some(handle) => handle
            .join()
            .map_err(|_| "a camctl output reader panicked".to_owned())?
            .map_err(|e| format!("could not read camctl's output: {e}")),
    }
}

/// A camctl that is still running. It is never waited for but by
/// [`Running::finish`], so until then its pid stays its own: a signal
/// cannot reach another process that reused the pid.
#[derive(Debug)]
pub struct Running {
    args: Vec<String>,
    child: Child,
    started: Instant,
    stdout: Option<Drain>,
    stderr: Option<Drain>,
    done: bool,
}

/// Start `cmd`, whose arguments are `args`.
pub fn start<S: AsRef<str>>(mut cmd: Command, args: &[S]) -> Result<Running, String> {
    let args: Vec<String> = args.iter().map(|a| a.as_ref().to_owned()).collect();
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start {BIN}: {e}"))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    Ok(Running {
        args,
        child,
        started,
        stdout,
        stderr,
        done: false,
    })
}

impl Running {
    /// Send `signal` unless camctl has exited: whether it was sent.
    fn send(&mut self, signal: libc::c_int) -> io::Result<bool> {
        if self.child.try_wait()?.is_some() {
            return Ok(false);
        }
        let pid = libc::pid_t::try_from(self.child.id())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        // SAFETY: kill(2) takes no pointers and only sends a signal. The
        // child has not been reaped (try_wait just found it running, and
        // only this Running waits for it), so the pid is still camctl's,
        // at worst a zombie that the signal cannot harm.
        let rc = unsafe { libc::kill(pid, signal) };
        if rc == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        Err(err)
    }

    /// Send it `signal`: `false` when it has already exited, as camctl may
    /// have between two quick signals.
    pub fn signal(&mut self, signal: libc::c_int) -> bool {
        self.send(signal).unwrap_or_else(|err| {
            fail(&format!(
                "could not signal camctl {}: {err}",
                self.args.join(" ")
            ))
        })
    }

    /// Wait for it to exit, killing it after `timeout`.
    pub fn finish(&mut self, timeout: Duration) -> Result<Run, String> {
        let deadline = Instant::now() + timeout;
        let waited = |e: io::Error| format!("could not wait for camctl: {e}");
        let (status, timed_out) = loop {
            if let Some(status) = self.child.try_wait().map_err(waited)? {
                break (status, false);
            }
            if Instant::now() >= deadline {
                // It may exit between the check and the kill; either way
                // the wait below reaps it.
                if let Err(e) = self.child.kill() {
                    eprintln!("hw-note: killing camctl {}: {e}", self.args.join(" "));
                }
                break (self.child.wait().map_err(waited)?, true);
            }
            thread::sleep(Duration::from_millis(5));
        };
        let ended = Instant::now();
        self.done = true;
        Ok(Run {
            args: self.args.clone(),
            code: status.code(),
            signal: status.signal(),
            stdout: drained(self.stdout.take())?,
            stderr: String::from_utf8_lossy(&drained(self.stderr.take())?).into_owned(),
            elapsed: ended - self.started,
            ended,
            timed_out,
        })
    }
}

impl Drop for Running {
    /// A run a test gave up on is terminated, so a timed move sends its
    /// stop (SIGTERM, which a run started with SIGINT ignored still
    /// takes), and killed if that does not end it.
    fn drop(&mut self) {
        if !self.done {
            if let Err(e) = self.send(libc::SIGTERM) {
                eprintln!("hw-note: terminating camctl {}: {e}", self.args.join(" "));
            }
            if let Err(e) = self.finish(Duration::from_secs(5)) {
                eprintln!("hw-note: {e}");
            }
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

/// Mark `fd` close-on-exec, so no other test's camctl inherits it.
fn close_on_exec(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: fcntl(2) with F_SETFD takes an integer flag, no pointers,
    // and `fd` is open for as long as the borrow lasts.
    let rc = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Run camctl with exactly `args` and its standard output a terminal (a
/// pseudo-terminal whose other end is read throughout). The run's
/// `stdout` is what reached the terminal.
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
        fail(&format!("openpty failed: {}", io::Error::last_os_error()));
    }
    // SAFETY: openpty(3) just opened both, and nothing else owns them.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // openpty has no close-on-exec flag, so a camctl another test starts
    // in this instant could still inherit them; marking them at once
    // keeps that window as small as it can be.
    for fd in [&master, &slave] {
        close_on_exec(fd).unwrap_or_else(|e| fail(&format!("FD_CLOEXEC on the terminal: {e}")));
    }
    // Read the terminal as camctl writes, so it can never block on a full
    // terminal and look like a timeout.
    let (tx, rx) = mpsc::channel();
    let mut reader = File::from(master);
    thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        loop {
            match reader.read(&mut buf) {
                // EOF, or (on Linux) EIO once the last terminal end closes.
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut cmd = command(args);
    // The child's copy becomes its stdout; the parent's closes with `cmd`.
    cmd.stdout(Stdio::from(slave));
    let mut run = start(cmd, args)
        .and_then(|mut running| running.finish(TIMEOUT))
        .unwrap_or_else(|e| fail(&e));
    // Collect what reached the terminal, waiting briefly for the reader
    // to see the end rather than forever (another process may hold the
    // terminal open).
    while let Ok(bytes) = rx.recv_timeout(Duration::from_millis(500)) {
        run.stdout.extend(bytes);
    }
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

/// `args` after `-c SELECTOR`.
fn on<S: AsRef<str>>(selector: &str, args: &[S]) -> Vec<String> {
    let mut all = vec!["-c".to_owned(), selector.to_owned()];
    all.extend(args.iter().map(|a| a.as_ref().to_owned()));
    all
}

/// `camctl -c SELECTOR ARGS` when it exits 0, its output.
fn ok_on<S: AsRef<str>>(selector: &str, args: &[S]) -> Result<Run, String> {
    let run = try_run(&on(selector, args))?;
    if run.code != Some(0) {
        return Err(run.describe());
    }
    Ok(run)
}

fn controls_on(selector: &str) -> Result<Vec<ControlRow>, String> {
    json::parse_controls(&ok_on(selector, &["--json", "controls"])?.text())
}

fn aim_on(selector: &str) -> Result<Aim, String> {
    json::parse_aim_json(&ok_on(selector, &["--json", "point"])?.text())
}

/// Where the camera points once it has stopped moving, waiting at most
/// `timeout`.
fn settled_on(selector: &str, timeout: Duration) -> Result<Aim, String> {
    settle::settle(
        || aim_on(selector),
        |a, b| same_aim(a, b, 0.0),
        &Policy::position(timeout),
        &mut Wall::start(),
    )
}

/// The readable controls, tried a few times over a transient failure.
fn readable_on(selector: &str) -> Result<Vec<(String, String)>, String> {
    settle::retry(
        READ_TRIES,
        Duration::from_millis(500),
        || controls_on(selector),
        &mut Wall::start(),
    )
    .map(|rows| restore::readable(&rows))
}

fn asleep(aim: &Aim) -> bool {
    aim.up.is_some_and(|up| up <= ASLEEP_BELOW)
}

/// Put the camera back as `snap` found it: stop any move and let the
/// camera come to rest, wake it if it fell asleep, write each control
/// whose value changed (automatic controls first and the pose last), and
/// wait for the pose to come back. A failed write is noted and the rest
/// go on. Fails, saying how, when the camera does not end up pointing and
/// zoomed as it was.
pub fn put_back(snap: &Snapshot) -> Result<(), String> {
    let sel = snap.selector.as_str();
    let set = |key: &str, value: &str| match try_run(&on(sel, &["set", key, value])) {
        Ok(run) if run.code == Some(0) => {}
        Ok(run) => note(&format!("restore: {}", run.describe())),
        Err(e) => note(&format!("restore: set {key} {value}: {e}")),
    };
    for (key, stop) in STOPS {
        if snap.moves.iter().any(|m| m == key) {
            set(key, stop);
        }
    }
    // Let the camera finish whatever it was doing, so what is read below
    // is where it stays, not a point on its way to where a failed test
    // sent it.
    match settled_on(sel, SETTLE) {
        Ok(aim) if asleep(&aim) => {
            // It ignores the pose while asleep.
            if let Err(e) = ok_on(sel, &["wake"]) {
                note(&format!("restore: waking the camera: {e}"));
            }
            if let Err(e) = settled_on(sel, SETTLE) {
                note(&format!("restore: after waking: {e}"));
            }
        }
        Ok(_) => {}
        Err(e) => note(&format!("restore: the camera did not come to rest: {e}")),
    }
    let mut now = readable_on(sel).unwrap_or_else(|e| {
        note(&format!(
            "restore: reading the controls: {e}; writing every one"
        ));
        Vec::new()
    });
    for stage in [Stage::Automatic, Stage::Manual, Stage::Pose] {
        let writes = restore::plan(&snap.controls, &now, stage);
        for (key, value) in &writes {
            set(key, value);
        }
        if stage == Stage::Automatic && !writes.is_empty() {
            // The manual controls may have changed with their owners.
            now = readable_on(sel).unwrap_or_else(|e| {
                note(&format!(
                    "restore: reading the controls: {e}; writing every one"
                ));
                restore::assumed_after_automatic(&snap.controls)
            });
        }
    }
    check_back(snap)
}

/// Whether the camera points and zooms as `snap` found it, once it gets
/// there and stops.
fn check_back(snap: &Snapshot) -> Result<(), String> {
    let sel = snap.selector.as_str();
    let mut off = Vec::new();
    let reached = settle::until(
        || aim_on(sel),
        |a| same_aim(a, &snap.aim, NEAR),
        &Policy::position(SETTLE),
        &mut Wall::start(),
    );
    let mut last = None;
    match reached.and_then(|_| settled_on(sel, SETTLE)) {
        Ok(aim) => {
            if !same_aim(&aim, &snap.aim, NEAR) {
                off.push(format!("it points at {aim:?}, not {:?}", snap.aim));
            }
            last = Some(aim);
        }
        Err(e) => off.push(format!("it did not return to {:?}: {e}", snap.aim)),
    }
    match readable_on(sel) {
        Ok(now) => {
            off.extend(restore::pose_off(&snap.controls, &now, NEAR));
            let left: Vec<_> = [Stage::Automatic, Stage::Manual]
                .into_iter()
                .flat_map(|stage| restore::plan(&snap.controls, &now, stage))
                .collect();
            if !left.is_empty() {
                note(&format!("restore: still not as before: {left:?}"));
            }
        }
        Err(e) => off.push(format!("its controls could not be read to check: {e}")),
    }
    if off.is_empty() {
        return Ok(());
    }
    let mut why = off.join("; ");
    if last.as_ref().is_some_and(asleep) {
        why.push_str(
            "; the camera is asleep, so open camctl.app's preview and replay the snapshot",
        );
    }
    Err(why)
}

/// Where the snapshot lives: `CAMCTL_HW_SNAPSHOT`, or a file in the
/// target directory.
pub fn snapshot_path() -> PathBuf {
    snapshot::path(std::env::var_os(SNAPSHOT_VAR), Path::new(SNAPSHOT_DIR))
}

/// Write `snap` to `path` whole: a run killed while writing leaves the
/// last snapshot, never half of one.
fn save(snap: &Snapshot, path: &Path) -> Result<(), String> {
    let failed = |e: io::Error| format!("could not write the snapshot {}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    std::fs::write(&partial, snap.to_json()).map_err(failed)?;
    std::fs::rename(&partial, path).map_err(failed)
}

fn load(path: &Path) -> Result<Option<Snapshot>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Snapshot::from_json(&text)
            .map(Some)
            .map_err(|e| format!("the snapshot {} is damaged: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "could not read the snapshot {}: {e}",
            path.display()
        )),
    }
}

fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "could not delete the snapshot {}: {e}",
            path.display()
        )),
    }
}

/// Put the camera back from a snapshot a killed run left, and delete it:
/// whether there was one. Fails, keeping the snapshot for another try,
/// when the camera does not come back.
pub fn replay_snapshot() -> Result<bool, String> {
    let path = snapshot_path();
    let Some(snap) = load(&path)? else {
        return Ok(false);
    };
    put_back(&snap).map_err(|e| {
        format!(
            "could not put the camera back from the snapshot {}: {e}. It is kept for the next run; delete it to start afresh",
            path.display()
        )
    })?;
    remove(&path)?;
    Ok(true)
}

/// The connected camera, found and checked awake, with what it was set
/// to before the test, also kept on disk until it is put back. Dropping
/// it puts the camera back, failing the test when that does not work.
#[derive(Debug)]
pub struct Rig {
    /// The `-c` selector every run passes.
    pub selector: String,
    /// The camera it picks.
    pub camera: Listed,
    /// Every connected camera.
    pub cameras: Vec<Listed>,
    /// What to put back.
    snapshot: Snapshot,
    /// Where the snapshot is kept.
    path: PathBuf,
}

impl Rig {
    /// Find the camera (`CAMCTL_HW_CAMERA`, or the first Tiny 2 Lite),
    /// replay any snapshot a killed run left, check the camera is awake,
    /// and record its controls, on disk before anything changes. Fails
    /// fast, saying what to do, when there is no camera or it is asleep.
    pub fn new() -> Rig {
        let listed = run(&["--json", "list"]);
        listed.expect_code(0);
        let cameras = json::parse_list(&listed.text()).unwrap_or_else(|e| fail(&e));
        let chosen = std::env::var(CAMERA_VAR).ok();
        let (selector, camera) =
            pick::choose(&cameras, chosen.as_deref()).unwrap_or_else(|e| fail(&e));
        if replay_snapshot().unwrap_or_else(|e| fail(&e)) {
            note("put the camera back from the snapshot an interrupted run left");
        }
        let aim = settled_on(&selector, SETTLE)
            .unwrap_or_else(|e| fail(&format!("waiting for the camera to settle: {e}")));
        match aim.up {
            Some(up) if up > ASLEEP_BELOW => {}
            Some(up) => fail(&format!(
                "the camera is asleep (tilt {up} degrees); open camctl.app's preview so the camera wakes, then run the suite again"
            )),
            None => fail("the camera does not report its tilt, so the suite cannot drive it"),
        }
        let rows = controls_on(&selector).unwrap_or_else(|e| fail(&e));
        let snapshot = Snapshot {
            selector: selector.clone(),
            moves: rows
                .iter()
                .filter(|r| STOPS.iter().any(|(key, _)| *key == r.key))
                .map(|r| r.key.clone())
                .collect(),
            controls: restore::readable(&rows),
            aim,
        };
        let path = snapshot_path();
        save(&snapshot, &path).unwrap_or_else(|e| fail(&e));
        Rig {
            selector,
            camera,
            cameras,
            snapshot,
            path,
        }
    }

    /// `args` after `-c SELECTOR`.
    pub fn args<S: AsRef<str>>(&self, args: &[S]) -> Vec<String> {
        on(&self.selector, args)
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
        controls_on(&self.selector).unwrap_or_else(|e| fail(&e))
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

    /// The ranges of the camera's own pan, tilt and zoom.
    pub fn pose_ranges(&self) -> [(f64, f64); 3] {
        let row = self.get("pan-tilt");
        let end = |v: Option<&String>| {
            v.ok_or_else(|| "no range".to_owned())
                .and_then(|t| json::parse_pan_tilt(t))
                .unwrap_or_else(|e| fail(&format!("pan-tilt range: {e}: {row:?}")))
        };
        let (lo, hi) = (end(row.min.as_ref()), end(row.max.as_ref()));
        let (zmin, zmax) = self.range("zoom");
        #[expect(
            clippy::cast_precision_loss,
            reason = "zoom positions are small whole numbers"
        )]
        let zoom = (zmin as f64, zmax as f64);
        [(lo.0, hi.0), (lo.1, hi.1), zoom]
    }

    /// One reading of where the camera points.
    pub fn read_aim(&self) -> Result<Aim, String> {
        aim_on(&self.selector)
    }

    /// The camera's own pan and tilt, and its zoom, read once:
    /// `get pan-tilt` and `get zoom`.
    pub fn read_pose(&self) -> Result<(f64, f64, f64), String> {
        let read = |key: &str| ok_on(&self.selector, &["get", key]).map(|run| run.text());
        let (pan, tilt) = json::parse_pan_tilt(&read("pan-tilt")?)?;
        let zoom = read("zoom")?;
        let zoom = zoom
            .trim()
            .parse()
            .map_err(|_| format!("zoom {zoom:?} is not a number"))?;
        Ok((pan, tilt, zoom))
    }

    /// [`Rig::read_pose`], failing the test when it cannot be read.
    pub fn pose(&self) -> (f64, f64, f64) {
        self.read_pose().unwrap_or_else(|e| fail(&e))
    }

    /// Where the camera points once it has stopped moving.
    pub fn aim(&self) -> Aim {
        settled_on(&self.selector, SETTLE)
            .unwrap_or_else(|e| fail(&format!("waiting for the camera to settle: {e}")))
    }

    /// Where the camera points once a reading is `wanted` and the camera
    /// has then stopped moving. `what` names the wait in a failure.
    pub fn aim_until(&self, what: &str, wanted: impl Fn(&Aim) -> bool) -> Aim {
        settle::until(
            || self.read_aim(),
            wanted,
            &Policy::position(SETTLE),
            &mut Wall::start(),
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
            &mut Wall::start(),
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

    /// Fail unless `run`, a move from the pose `from`, was stopped: the
    /// camera came to rest within [`STOP_WINDOW`] of camctl exiting, is
    /// still there a second later, and no axis ran to the end it was
    /// heading for (where a move nobody stopped ends up). The settled
    /// position.
    pub fn assert_stopped(&self, what: &str, run: &Run, from: (f64, f64, f64)) -> Aim {
        let first = settle::settle(
            || self.read_aim(),
            |a, b| same_aim(a, b, 0.0),
            &Policy::position(STOP_WINDOW),
            &mut Wall::since(run.ended),
        )
        .unwrap_or_else(|e| {
            fail(&format!(
                "after {what} the camera did not stop within {} ms of camctl exiting: {e}",
                STOP_WINDOW.as_millis()
            ))
        });
        thread::sleep(Duration::from_secs(1));
        let second = self.aim();
        if !same_aim(&first, &second, STILL) {
            fail(&format!(
                "after {what} the camera kept moving: {first:?}, then {second:?} a second later"
            ));
        }
        let to = self.pose();
        let ends = settle::ran_to_limit(from, to, self.pose_ranges(), STILL);
        if !ends.is_empty() {
            fail(&format!(
                "after {what} the {} ran from {from:?} to the end of its range at {to:?}, so the move was never stopped",
                ends.join(" and ")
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
}

impl Drop for Rig {
    /// Put the camera back. When that fails the test fails with how,
    /// unless it is already failing: a panic while unwinding aborts, so
    /// then the failure is printed.
    fn drop(&mut self) {
        let outcome = put_back(&self.snapshot)
            .map_err(|e| {
                format!(
                    "could not put the camera back as it was: {e}. The snapshot {} is kept; replay it with `cargo test -p camctl-cli --test hardware -- --ignored --exact restore_from_snapshot`",
                    self.path.display()
                )
            })
            .and_then(|()| remove(&self.path));
        if let Err(e) = outcome {
            if thread::panicking() {
                eprintln!("hw-note: {e}");
            } else {
                fail(&e);
            }
        }
    }
}
