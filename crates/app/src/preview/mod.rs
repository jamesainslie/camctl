//! The floating preview window: live video, and pan, tilt and zoom from
//! the keyboard, the mouse and the scroll wheel.
//!
//! Every input becomes either a held "stick" (keys, the on-screen pad, a
//! drag on the video) that `Motion` turns into smoothly advancing targets,
//! or a one-shot target (a click to aim, a scroll step, Home).
//!
//! Releases are caught at window level, whatever the button and wherever
//! the pointer ends up, so a held move can never be left running.
//!
//! [`Preview`] is one entity, split by concern:
//!
//! - `stream`: the capture session, opened off the UI thread, and the
//!   watchdog that restarts or rebuilds a stream that stalls.
//! - `link`: the USB control link, opened and probed on a thread of its
//!   own, with its health, retries and reconnects.
//! - `input`: held keys, pad buttons and drags, and the moves they make.
//! - `view`: what is drawn: the video, the pad, messages and the bar.
//!
//! Sleep, waking and the remembered pose are
//! [`camctl_core::pose_keeper::PoseKeeper`]'s: the preview tells it what
//! happened and carries out the [`Effects`] it hands back.

mod input;
mod link;
mod stream;
mod view;

use std::time::{Duration, Instant};

use camctl_capture::Authorization;
use camctl_core::QueueEvent;
use camctl_core::pose::Pose;
use camctl_core::pose_keeper::{Effects, PoseKeeper};
use camctl_uvc::Control;
use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use futures::channel::oneshot;
use gpui_kit::{Context, EventEmitter, FocusHandle, SharedString, Subscription, Task, Window};

/// Whether the user has put the camera to sleep, carried over when a
/// preview replaces another for the same camera.
pub use camctl_core::pose_keeper::Sleep;

use self::input::Input;
use self::link::ControlLink;
use self::stream::Stream;
use self::view::ZoomSlider;

/// While streaming, read the camera's position this often: it can move on
/// its own (OBSBOT's on-device tracking) and aiming is relative to it.
const SYNC_EVERY: Duration = Duration::from_secs(2);

/// For the menu bar: frames started or stopped flowing, the camera went
/// to sleep or woke, or the preview picked or opened a camera (by unique
/// ID), or could not open it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewEvent {
    /// Frames started (`true`) or stopped (`false`) flowing.
    Live(bool),
    /// The camera fell asleep (`true`) or woke (`false`).
    Asleep(bool),
    /// The preview picked the camera with this unique ID to show, and
    /// again once it opened.
    Camera(SharedString),
    /// The camera did not open, or not in time: the preview no longer
    /// has one ([`Preview::camera_id`] is `None`). `follow` when a follow
    /// of the cameras kept the preview only because the open was under
    /// way (see [`Preview::follow_if_open_fails`]), so they are to be
    /// followed again.
    OpenFailed {
        /// Follow the cameras again.
        follow: bool,
    },
}

