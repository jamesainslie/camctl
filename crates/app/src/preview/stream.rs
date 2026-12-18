//! The capture session: opening it off the UI thread, starting and
//! stopping it as the window comes and goes, watching it for stalls, and
//! rebuilding one that is stuck.
//!
//! AVFoundation's device setup can take a while (and, with a misbehaving
//! camera, hang), so the cameras are listed on a background thread, and
//! sessions open on their own capture queue through
//! [`Session::open_unique_id`] and arrive back on the main thread, where
//! they become a [`Session`]. The open's handle is held while it is in
//! flight and dropped, cancelling it, when the preview closes or opens
//! another session, so an abandoned open does not go on to set the
//! camera's format. A session's `Drop` waits for its capture queue, so one
//! is only ever dropped here once that queue is known to be idle: after
//! `when_idle` fired, or just after it opened.

use std::time::Duration;

use camctl_capture::policy::Want;
use camctl_capture::{CaptureError, Frame, OpenHandle, Opened, Session};
use camctl_core::identity::UsbIdentity;
use futures::channel::mpsc::UnboundedSender;
use futures::channel::oneshot;
use futures::future::{Either, select};
use gpui_kit::{Context, Task};
use objc2::MainThreadMarker;

use super::{Preview, PreviewEvent, Status, trace};
use crate::cameras::Camera;

/// A stream that delivers no frame for this long, at its start or later,
/// is restarted.
const STALL_AFTER: Duration = Duration::from_secs(4);
/// Restarts before giving up: a quick stop and start, then rebuilds.
pub(super) const MAX_RESTARTS: u32 = 3;
/// How long a rebuild waits for the old session to finish stopping.
const IDLE_WITHIN: Duration = Duration::from_secs(5);
/// How long a session may take to open before the open is given up. A
/// camera waking from its own sleep can take a few seconds; one that
/// takes longer is most likely wedged.
const OPEN_WITHIN: Duration = Duration::from_secs(10);
/// The format to ask the camera for.
const WANT: Want = Want {
    width: 960,
    height: 540,
    max_width: 1920,
};

/// Where the capture session is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamPhase {
    /// No session, or one that is not streaming.
    Stopped,
    /// A session is being opened on its capture queue. `streaming` is
    /// whether it is to stream once it arrives, as far as the stream
    /// knows: no pause has come in meanwhile.
    Opening { streaming: bool },
    /// Streaming, or starting to.
    Running,
    /// A stuck session was stopped and is being waited for, to be
    /// replaced. `streaming` is whether it still counts as streaming: no
    /// pause has come in meanwhile.
    Rebuilding { streaming: bool },
    /// Shut down for another camera: nothing may start the camera again.
    /// `awaiting_open` while a session asked for before the shutdown has
    /// yet to arrive.
    Closing { awaiting_open: bool },
}

/// What a liveness check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stall {
    /// Frames arrived since the last check.
    Flowing,
    /// No frames: stop and start the session (`restart` of
    /// [`MAX_RESTARTS`]).
    Restart { restart: u32 },
    /// Still no frames after that: replace the session.
    Rebuild { restart: u32 },
    /// No frames after every restart: stop and say so.
    GiveUp,
}

/// Frames delivered at the last liveness check, and the restarts tried
/// for the current stall.
#[derive(Debug, Default)]
pub(super) struct Watch {
    delivered: u64,
    restarts: u32,
}

impl Watch {
    /// Start watching a stream that has delivered `delivered` frames so
    /// far. Restarts for a stall under way carry on.
    pub(super) fn arm(&mut self, delivered: u64) {
        self.delivered = delivered;
    }

    /// A pause interrupted the stall: its restarts start afresh.
    pub(super) fn forget_restarts(&mut self) {
        self.restarts = 0;
    }

    /// Check a stream that has now delivered `delivered` frames.
    pub(super) fn check(&mut self, delivered: u64) -> Stall {
        if delivered > self.delivered {
            self.delivered = delivered;
            self.restarts = 0;
            return Stall::Flowing;
        }
        if self.restarts >= MAX_RESTARTS {
            self.restarts = 0;
            return Stall::GiveUp;
        }
        self.restarts += 1;
        if self.restarts == 1 {
            Stall::Restart {
                restart: self.restarts,
            }
        } else {
            Stall::Rebuild {
                restart: self.restarts,
            }
        }
    }
}

/// Which camera to open a session for, by unique ID. Either way it is
/// looked up afresh on the capture queue, so the device never has to
/// cross from the thread that listed it.
enum Source {
    /// The camera just picked: the first open.
    Picked(String),
    /// The same camera again (it may have reconnected).
    Again(String),
}

/// The capture side of a preview.
pub(super) struct Stream {
    pub(super) phase: StreamPhase,
    pub(super) session: Option<Session>,
    /// The camera picked, kept so a stuck session can be rebuilt.
    pub(super) camera: Option<Camera>,
    /// Lists the connected cameras off the UI thread, to pick one from.
    pub(super) picking: Option<Task<()>>,
    /// The camera to open, by unique ID, when it is connected.
    preferred: Option<String>,
    /// The frame on screen.
    pub(super) frame: Option<Frame>,
    /// Whether the picture on screen is mirrored: set from the session
    /// each shown frame came from, so input follows what the user sees.
    pub(super) mirrored: bool,
    /// Poked by the capture queue when a frame is waiting.
    wake: UnboundedSender<()>,
    watch: Watch,
    /// The liveness timer, while streaming.
    watchdog: Option<Task<()>>,
    /// The open in flight: dropping it cancels the open.
    open: Option<OpenHandle>,
    /// Waits for a session opening on its capture queue.
    opening: Option<Task<()>>,
    /// Waits for a stuck session to stop before replacing it.
    rebuild: Option<Task<()>>,
    /// Shut down while a session was opening: these fire once it has
    /// arrived and been released.
    closed: Vec<oneshot::Sender<()>>,
    /// The cameras were followed while a session was on its way, and the
    /// preview kept only because it counted as working: should that open
    /// fail, they are to be followed again.
    pub(super) follow_if_open_fails: bool,
}

impl Stream {
    /// No session yet. `wake` is poked from the capture queue whenever a
    /// frame is waiting to be taken.
    pub(super) fn new(preferred: Option<String>, wake: UnboundedSender<()>) -> Self {
        Stream {
            phase: StreamPhase::Stopped,
            session: None,
            camera: None,
            picking: None,
            preferred,
            frame: None,
            mirrored: false,
            wake,
            watch: Watch::default(),
            watchdog: None,
            open: None,
            opening: None,
            rebuild: None,
            closed: Vec::new(),
            follow_if_open_fails: false,
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.phase == StreamPhase::Running
    }

    pub(super) fn is_closing(&self) -> bool {
        matches!(self.phase, StreamPhase::Closing { .. })
    }

    /// Whether a session is on its way.
    pub(super) fn is_opening(&self) -> bool {
        matches!(self.phase, StreamPhase::Opening { .. })
    }

    /// Whether there is a capture session, or one on its way.
    pub(super) fn has_camera(&self) -> bool {
        self.session.is_some() || self.is_opening()
    }

    /// Start a stopped session. Returns whether it started: not without a
    /// session, while one is opening or being rebuilt (the rebuild starts
    /// the new one itself), or once closing.
    pub(super) fn start(&mut self) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        if self.phase != StreamPhase::Stopped {
            return false;
        }
        session.start_fresh();
        self.phase = StreamPhase::Running;
        true
    }

    /// Stop streaming: the camera light goes off and the watchdog stops.
    /// Returns whether it was streaming, or about to: a session being
    /// rebuilt or opened that no pause had stopped yet.
    pub(super) fn stop(&mut self) -> bool {
        match self.phase {
            StreamPhase::Running => {
                let Some(session) = &self.session else {
                    return false;
                };
                session.stop();
                self.phase = StreamPhase::Stopped;
            }
            // Already stopped by the rebuild.
            StreamPhase::Rebuilding { streaming: true } => {
                self.phase = StreamPhase::Rebuilding { streaming: false };
            }
            // The open goes on; the session arrives stopped and stays so.
            StreamPhase::Opening { streaming: true } => {
                self.phase = StreamPhase::Opening { streaming: false };
            }
            _ => return false,
        }
        self.watchdog = None;
        // A stall interrupted by a pause starts its restarts afresh.
        self.watch.forget_restarts();
        // Don't show a stale picture when the window comes back.
        self.frame = None;
        true
    }