/// What the window shows instead of video, or that video flows.
#[derive(Debug, Clone, PartialEq)]
enum Status {
    AskingPermission,
    Denied,
    NoCamera,
    Starting,
    /// Deliberately not streaming, and why.
    Paused(&'static str),
    Live,
    Failed(SharedString),
}

/// What to show once the user answered the camera access prompt:
/// granted, the camera is on its way at once, while it is picked and
/// opened.
fn after_access(granted: bool) -> Status {
    if granted {
        Status::Starting
    } else {
        Status::Denied
    }
}

/// Whether going from `from` to `to` starts (`Some(true)`) or stops
/// (`Some(false)`) frames flowing, for [`PreviewEvent::Live`].
fn live_change(from: &Status, to: &Status) -> Option<bool> {
    match (*from == Status::Live, *to == Status::Live) {
        (false, true) => Some(true),
        (true, false) => Some(false),
        _ => None,
    }
}

/// The preview window's root view.
pub struct Preview {
    status: Status,
    device_name: SharedString,
    /// The capture session and its watchdog.
    stream: Stream,
    /// The USB control link and its retries.
    link: ControlLink,
    /// Sleep, waking, the remembered pose and the camera's motion.
    keeper: PoseKeeper,
    /// Held input, the click marker and where the video is.
    input: Input,
    zoom: Option<ZoomSlider>,
    focus: FocusHandle,
    /// Reads the camera's position now and then, while streaming.
    sync: Option<Task<()>>,
    /// The window can be seen, and the user is not away (screen saver or
    /// lock screen). The camera streams only when both hold.
    visible: bool,
    away: bool,
    tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PreviewEvent> for Preview {}

fn trace(step: &str) {
    crate::events::record(step);
}

/// The remembered pose `PoseKeeper::controls_ready` is sending the camera
/// back to, for the log, given the sleep state before the call and the
/// pose remembered after it. A camera that was awake is restored; one
/// asleep or already waking keeps its own pose. The state after cannot
/// say: with the stream live the keeper is awake again at once.
fn restoring(was: Sleep, remembered: Option<Pose>) -> Option<Pose> {
    if was == Sleep::Awake {
        remembered
    } else {
        None
    }
}

/// Whether the first frame woke a camera that was waking, given the sleep
/// state before and after `PoseKeeper::first_frame`: it aims again then,
/// even when there is nothing to send.
fn woke_on_first_frame(before: Sleep, after: Sleep) -> bool {
    matches!(before, Sleep::Waking { .. }) && after == Sleep::Awake
}

impl Preview {
    /// `away` is whether the screen saver or lock screen is up right now.
    /// `preferred` is the unique ID of the camera to show, if connected;
    /// without it (or without that camera) the first USB camera is shown.
    /// `sleep` carries a sleeping camera over when its preview is reopened
    /// (after it re-enumerated, say), so reopening does not wake it.
    /// `visible` is whether the window can be seen: a preview reopened in
    /// a hidden window must not turn the camera on.
    pub fn new(
        away: bool,
        visible: bool,
        preferred: Option<String>,
        sleep: Sleep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (wake, mut woken) = unbounded::<()>();
        // Frames: the capture queue pokes `wake` once per pending frame;
        // take it here, on the UI thread, and redraw.
        let frames = cx.spawn(async move |this, cx| {
            while woken.next().await.is_some() {
                if this.update(cx, Preview::take_frame).is_err() {
                    break;
                }
            }
        });
        // Control results from the worker thread.
        let (events, mut results) = unbounded::<(u64, QueueEvent)>();
        let results = cx.spawn_in(window, async move |this, cx| {
            while let Some((generation, event)) = results.next().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        if this.link.is_current(generation) {
                            this.on_queue_event(event, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut preview = Preview {
            status: Status::Starting,
            device_name: "camctl".into(),
            stream: Stream::new(preferred, wake),
            link: ControlLink::new(events),
            keeper: PoseKeeper::new(sleep, Instant::now()),
            input: Input::new(),
            zoom: None,
            focus,
            sync: None,
            visible,
            away,
            tasks: vec![frames, results],
            _subscriptions: Self::observe_window(window, cx),
        };
        trace("authorization");
        match camctl_capture::authorization() {
            Authorization::Authorized => preview.open_camera(cx),
            Authorization::NotDetermined => preview.ask_permission(cx),
            Authorization::Denied | Authorization::Restricted => preview.status = Status::Denied,
        }
        preview
    }

    /// Follow the window: release held input when it loses focus, and
    /// stream only while it can be seen.
    fn observe_window(window: &mut Window, cx: &mut Context<Self>) -> Vec<Subscription> {
        // Never leave the camera moving when the window loses focus and its
        // key-up never arrives.
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                // A window the user is using is visible, whatever the last
                // occlusion report said.
                if !this.visible {
                    trace("window activated: treating it as visible");
                    this.visible = true;
                    this.refresh_streaming(cx);
                }
            } else {
                this.release_all(window, cx);
                // Back to what the window server says, so a window covered
                // later is still noticed.
                this.visible = window.is_visible();
                this.refresh_streaming(cx);
            }
        });
        // Stream only while the window can be seen: hidden, minimized,
        // covered or on a sleeping display all stop the camera.
        let weak = cx.weak_entity();
        let visibility = window.observe_window_visibility(move |visibility, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                let visible = visibility.is_visible();
                if visible != this.visible {
                    trace(if visible {
                        "window became visible"
                    } else {
                        "window hidden or covered"
                    });
                }
                this.visible = visible;
                this.refresh_streaming(cx);
            });
        });
        vec![activation, visibility]
    }

    fn ask_permission(&mut self, cx: &mut Context<Self>) {
        trace("ask_permission");
        self.status = Status::AskingPermission;
        let (tx, mut rx) = unbounded::<bool>();
        camctl_capture::request_access(move |granted| {
            let _ = tx.unbounded_send(granted);
        });
        let task = cx.spawn(async move |this, cx| {
            if let Some(granted) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    this.set_status(after_access(granted), cx);
                    if granted {
                        this.open_camera(cx);
                    }
                    cx.notify();
                });
            }
        });
        self.tasks.push(task);
    }

    /// Show `status`, telling the menu bar when frames start or stop
    /// flowing.
    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        if let Some(live) = live_change(&self.status, &status) {
            cx.emit(PreviewEvent::Live(live));
        }
        self.status = status;
    }

    /// Carry out what the keeper asked for: queue its writes and reads on
    /// the link, keep its pose, and follow sleep. Returns the control whose
    /// read it adopted, if any, for the caller to redraw.
    fn run_effects(&mut self, fx: Effects, cx: &mut Context<Self>) -> Option<Control> {
        let Effects {
            writes,
            reads,
            persist,
            asleep,
            adopted,
        } = fx;
        // The keeper only asks for transfers while the link is up, so
        // nothing is lost when it is not. Its writes are encoded already
        // (it refuses angles that do not encode), so they go out as they
        // are.
        if let Some(queue) = self.link.queue() {
            for (control, value) in writes {
                queue.set(control, value);
            }
            for control in reads {
                queue.read(control);
            }
        }
        if let (Some(pose), Some(id)) = (persist, self.target_id()) {
            crate::prefs::set_pose(id, pose);
        }
        if let Some(asleep) = asleep {
            cx.emit(PreviewEvent::Asleep(asleep));
            self.refresh_streaming(cx);
        }
        adopted
    }

    /// The unique ID of the camera this preview shows. `None` while it
    /// has no capture session, nor one on its way: before the camera
    /// opens, after it failed, or once it went away.
    pub fn camera_id(&self) -> Option<&str> {
        if !self.stream.has_camera() {
            return None;
        }
        self.target_id()
    }

    /// A follow of the cameras kept this preview: if that was only
    /// because its camera is still opening ([`Preview::camera_id`] counts
    /// it as working until the open fails or is given up), the open
    /// failing sends [`PreviewEvent::OpenFailed`] with `follow`, so the
    /// cameras are followed again now that the preview has none.
    pub fn follow_if_open_fails(&mut self) {
        if self.stream.is_opening() {
            self.stream.follow_if_open_fails = true;
        }
    }

    /// The unique ID of the camera this preview was opened for, whether
    /// or not it works: `None` only while it is still picking one (see
    /// [`Preview::is_picking`]) or when there was no camera to open.
    pub fn target_id(&self) -> Option<&str> {
        self.stream.camera.as_ref().map(|c| c.unique_id.as_str())
    }

    /// Whether the preview is still listing the connected cameras to pick
    /// the one to show. It has no target until it has picked.
    pub fn is_picking(&self) -> bool {
        self.stream.picking.is_some()
    }

    /// Whether the camera is asleep, to carry over into a preview that
    /// replaces this one for the same camera.
    pub fn sleep_state(&self) -> Sleep {
        self.keeper.sleep_state()
    }

    /// Stop the camera for good, so another can take over. The returned
    /// receiver fires once the capture queue has finished stopping (or a
    /// session still opening has arrived and been released), after which
    /// dropping this preview does not block.
    ///
    /// A sleeping camera is left parked: the user chose another camera,
    /// not to wake this one.
    pub fn shut_down(&mut self, cx: &mut Context<Self>) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel::<()>();
        trace("closing for another camera");
        // A move made since the last save is kept.
        let fx = self.keeper.shut_down();
        let _ = self.run_effects(fx, cx);
        self.sync = None;
        // The control worker may be in the middle of a USB transfer (up to
        // its timeout): it is told to stop, not waited for.
        self.link.close();
        self.stream.close(tx);
        self.set_status(Status::Starting, cx);
        cx.notify();
        rx
    }

    /// The screen saver or lock screen came or went.
    pub fn set_away(&mut self, away: bool, cx: &mut Context<Self>) {
        if away != self.away {
            trace(if away {
                "user away (screen saver or lock)"
            } else {
                "user back"
            });
        }
        self.away = away;
        self.refresh_streaming(cx);
    }

    /// Put the camera to sleep, or wake it.
    pub fn toggle_sleep(&mut self, cx: &mut Context<Self>) {
        if self.keeper.is_asleep() {
            self.wake(cx);
        } else {
            self.sleep(cx);
        }
    }

    /// Point the lens at the floor and stop camctl's stream. The camera
    /// light goes off unless another app is streaming. Held input is
    /// dropped and new input ignored until waking.
    fn sleep(&mut self, cx: &mut Context<Self>) {
        if self.keeper.is_asleep() {
            return;
        }
        trace("camera asleep");
        self.input.held.release_all();
        self.input.marker = None;
        let fx = self.keeper.sleep(Instant::now());
        let _ = self.run_effects(fx, cx);
    }

    /// Aim where the camera pointed before sleep, and stream again if the
    /// window can be seen and the user is here.
    fn wake(&mut self, cx: &mut Context<Self>) {
        if !self.keeper.is_asleep() {
            return;
        }
        trace("camera awake");
        let fx = self.keeper.wake(Instant::now());
        let _ = self.run_effects(fx, cx);
    }

    /// Stream exactly when the window can be seen, the user is here and
    /// the camera is awake.
    fn refresh_streaming(&mut self, cx: &mut Context<Self>) {
        if self.visible && !self.away && !self.keeper.is_asleep() {
            self.resume(cx);
        } else {
            self.pause(self.pause_reason(), cx);
        }
    }

    fn pause_reason(&self) -> &'static str {
        if self.keeper.is_asleep() {
            if self.keeper.can_aim() {
                "The lens faces down and camctl has stopped the camera."
            } else {
                "camctl has stopped the camera until you wake it."
            }
        } else if self.away {
            "Paused while the screen saver or lock screen is up."
        } else {
            "Paused while the window is hidden or covered."
        }
    }

    /// Stop streaming: the camera light goes off and nothing runs. A
    /// session being rebuilt or opened arrives stopped and stays so, and
    /// the menu bar stops showing a stalled stream as live at once.
    fn pause(&mut self, why: &'static str, cx: &mut Context<Self>) {
        // Already stopped: keep the reason shown current (put to sleep
        // while hidden, say).
        if matches!(self.status, Status::Paused(old) if old != why) {
            self.status = Status::Paused(why);
            cx.notify();
        }
        if !self.stream.stop() {
            return;
        }
        self.stop_sync(cx);
        if matches!(self.status, Status::Live | Status::Starting) {
            self.set_status(Status::Paused(why), cx);
        }
        trace(&format!("paused: {why}"));
        cx.notify();
    }

    fn resume(&mut self, cx: &mut Context<Self>) {
        // A session on its way: it starts once it arrives.
        if self.stream.unpause() {
            if matches!(self.status, Status::Paused(_)) {
                self.status = Status::Starting;
            }
            trace("resumed while the camera opens");
            cx.notify();
            return;
        }
        if !self.stream.start() {
            return;
        }
        // Paused long enough, a Tiny 2 Lite drops into its own sleep and
        // wakes at a pose of its choosing: send the pose again with the
        // first frame.
        self.keeper.resumed();
        if matches!(self.status, Status::Paused(_) | Status::Failed(_)) {
            self.status = Status::Starting;
        }
        self.arm_watchdog(cx);
        self.arm_sync(cx);
        trace("resumed");
        cx.notify();
    }

    /// Read the camera's position now and then while the preview streams
    /// and the user has left it alone for a moment, and keep the pose as
    /// it changes. Replacing the task cancels the previous loop; the loop
    /// also ends by itself once the stream stops.
    fn arm_sync(&mut self, cx: &mut Context<Self>) {
        self.sync = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SYNC_EVERY).await;
                let keep = this.update(cx, Preview::sync_due).unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    /// Whether frames are flowing: streaming, and the first frame shown.
    /// Before its first frame a camera may still report the pose it slept
    /// in, so the camera is read back only while live.
    fn is_live(&self) -> bool {
        self.stream.is_running() && self.status == Status::Live
    }

    /// One turn of the sync loop. Returns whether to keep going.
    fn sync_due(&mut self, cx: &mut Context<Self>) -> bool {
        let streaming = self.stream.is_running();
        let live = self.is_live();
        let fx = self
            .keeper
            .sync_due(Instant::now(), live, self.input.ticking);
        let _ = self.run_effects(fx, cx);
        streaming
    }

    /// Stop reading the camera back, keeping a pose that moved since the
    /// last turn.
    fn stop_sync(&mut self, cx: &mut Context<Self>) {
        self.sync = None;
        let fx = self
            .keeper
            .sync_due(Instant::now(), false, self.input.ticking);
        let _ = self.run_effects(fx, cx);
    }
}