    /// Undo a pause that came in while a session was being rebuilt or
    /// opened, so it streams once it arrives. Returns whether there was
    /// such a pause.
    pub(super) fn unpause(&mut self) -> bool {
        match self.phase {
            StreamPhase::Rebuilding { streaming: false } => {
                self.phase = StreamPhase::Rebuilding { streaming: true };
            }
            StreamPhase::Opening { streaming: false } => {
                self.phase = StreamPhase::Opening { streaming: true };
            }
            _ => return false,
        }
        true
    }

    /// An open took too long: cancel it, so nothing counts on a session
    /// that may never come. Returns whether there was an open to give up.
    /// One asked for before the stream closed is waited for all the same,
    /// so the senders `close` keeps still fire once it is back.
    pub(super) fn give_up_open(&mut self) -> bool {
        if !self.is_opening() {
            return false;
        }
        // Dropping the handle cancels the open: should it ever finish, it
        // reports cancelled and leaves the camera's format alone.
        self.open = None;
        self.phase = StreamPhase::Stopped;
        true
    }

    /// Stop for good. `stopped` fires once the capture queue is idle, so
    /// the preview can then be dropped without blocking.
    pub(super) fn close(&mut self, stopped: oneshot::Sender<()>) {
        let awaiting_open = matches!(
            self.phase,
            StreamPhase::Opening { .. }
                | StreamPhase::Closing {
                    awaiting_open: true
                }
        );
        self.phase = StreamPhase::Closing { awaiting_open };
        // A camera still being picked is never opened.
        self.picking = None;
        self.watchdog = None;
        self.frame = None;
        if let Some(session) = &self.session {
            session.stop();
            session.when_idle(move || {
                let _ = stopped.send(());
            });
        } else if awaiting_open {
            // Cancel the open: it skips what it has not started and
            // reports back, and `stopped` fires once it has.
            self.open = None;
            self.closed.push(stopped);
        } else {
            let _ = stopped.send(());
        }
    }
}

impl Preview {
    /// List the connected cameras off the UI thread, then pick the one
    /// to show and open a session for it.
    pub(super) fn open_camera(&mut self, cx: &mut Context<Self>) {
        if self.stream.is_closing() {
            return;
        }
        trace("open_camera");
        let cameras = crate::cameras::list(cx.background_executor());
        self.stream.picking = Some(cx.spawn(async move |this, cx| {
            let cameras = cameras.await;
            let _ = this.update(cx, |this, cx| this.pick_camera(&cameras, cx));
        }));
    }

    /// Pick the camera to show of `cameras`, the ones connected now, and
    /// open a session for it.
    fn pick_camera(&mut self, cameras: &[Camera], cx: &mut Context<Self>) {
        // A task may drop its own handle; it finishes this step.
        self.stream.picking = None;
        // Shut down meanwhile: nothing may open the camera now.
        if self.stream.is_closing() {
            return;
        }
        let ids: Vec<&str> = cameras.iter().map(|c| c.unique_id.as_str()).collect();
        let Some(camera) =
            camctl_core::selection::pick_camera(&ids, self.stream.preferred.as_deref())
                .and_then(|i| cameras.get(i))
        else {
            self.set_status(Status::NoCamera, cx);
            cx.notify();
            return;
        };
        self.device_name = camera.name.clone().into();
        trace(&format!("camera {} [{}]", camera.name, camera.unique_id));
        self.stream.camera = Some(camera.clone());
        // The menu checks the camera from here on, as it did while the
        // camera was picked as the preview opened.
        cx.emit(PreviewEvent::Camera(camera.unique_id.clone().into()));
        self.open_session(Source::Picked(camera.unique_id.clone()), true, cx);
        cx.notify();
    }

    /// Open a session off the UI thread; it arrives in `session_opened`.
    /// Replacing the handle and the task cancels an open still in flight
    /// and drops whatever it delivers, which is safe anywhere: a session
    /// that has just opened never started. `streaming` is false when a
    /// pause already stands (a rebuild interrupted by one, say).
    ///
    /// An open that has not arrived within `OPEN_WITHIN` is given up
    /// (see `open_overdue`).
    fn open_session(&mut self, source: Source, streaming: bool, cx: &mut Context<Self>) {
        let first = matches!(source, Source::Picked(_));
        let wake = self.stream.wake.clone();
        let wake = move || {
            let _ = wake.unbounded_send(());
        };
        let (tx, rx) = oneshot::channel::<Result<Opened, CaptureError>>();
        let done = move |opened| {
            let _ = tx.send(opened);
        };
        let (Source::Picked(unique_id) | Source::Again(unique_id)) = source;
        self.stream.open = Some(Session::open_unique_id(unique_id, WANT, wake, done));
        self.stream.phase = StreamPhase::Opening { streaming };
        self.stream.opening = Some(cx.spawn(async move |this, cx| {
            let timeout = cx.background_executor().timer(OPEN_WITHIN);
            let opened = match select(rx, Box::pin(timeout)).await {
                Either::Left((Ok(opened), _)) => opened,
                Either::Left((Err(_), _)) => return,
                Either::Right(((), rx)) => {
                    let wait = this.update(cx, Preview::open_overdue).unwrap_or(false);
                    if !wait {
                        return;
                    }
                    // Closed meanwhile: wait for the late session, which
                    // is cancelled, so the closed senders fire.
                    let Ok(opened) = rx.await else {
                        return;
                    };
                    opened
                }
            };
            let _ = this.update(cx, |this, cx| this.session_opened(opened, first, cx));
        }));
    }

    /// An open has not arrived within `OPEN_WITHIN`: give it up and say
    /// so, unless the preview closed meanwhile, which waits for it all the
    /// same. Returns whether to keep waiting.
    fn open_overdue(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.stream.give_up_open() {
            return self.stream.is_closing();
        }
        trace(&format!(
            "the camera did not open within {}s; giving up",
            OPEN_WITHIN.as_secs()
        ));
        self.stream.frame = None;
        self.set_status(
            Status::Failed(
                "The camera did not open. Unplug it and plug it back in, or choose Reconnect Camera in the menu."
                    .into(),
            ),
            cx,
        );
        self.open_failed(cx);
        cx.notify();
        false
    }

    /// An open failed or was given up, so the preview no longer counts as
    /// having a camera: tell the menu bar, and whether a follow of the
    /// cameras kept the preview only because the open was under way.
    fn open_failed(&mut self, cx: &mut Context<Self>) {
        let follow = std::mem::take(&mut self.stream.follow_if_open_fails);
        cx.emit(PreviewEvent::OpenFailed { follow });
    }