#[cfg(test)]
mod status_tests {
    use super::{Status, after_access, live_change};

    #[test]
    fn granted_access_shows_the_camera_starting_at_once() {
        assert_eq!(after_access(true), Status::Starting);
        assert_eq!(after_access(false), Status::Denied);
    }

    #[test]
    fn only_entering_or_leaving_live_is_reported() {
        let failed = || Status::Failed("stuck".into());
        assert_eq!(live_change(&Status::Starting, &Status::Live), Some(true));
        assert_eq!(
            live_change(&Status::Live, &Status::Paused("why")),
            Some(false)
        );
        assert_eq!(live_change(&Status::Live, &failed()), Some(false));
        assert_eq!(live_change(&Status::Live, &Status::Starting), Some(false));
        assert_eq!(live_change(&Status::Live, &Status::Live), None);
        assert_eq!(live_change(&Status::Starting, &failed()), None);
        assert_eq!(
            live_change(&Status::Paused("a"), &Status::Paused("b")),
            None
        );
    }
}

#[cfg(test)]
mod trace_tests {
    use std::time::Instant;

    use camctl_core::motion::{Fov, Limits, PanDirection, Rig, Speeds};
    use camctl_core::pose::Pose;
    use camctl_core::pose_keeper::{Link, PoseKeeper};