    /// A session asked for by `open_session` arrived, or failed to.
    /// `first` for the camera just picked, as opposed to a rebuild.
    fn session_opened(
        &mut self,
        opened: Result<Opened, CaptureError>,
        first: bool,
        cx: &mut Context<Self>,
    ) {
        self.stream.open = None;
        if self.stream.is_closing() {
            // Closed meanwhile, which cancelled the open. A session that
            // opened all the same never started, so dropping it here does
            // not block.
            drop(opened);
            self.stream.phase = StreamPhase::Closing {
                awaiting_open: false,
            };
            for stopped in self.stream.closed.drain(..) {
                let _ = stopped.send(());
            }
            return;
        }
        self.stream.phase = StreamPhase::Stopped;
        match opened {
            Ok(Opened {
                pending, format, ..
            }) => {
                // GPUI runs entity updates on the main thread, where a
                // session belongs, so this always succeeds.
                let Some(main_thread) = MainThreadMarker::new() else {
                    trace("a capture session arrived off the main thread; dropped");
                    return;
                };
                let session = pending.into_session(main_thread);
                // Working: a follow that kept the preview was right.
                self.stream.follow_if_open_fails = false;
                match format {
                    Ok(Some(c)) => trace(&format!(
                        "streaming {:?} {}x{}",
                        c.encoding, c.width, c.height
                    )),
                    Ok(None) => trace("keeping the current format"),
                    Err(e) => trace(&format!("format not set: {e}")),
                }
                if !session.is_mirrored() {
                    trace("this camera cannot mirror; showing the lens's view");
                }
                self.stream.camera = Some(Camera::from(session.device()));
                self.stream.session = Some(session);
                self.set_status(Status::Starting, cx);
                // Start only if the window is up and the user is here.
                self.refresh_streaming(cx);
                if !self.stream.is_running() {
                    self.set_status(Status::Paused(self.pause_reason()), cx);
                }
                if first {
                    self.camera_opened(cx);
                }
            }
            // Cannot happen: a closed open is handled above, and a
            // replaced one's task, which would deliver here, is gone.
            Err(CaptureError::Cancelled) => trace("camera open cancelled"),
            Err(CaptureError::NotConnected) => {
                trace("camera no longer connected");
                self.stream.frame = None;
                self.set_status(Status::NoCamera, cx);
                self.open_failed(cx);
            }
            Err(e) => {
                trace(&format!("capture session failed: {e}"));
                self.stream.frame = None;
                self.set_status(Status::Failed(e.to_string().into()), cx);
                self.open_failed(cx);
            }
        }
        cx.notify();
    }

    /// The camera picked first is showing: tell the menu bar, and take
    /// over its controls if it is a USB camera.
    fn camera_opened(&mut self, cx: &mut Context<Self>) {
        let Some(camera) = &self.stream.camera else {
            return;
        };
        let unique_id = camera.unique_id.clone();
        let identity = UsbIdentity::from_unique_id(&unique_id);
        cx.emit(PreviewEvent::Camera(unique_id.clone().into()));
        self.link.identity = identity;
        if identity.is_some() {
            self.keeper.recall(crate::prefs::pose(&unique_id));
            trace("open_controls");
            self.open_controls(cx);
        }
        trace("camera open");
    }

    /// While streaming, check that frames keep arriving; on a stall,
    /// restart, then rebuild, then give up and say so. Returns whether to
    /// keep watching.
    fn check_liveness(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.stream.is_running() {
            return false;
        }
        let Some(delivered) = self.stream.session.as_ref().map(Session::frames_delivered) else {
            return false;
        };
        match self.stream.watch.check(delivered) {
            Stall::Flowing => true,
            Stall::GiveUp => {
                trace("no frames after restarting; giving up");
                // Stop, so the camera light goes off; the next resume
                // (showing the window again, say) tries afresh.
                if let Some(session) = &self.stream.session {
                    session.stop();
                }
                self.stream.phase = StreamPhase::Stopped;
                self.stream.frame = None;
                self.set_status(
                    Status::Failed(
                        "The camera sends no video. Unplug it and plug it back in, or quit the app using it."
                            .into(),
                    ),
                    cx,
                );
                cx.notify();
                false
            }
            Stall::Restart { restart } => {
                trace(&format!(
                    "no frames for {}s; restart {restart} of {MAX_RESTARTS}",
                    STALL_AFTER.as_secs()
                ));
                if let Some(session) = &self.stream.session {
                    session.stop();
                    session.start_fresh();
                    self.stream.watch.arm(session.frames_delivered());
                }
                true
            }
            Stall::Rebuild { restart } => {
                trace(&format!(
                    "no frames for {}s; restart {restart} of {MAX_RESTARTS}",
                    STALL_AFTER.as_secs()
                ));
                self.rebuild(cx);
                false
            }
        }
    }