    use super::{Sleep, restoring, woke_on_first_frame};

    const KEPT: Pose = Pose {
        pan: 20.0,
        tilt: -10.0,
        zoom: 55.0,
    };

    fn link(can_aim: bool) -> Link {
        Link {
            rig: Rig {
                pan: -12.0,
                tilt: 4.0,
                zoom: 30.0,
                pan_limits: Limits::new(-130.0, 130.0),
                tilt_limits: Limits::new(-90.0, 90.0),
                zoom_limits: Limits::new(0.0, 100.0),
                pan_direction: PanDirection::LeftPositive,
            },
            speeds: Speeds {
                pan: 45.0,
                tilt: 35.0,
                zoom: 60.0,
                ramp_seconds: 0.25,
            },
            fov: Fov {
                horizontal_degrees: 67.2,
                max_zoom_factor: 4.0,
            },
            can_aim,
            can_zoom: true,
            sleep_tilt: Some(-80.0),
        }
    }

    /// Open the controls the way the preview does, returning what the
    /// log would say is being restored.
    fn controls_ready(keeper: &mut PoseKeeper, live: bool) -> Option<Pose> {
        let was = keeper.sleep_state();
        let _ = keeper.controls_ready(link(true), live, Instant::now());
        restoring(was, keeper.remembered())
    }

    #[test]
    fn an_awake_camera_with_a_kept_pose_is_restoring_it() {
        let mut keeper = PoseKeeper::new(Sleep::Awake, Instant::now());
        keeper.recall(Some(KEPT));
        assert_eq!(controls_ready(&mut keeper, false), Some(KEPT));
        assert!(matches!(keeper.sleep_state(), Sleep::Waking { .. }));
    }

    #[test]
    fn a_restore_is_noted_even_when_the_stream_is_already_live() {
        // Live already, the keeper sends the pose and is awake again at
        // once: the state after says nothing about the restore.
        let mut keeper = PoseKeeper::new(Sleep::Awake, Instant::now());
        keeper.recall(Some(KEPT));
        assert_eq!(controls_ready(&mut keeper, true), Some(KEPT));
        assert_eq!(keeper.sleep_state(), Sleep::Awake);
    }

    #[test]
    fn nothing_is_restored_without_a_kept_pose_or_while_asleep() {
        let mut fresh = PoseKeeper::new(Sleep::Awake, Instant::now());
        assert_eq!(controls_ready(&mut fresh, false), None);

        let mut asleep = PoseKeeper::new(Sleep::Asleep { wake_aim: None }, Instant::now());
        asleep.recall(Some(KEPT));
        assert_eq!(controls_ready(&mut asleep, false), None);
    }

    #[test]
    fn the_first_frame_wakes_a_waking_camera_even_with_nothing_to_send() {
        // A camera that zooms but cannot aim, woken from camctl's sleep:
        // the first frame sends nothing, but the camera is awake now.
        let mut keeper = PoseKeeper::new(
            Sleep::Asleep {
                wake_aim: Some((5.0, 5.0)),
            },
            Instant::now(),
        );
        let _ = keeper.controls_ready(link(false), false, Instant::now());
        let _ = keeper.wake(Instant::now());
        let before = keeper.sleep_state();
        assert!(matches!(before, Sleep::Waking { .. }));
        let fx = keeper.first_frame(Instant::now());
        assert!(fx.writes.is_empty(), "nothing to aim or zoom");
        assert!(woke_on_first_frame(before, keeper.sleep_state()));
    }

    #[test]
    fn only_a_waking_camera_wakes_on_the_first_frame() {
        assert!(!woke_on_first_frame(Sleep::Awake, Sleep::Awake));
        let waking = Sleep::Waking {
            aim: Some((1.0, 2.0)),
            zoom: None,
        };
        // No link yet: the aim waits for the controls.
        assert!(!woke_on_first_frame(waking, waking));
        assert!(!woke_on_first_frame(
            Sleep::Asleep { wake_aim: None },
            Sleep::Awake
        ));
    }
}