    /// Replace a stuck session without blocking the UI: stop it, wait (off
    /// the UI thread, with a timeout) for its queue to finish, then open a
    /// new one.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.stream.session else {
            let streaming = self.stream.is_running();
            self.reopen_session(streaming, cx);
            return;
        };
        self.stream.phase = StreamPhase::Rebuilding {
            streaming: self.stream.phase == StreamPhase::Running,
        };
        session.stop();
        let (tx, rx) = oneshot::channel::<()>();
        session.when_idle(move || {
            let _ = tx.send(());
        });
        self.stream.rebuild = Some(cx.spawn(async move |this, cx| {
            let timeout = cx.background_executor().timer(IDLE_WITHIN);
            let idle = matches!(
                select(rx, Box::pin(timeout)).await,
                Either::Left((Ok(()), _))
            );
            let _ = this.update(cx, |this, cx| this.rebuilt(idle, cx));
        }));
    }

    /// The old session stopped (`idle`), or did not in time.
    fn rebuilt(&mut self, idle: bool, cx: &mut Context<Self>) {
        // Closed meanwhile: the old session stays for `shut_down` to wait
        // on.
        let StreamPhase::Rebuilding { streaming } = self.stream.phase else {
            return;
        };
        self.stream.phase = StreamPhase::Stopped;
        if idle {
            self.reopen_session(streaming, cx);
        } else {
            trace("camera did not stop; giving up");
            self.set_status(
                Status::Failed(
                    "The camera stopped responding. Unplug it and plug it back in.".into(),
                ),
                cx,
            );
            cx.notify();
        }
    }

    /// Drop the current session, whose queue the caller made sure is
    /// idle, and open the same camera again, looked up afresh: if it
    /// reconnected (during sleep, say) the old handle is dead. `streaming`
    /// is false when a pause came in during the rebuild.
    ///
    /// The old session's last frame goes, and a stream still showing as
    /// live is starting again, so the menu bar stops showing it live
    /// while the new session opens, however long that takes.
    fn reopen_session(&mut self, streaming: bool, cx: &mut Context<Self>) {
        if self.stream.is_closing() {
            return;
        }
        let Some(unique_id) = self.target_id().map(str::to_owned) else {
            return;
        };
        self.stream.session = None;
        self.stream.frame = None;
        if self.status == Status::Live {
            self.set_status(Status::Starting, cx);
        }
        self.open_session(Source::Again(unique_id), streaming, cx);
        cx.notify();
    }

    /// Watch the stream for stalls while it runs. Replacing the task
    /// cancels the previous watch (async-task allows a running task to
    /// drop its own handle; it finishes its current step).
    pub(super) fn arm_watchdog(&mut self, cx: &mut Context<Self>) {
        let delivered = self
            .stream
            .session
            .as_ref()
            .map_or(0, Session::frames_delivered);
        self.stream.watch.arm(delivered);
        self.stream.watchdog = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(STALL_AFTER).await;
                let keep = this.update(cx, Preview::check_liveness).unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    /// A frame is waiting: show it.
    pub(super) fn take_frame(&mut self, cx: &mut Context<Self>) {
        // Always empty the slot, even when paused: a frame left in it would
        // stop every later frame from waking us.
        let frame = self.stream.session.as_ref().and_then(Session::take_frame);
        if !self.stream.is_running() {
            return;
        }
        let Some(frame) = frame else {
            return;
        };
        self.stream.frame = Some(frame);
        let mirrored = self
            .stream
            .session
            .as_ref()
            .is_some_and(Session::is_mirrored);
        if mirrored != self.stream.mirrored {
            self.stream.mirrored = mirrored;
            // A held move keeps going the way it looks on the new picture.
            let stick = self.held_stick();
            if let Some(motion) = self.keeper.motion_mut() {
                motion.set_stick(stick);
            }
        }
        if self.status != Status::Live {
            self.set_status(Status::Live, cx);
            trace("first frame");
            // Without a working link the aim waits for the controls.
            let before = self.keeper.sleep_state();
            let fx = self.keeper.first_frame(std::time::Instant::now());
            if super::woke_on_first_frame(before, self.keeper.sleep_state()) {
                trace("aiming again now the camera is awake");
            }
            let _ = self.run_effects(fx, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use futures::channel::mpsc::unbounded;
    use futures::channel::oneshot;

    use super::{MAX_RESTARTS, Stall, Stream, StreamPhase, Watch};

    /// A stream with a session on its way, after a stall that took two
    /// restarts, as a rebuild's reopen leaves it.
    fn reopening() -> Stream {
        let (wake, _) = unbounded();
        let mut stream = Stream::new(None, wake);
        assert_eq!(stream.watch.check(0), Stall::Restart { restart: 1 });
        assert_eq!(stream.watch.check(0), Stall::Rebuild { restart: 2 });
        stream.phase = StreamPhase::Opening { streaming: true };
        stream
    }

    #[test]
    fn a_session_on_its_way_counts_as_a_camera() {
        let stream = reopening();
        assert!(stream.has_camera());
        assert!(stream.is_opening());
    }

    #[test]
    fn a_pause_while_a_session_opens_is_a_pause_and_forgets_restarts() {
        let mut stream = reopening();
        assert!(stream.stop(), "the pause counts");
        assert_eq!(stream.phase, StreamPhase::Opening { streaming: false });
        assert!(!stream.stop(), "a second pause is nothing new");
        // The stall the open was recovering from starts afresh.
        assert_eq!(stream.watch.check(0), Stall::Restart { restart: 1 });
        assert!(stream.is_opening(), "the open goes on");
    }

    #[test]
    fn coming_back_while_a_session_opens_unpauses_it() {
        let mut stream = reopening();
        assert!(!stream.unpause(), "it was never paused");
        assert!(stream.stop());
        assert!(stream.unpause());
        assert_eq!(stream.phase, StreamPhase::Opening { streaming: true });
        assert!(!stream.start(), "nothing to start until it arrives");
    }

    #[test]
    fn coming_back_during_a_rebuild_unpauses_it() {
        let mut stream = reopening();
        stream.phase = StreamPhase::Rebuilding { streaming: false };
        assert!(stream.unpause());
        assert_eq!(stream.phase, StreamPhase::Rebuilding { streaming: true });
    }

    #[test]
    fn an_open_that_takes_too_long_is_given_up_and_is_no_camera() {
        let mut stream = reopening();
        assert!(stream.give_up_open());
        assert_eq!(stream.phase, StreamPhase::Stopped);
        assert!(!stream.has_camera());
        assert!(!stream.is_opening());
        assert!(!stream.give_up_open(), "nothing left to give up");
    }

    #[test]
    fn a_closing_stream_keeps_waiting_for_a_late_open() {
        let mut stream = reopening();
        let (stopped, mut fired) = oneshot::channel();
        stream.close(stopped);
        assert!(!stream.give_up_open());
        assert_eq!(
            stream.phase,
            StreamPhase::Closing {
                awaiting_open: true
            }
        );
        assert_eq!(fired.try_recv(), Ok(None), "it fires once the open is back");
    }

    #[test]
    fn flowing_frames_keep_the_stream_and_forget_restarts() {
        let mut watch = Watch::default();
        watch.arm(10);
        assert_eq!(watch.check(11), Stall::Flowing);
        assert_eq!(watch.check(11), Stall::Restart { restart: 1 });
        assert_eq!(watch.check(12), Stall::Flowing);
        assert_eq!(watch.check(12), Stall::Restart { restart: 1 });
    }

    #[test]
    fn a_stall_restarts_then_rebuilds_then_gives_up_and_starts_over() {
        let mut watch = Watch::default();
        watch.arm(5);
        assert_eq!(watch.check(5), Stall::Restart { restart: 1 });
        // A rebuilt session counts its frames from zero; the restarts
        // carry on.
        watch.arm(0);
        assert_eq!(watch.check(0), Stall::Rebuild { restart: 2 });
        watch.arm(0);
        assert_eq!(
            watch.check(0),
            Stall::Rebuild {
                restart: MAX_RESTARTS
            }
        );
        watch.arm(0);
        assert_eq!(watch.check(0), Stall::GiveUp);
        assert_eq!(watch.check(0), Stall::Restart { restart: 1 });
    }

    #[test]
    fn a_pause_starts_the_restarts_afresh() {
        let mut watch = Watch::default();
        assert_eq!(watch.check(0), Stall::Restart { restart: 1 });
        watch.forget_restarts();
        assert_eq!(watch.check(0), Stall::Restart { restart: 1 });
    }
}
