//! Sleep, waking and the remembered pose, as a state machine with no I/O.
//!
//! Cameras forget where they pointed. The OBSBOT Tiny 2 Lite, left alone or
//! told to tilt to the floor, drops into its own sleep, ignores pan and tilt
//! until a stream wakes it, and then settles at a pose of its choosing. So
//! camctl sends the pose again at the moments a camera may have lost it: as
//! the controls open, on the first frame after the stream starts, and on
//! waking from camctl's own sleep. It also reads the camera back now and
//! then (it can move on its own), and keeps the last known pose so the next
//! launch can restore it.
//!
//! [`PoseKeeper`] owns that state and the camera's [`Motion`]. Each event
//! the app sees goes in as a method call, with the time passed in, and an
//! [`Effects`] comes back saying what to do: control values to write, reads
//! to ask for, a pose to keep, and whether the camera fell asleep or woke.

use std::time::{Duration, Instant};

use camctl_uvc::{Control, Value};

use crate::motion::{Fov, Motion, Rig, Speeds, Stick, Targets};
use crate::pose::Pose;

/// How long after the last write before the camera's position is read
/// back: the motor needs time to finish a move, or the read catches it
/// halfway.
pub const SETTLE: Duration = Duration::from_millis(1500);

/// How long a pose sent to a camera that has just woken is held against
/// what the camera reads back. A Tiny 2 Lite plugged in, or waking from
/// its own sleep, runs a sweep of its own for about 10 s that ignores the
/// pose and ends at centre. Within this window a read elsewhere sends the
/// pose again rather than being adopted (and then kept, so the next launch
/// would restore centre). After it, the camera is followed wherever it is.
pub const RESTORE_WINDOW: Duration = Duration::from_secs(20);

/// How near a read must come to a held pose to count as there: the camera
/// reports whole degrees and zoom units.
const THERE: f64 = 1.5;

/// A pose sent to a camera that has just woken, until the camera reads
/// back there, the user moves it, or [`RESTORE_WINDOW`] passes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Holding {
    /// Pan and tilt still to be read back, in degrees, camera sign.
    aim: Option<(f64, f64)>,
    /// Zoom still to be read back, in the camera's units.
    zoom: Option<f64>,
    /// When the camera is followed again, wherever it is.
    until: Instant,
    /// A read came back elsewhere: send the pose again at the next sync.
    resend: bool,
}

impl Holding {
    /// Whether a read of `control` agrees with the pose held. What it
    /// agrees on is no longer held; a read that disagrees asks for the
    /// pose to go out again. Reads of anything not held agree.
    fn there(&mut self, control: Control, value: &Value) -> bool {
        let near = |want: f64, got: f64| (want - got).abs() <= THERE;
        let agrees = match (control, value) {
            (Control::PanTiltAbsolute, v) => match (self.aim, v.pan_tilt_degrees()) {
                (Some((pan, tilt)), Some((p, t))) => {
                    let here = near(pan, p) && near(tilt, t);
                    if here {
                        self.aim = None;
                    }
                    here
                }
                _ => true,
            },
            (Control::ZoomAbsolute, &Value::Int(z)) => match self.zoom {
                Some(want) => {
                    #[expect(clippy::cast_precision_loss, reason = "zoom units are small integers")]
                    let here = near(want, z as f64);
                    if here {
                        self.zoom = None;
                    }
                    here
                }
                None => true,
            },
            _ => true,
        };
        if !agrees {
            self.resend = true;
        }
        agrees
    }
}

/// Whether the user has put the camera to sleep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sleep {
    /// Awake, and nothing waiting to be sent again.
    Awake,
    /// Lens down, not streaming, input ignored. `wake_aim` is the pan and
    /// tilt to return to, once the camera has been parked.
    Asleep {
        /// Pan and tilt in degrees, camera sign, to aim at on waking.
        wake_aim: Option<(f64, f64)>,
    },
    /// Woken, or opened with a remembered pose, with `aim` and `zoom`
    /// still to be sent again on the first frame. A Tiny 2 Lite in its own
    /// sleep ignores pan and tilt until a stream wakes it, then settles at
    /// a pose of its choosing. In testing, its first frame came once it
    /// had settled, so one resend was enough. The pose is kept until it
    /// goes out on a working link, so controls that reconnect meanwhile
    /// (or a preview reopened meanwhile) still aim the camera off the
    /// floor.
    Waking {
        /// Pan and tilt in degrees, camera sign, to send again.
        aim: Option<(f64, f64)>,
        /// Zoom in the camera's units, to send again.
        zoom: Option<f64>,
    },
}

/// A control link that has just opened, and what it found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Link {
    /// Where the camera points as the link opened, and its ranges.
    pub rig: Rig,
    /// Top speeds for held input.
    pub speeds: Speeds,
    /// The lens, for click-to-aim (see [`crate::quirks::CameraQuirks::fov`]).
    pub fov: Fov,
    /// Whether the camera answers absolute pan and tilt.
    pub can_aim: bool,
    /// Whether the camera answers absolute zoom.
    pub can_zoom: bool,
    /// Where this camera tilts to sleep, if not the bottom of its range
    /// (see [`crate::quirks::CameraQuirks::sleep_tilt`]).
    pub sleep_tilt: Option<f64>,
}

/// What the app must do after an event. The default does nothing.
#[derive(Debug, Clone, Default, PartialEq)]
#[must_use]
pub struct Effects {
    /// Control values to queue for writing, in this order.
    pub writes: Vec<(Control, Value)>,
    /// Controls to queue for reading, in this order. Feed each result
    /// that comes back to [`PoseKeeper::read`].
    pub reads: Vec<Control>,
    /// A pose to keep in user defaults for this camera.
    pub persist: Option<Pose>,
    /// The camera fell asleep (`true`) or woke (`false`): tell the menu
    /// bar, and start or stop streaming to match.
    pub asleep: Option<bool>,
    /// A read was adopted into the rig: redraw, and for
    /// [`Control::ZoomAbsolute`] move the zoom slider to the rig's zoom.
    pub adopted: Option<Control>,
}

/// The control link, as far as sending and reading go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Connection {
    /// Not open yet, or lost: nothing is sent or read.
    Down,
    /// A working link takes writes and reads.
    Up,
    /// Shut down for good: nothing more is kept, sent or read.
    Closed,
}

/// The sleep and pose state of one camera, from the moment its preview
/// opens until it shuts down.
#[derive(Debug, Clone)]
pub struct PoseKeeper {
    sleep: Sleep,
    /// Present once the controls have opened; kept across a lost link.
    motion: Option<Motion>,
    can_aim: bool,
    can_zoom: bool,
    sleep_tilt: Option<f64>,
    connection: Connection,
    /// Whether the rig holds where the camera really points: a read came
    /// back, or a remembered pose went out to an awake camera. Until then
    /// the rig may hold the pose the camera slept in, not one to keep.
    pose_known: bool,
    /// The pose last kept in user defaults for this camera.
    remembered: Option<Pose>,
    /// Writes sent so far, when the last one went, and the write count a
    /// pending read was asked at: a read is only trusted if nothing was
    /// written after it was requested.
    writes: u64,
    last_write: Instant,
    read_epoch: Option<u64>,
    /// The zoom unit last sent or read, so a slow zoom that rounds to the
    /// same unit for several ticks is written once.
    last_zoom_sent: Option<i64>,
    /// A pose just sent to a waking camera, held against reads.
    holding: Option<Holding>,
}

/// Where the camera points, to open it there next time: the rig while
/// awake, or where it wakes to while asleep. `None` while camctl does not
/// know (`pose_known`), or while the pose to keep is still on its way to
/// the camera.
#[must_use]
pub fn pose_to_keep(sleep: Sleep, pose_known: bool, rig: Option<&Rig>) -> Option<Pose> {
    let rig = rig.filter(|_| pose_known)?;
    let (pan, tilt) = match sleep {
        Sleep::Awake => (rig.pan, rig.tilt),
        Sleep::Asleep {
            wake_aim: Some(aim),
        } => aim,
        Sleep::Asleep { wake_aim: None } | Sleep::Waking { .. } => return None,
    };
    Some(Pose {
        pan,
        tilt,
        zoom: rig.zoom,
    })
}

impl PoseKeeper {
    /// A keeper for a preview opening at `now`, before its controls are
    /// ready. `sleep` carries a sleeping camera over from a preview this
    /// one replaces, so reopening does not wake it; pass [`Sleep::Awake`]
    /// otherwise. Reads wait [`SETTLE`] from `now`, as if a write had just
    /// gone out.
    #[must_use]
    pub fn new(sleep: Sleep, now: Instant) -> Self {
        PoseKeeper {
            sleep,
            motion: None,
            can_aim: false,
            can_zoom: false,
            sleep_tilt: None,
            connection: Connection::Down,
            pose_known: false,
            remembered: None,
            writes: 0,
            last_write: now,
            read_epoch: None,
            last_zoom_sent: None,
            holding: None,
        }
    }

    /// The pose kept in user defaults for this camera, to send back when
    /// the controls open. Call once the camera is known, before
    /// [`PoseKeeper::controls_ready`].
    pub fn recall(&mut self, pose: Option<Pose>) {
        self.remembered = pose;
    }

    /// The pose last kept, or recalled, for this camera.
    #[must_use]
    pub fn remembered(&self) -> Option<Pose> {
        self.remembered
    }

    /// The sleep state, to carry over into a preview that replaces this
    /// one for the same camera.
    #[must_use]
    pub fn sleep_state(&self) -> Sleep {
        self.sleep
    }

    /// Whether the user has put the camera to sleep. Input is ignored and
    /// the camera does not stream while it is.
    #[must_use]
    pub fn is_asleep(&self) -> bool {
        matches!(self.sleep, Sleep::Asleep { .. })
    }

    /// Whether the rig holds where the camera really points.
    #[must_use]
    pub fn pose_known(&self) -> bool {
        self.pose_known
    }

    /// Whether the camera, as last opened, answers absolute pan and tilt.
    #[must_use]
    pub fn can_aim(&self) -> bool {
        self.can_aim
    }

    /// Whether the camera, as last opened, answers absolute zoom.
    #[must_use]
    pub fn can_zoom(&self) -> bool {
        self.can_zoom
    }

    /// The motion model, once the controls have opened.
    #[must_use]
    pub fn motion(&self) -> Option<&Motion> {
        self.motion.as_ref()
    }

    /// The motion model, for input to steer. Whatever it moves goes to the
    /// camera through [`PoseKeeper::send`].
    pub fn motion_mut(&mut self) -> Option<&mut Motion> {
        self.motion.as_mut()
    }

    /// Where the camera points, once the controls have opened.
    #[must_use]
    pub fn rig(&self) -> Option<&Rig> {
        self.motion.as_ref().map(Motion::rig)
    }

    /// A control link opened (first, or again after one was lost). `live`
    /// is whether the stream is already showing frames.
    ///
    /// A move made on the old link is kept first; then the camera goes
    /// back to the remembered pose, in case it reset itself meanwhile. A
    /// camera asleep is parked, and wakes to the aim carried over, else
    /// the remembered one, else where it was read pointing now. A camera
    /// waking gets its pose now, and is awake at once if frames already
    /// flow; otherwise the first frame sends the pose once more.
    ///
    /// The writes go to the new link: open it before applying them.
    pub fn controls_ready(&mut self, link: Link, live: bool, now: Instant) -> Effects {
        let mut fx = Effects {
            persist: self.remember(),
            ..Effects::default()
        };
        self.restore();
        self.can_aim = link.can_aim;
        self.can_zoom = link.can_zoom;
        let mut rig = link.rig;
        // A zoom to restore starts the slider there, not where the camera
        // happens to be.
        if let Sleep::Waking { zoom: Some(z), .. } = self.sleep
            && link.can_zoom
        {
            rig.zoom = rig.zoom_limits.clamp(z);
        }
        self.motion = Some(Motion::new(rig, link.speeds, link.fov));
        self.sleep_tilt = link.sleep_tilt;
        self.last_zoom_sent = None;
        // A new link starts over: a pose to hold goes out again below.
        self.holding = None;
        // The camera may have reset itself (re-enumerated, say) since the
        // last link: only a read, or a pose sent once it is awake, says
        // where it points now.
        self.pose_known = false;
        // A closed keeper stays closed.
        if self.connection == Connection::Down {
            self.connection = Connection::Up;
        }
        match self.sleep {
            Sleep::Asleep { wake_aim } => {
                let remembered = self.remembered.map(|p| (p.pan, p.tilt));
                let parked_from = self.park(&mut fx, now);
                self.sleep = Sleep::Asleep {
                    wake_aim: wake_aim.or(remembered).or(parked_from),
                };
            }
            Sleep::Waking { aim, zoom } => {
                // The pose may never have reached the camera. The zoom is
                // in the rig already.
                if let (Some((pan, tilt)), Some(motion)) = (aim, self.motion.as_mut()) {
                    let _ = motion.aim(pan, tilt);
                }
                self.resend(zoom.is_some(), &mut fx, now);
                if live {
                    self.sleep = Sleep::Awake;
                    self.pose_known = true;
                    self.hold(zoom.is_some(), now);
                }
            }
            Sleep::Awake => {}
        }
        fx
    }

    /// The control link died: nothing is sent until
    /// [`PoseKeeper::controls_ready`] reports a new one. The rig and the
    /// sleep state stay.
    pub fn link_lost(&mut self) {
        if self.connection == Connection::Up {
            self.connection = Connection::Down;
        }
    }

    /// The preview is closing for another camera: keep a move made since
    /// the last save, then keep, send and read nothing more.
    pub fn shut_down(&mut self) -> Effects {
        let fx = Effects {
            persist: self.remember(),
            ..Effects::default()
        };
        self.connection = Connection::Closed;
        fx
    }

    /// The stream showed its first frame since it started. A camera
    /// waking is awake now and obeys, so its pose goes out once more,
    /// zoom included if it was to be restored. Without a link, the pose
    /// waits for [`PoseKeeper::controls_ready`].
    pub fn first_frame(&mut self, now: Instant) -> Effects {
        let mut fx = Effects::default();
        if let Sleep::Waking { zoom, .. } = self.sleep
            && self.connection == Connection::Up
        {
            self.sleep = Sleep::Awake;
            self.pose_known = true;
            self.resend(zoom.is_some(), &mut fx, now);
            self.hold(zoom.is_some(), now);
        }
        fx
    }

    /// The stream started again after a pause. Paused long enough, a Tiny
    /// 2 Lite drops into its own sleep and wakes at a pose of its
    /// choosing, so a known pose is sent again with the first frame.
    pub fn resumed(&mut self) {
        if self.sleep != Sleep::Awake || !self.pose_known {
            return;
        }
        let Some(r) = self.rig().copied() else {
            return;
        };
        let aim = self.can_aim.then_some((r.pan, r.tilt));
        let zoom = self.can_zoom.then_some(r.zoom);
        if aim.is_some() || zoom.is_some() {
            self.sleep = Sleep::Waking { aim, zoom };
        }
    }

    /// Put the camera to sleep: drop held input and point the lens at the
    /// floor, remembering where to wake to. An aim still on its way (no
    /// controls yet to park with) is where to wake to. Does nothing if
    /// already asleep.
    pub fn sleep(&mut self, now: Instant) -> Effects {
        let mut fx = Effects::default();
        if self.is_asleep() {
            return fx;
        }
        // Parking moves it away on purpose.
        self.holding = None;
        // Stop held motion whatever the camera can do: parking only
        // happens for a camera that aims.
        if let Some(motion) = self.motion.as_mut() {
            motion.set_stick(Stick::default());
        }
        let pending = match self.sleep {
            Sleep::Waking { aim, .. } => aim,
            Sleep::Awake | Sleep::Asleep { .. } => None,
        };
        self.sleep = Sleep::Asleep {
            wake_aim: self.park(&mut fx, now).or(pending),
        };
        fx.asleep = Some(true);
        fx
    }

    /// Wake the camera: aim where it pointed before sleep, and send that
    /// once more with the first frame. Without controls yet,
    /// [`PoseKeeper::controls_ready`] aims. Does nothing unless asleep.
    pub fn wake(&mut self, now: Instant) -> Effects {
        let mut fx = Effects::default();
        let Sleep::Asleep { wake_aim } = self.sleep else {
            return fx;
        };
        self.sleep = Sleep::Awake;
        if let Some((pan, tilt)) = wake_aim {
            if let Some(motion) = self.motion.as_mut() {
                let _ = motion.aim(pan, tilt);
                self.send_aim(&mut fx, now);
            }
            self.sleep = Sleep::Waking {
                aim: Some((pan, tilt)),
                zoom: None,
            };
        }
        fx.asleep = Some(false);
        fx
    }

    /// Wake the camera if asleep, else put it to sleep.
    pub fn toggle_sleep(&mut self, now: Instant) -> Effects {
        if self.is_asleep() {
            self.wake(now)
        } else {
            self.sleep(now)
        }
    }

    /// Send targets the rig has already moved to (from held input, a
    /// click, a scroll step or Home). Nothing goes out without a link. A
    /// zoom that rounds to the unit last sent or read is not sent again.
    pub fn send(&mut self, targets: Targets, now: Instant) -> Effects {
        let mut fx = Effects::default();
        self.send_into(targets, &mut fx, now);
        // The user moved it: where they sent it wins over a pose held, for
        // each axis that went out. A move too small to send changes
        // nothing the camera reads back, so it lets go of nothing.
        if let Some(h) = self.holding.as_mut() {
            let sent = |control| fx.writes.iter().any(|(c, _)| *c == control);
            if sent(Control::PanTiltAbsolute) {
                h.aim = None;
            }
            if sent(Control::ZoomAbsolute) {
                h.zoom = None;
            }
            if h.aim.is_none() && h.zoom.is_none() {
                self.holding = None;
            }
        }
        fx
    }

    /// The sync timer fired. Keeps the pose if it moved since it was last
    /// kept, and asks for the camera's position while it streams (`live`:
    /// running and showing frames, as before its first frame a camera may
    /// still report the pose it slept in), nothing is held (`ticking`),
    /// and the last write has had [`SETTLE`] to finish.
    pub fn sync_due(&mut self, now: Instant, live: bool, ticking: bool) -> Effects {
        let mut fx = Effects {
            persist: self.remember(),
            ..Effects::default()
        };
        // Once the window closes the camera is followed, but a resend the
        // last read asked for still goes out first.
        let expired = self.holding.is_some_and(|h| now >= h.until);
        if let Some(h) = self.holding.as_mut()
            && h.resend
            && self.connection == Connection::Up
        {
            h.resend = false;
            let targets = Targets {
                pan_tilt: h.aim,
                zoom: h.zoom,
            };
            if targets.zoom.is_some() {
                self.last_zoom_sent = None;
            }
            // The read waits for this write to settle.
            self.send_into(targets, &mut fx, now);
        }
        if expired {
            self.holding = None;
        }
        if live
            && !ticking
            && self.connection == Connection::Up
            && now.saturating_duration_since(self.last_write) >= SETTLE
        {
            self.read_epoch = Some(self.writes);
            if self.can_aim {
                fx.reads.push(Control::PanTiltAbsolute);
            }
            if self.can_zoom {
                fx.reads.push(Control::ZoomAbsolute);
            }
        }
        fx
    }

    /// A write of `control` failed without costing the link. The rig has
    /// already moved to where the write was meant to send the camera, so
    /// when `read_back` is set, read the camera back at once (no need to
    /// wait for [`SETTLE`]: it did not move) and let [`PoseKeeper::read`]
    /// put the rig where the camera really points. Set `read_back` only
    /// when the camera answered the write (it refused it, or it was never
    /// sent) and the stream is live, as before its first frame a camera
    /// may still report the pose it slept in. Without it no read is asked
    /// for, so a read still pending from before the write stays untrusted.
    /// A failed zoom counts as unsent either way, so the same unit goes
    /// out again. Only pan and tilt, and zoom, for what the camera can do,
    /// and only on a working link.
    pub fn write_failed(&mut self, control: Control, read_back: bool) -> Effects {
        let mut fx = Effects::default();
        if self.connection != Connection::Up {
            return fx;
        }
        match control {
            Control::PanTiltAbsolute if self.can_aim => {}
            Control::ZoomAbsolute if self.can_zoom => self.last_zoom_sent = None,
            _ => return fx,
        }
        if read_back {
            self.read_epoch = Some(self.writes);
            fx.reads.push(control);
        }
        fx
    }

    /// A read came back with `value`. It is adopted into the rig unless
    /// something was written after it was asked for, the user is moving
    /// the camera (`ticking`, or a stick held), or the pose after waking
    /// has not gone out yet (the camera may still report where it slept).
    /// Failed reads are not passed in.
    pub fn read(&mut self, control: Control, value: &Value, ticking: bool) -> Effects {
        let mut fx = Effects::default();
        if ticking
            || matches!(self.sleep, Sleep::Waking { .. })
            || self.read_epoch != Some(self.writes)
        {
            return fx;
        }
        let Some(motion) = self.motion.as_mut() else {
            return fx;
        };
        if motion.is_active() {
            return fx;
        }
        if !self
            .holding
            .as_mut()
            .is_none_or(|h| h.there(control, value))
        {
            return fx;
        }
        if self
            .holding
            .is_some_and(|h| h.aim.is_none() && h.zoom.is_none())
        {
            self.holding = None;
        }
        let rig = *motion.rig();
        match (control, value) {
            (Control::PanTiltAbsolute, v) => {
                let Some((pan, tilt)) = v.pan_tilt_degrees() else {
                    return fx;
                };
                motion.sync(pan, tilt, rig.zoom);
                self.pose_known = true;
            }
            (Control::ZoomAbsolute, &Value::Int(z)) => {
                #[expect(clippy::cast_precision_loss, reason = "zoom units are small integers")]
                motion.sync(rig.pan, rig.tilt, z as f64);
                self.last_zoom_sent = Some(z);
                // Pan and tilt are read first, when the camera has them.
                self.pose_known |= !self.can_aim;
            }
            _ => return fx,
        }
        fx.adopted = Some(control);
        fx
    }

    /// The pose to keep, if it moved since it was last kept; it counts as
    /// kept from here on.
    fn remember(&mut self) -> Option<Pose> {
        if self.connection == Connection::Closed {
            return None;
        }
        let pose = pose_to_keep(self.sleep, self.pose_known, self.rig())?;
        if self.remembered == Some(pose) {
            return None;
        }
        self.remembered = Some(pose);
        Some(pose)
    }

    /// Wake to the remembered pose, unless asleep or already waking to a
    /// pose of its own. The camera may have reset itself: relaunched,
    /// re-enumerated, or woken from its own sleep.
    fn restore(&mut self) {
        let Some(pose) = self.remembered else {
            return;
        };
        if self.sleep != Sleep::Awake {
            return;
        }
        self.sleep = Sleep::Waking {
            aim: Some((pose.pan, pose.tilt)),
            zoom: Some(pose.zoom),
        };
    }

    /// Turn the lens down. Returns where it pointed before, or `None`
    /// until the controls are ready and for a camera that cannot aim.
    fn park(&mut self, fx: &mut Effects, now: Instant) -> Option<(f64, f64)> {
        if !self.can_aim {
            return None;
        }
        let was = self.motion.as_mut()?.park(self.sleep_tilt);
        self.send_aim(fx, now);
        Some(was)
    }

    /// Send the rig's pan and tilt as they stand, for a camera that aims.
    fn send_aim(&mut self, fx: &mut Effects, now: Instant) {
        if !self.can_aim {
            return;
        }
        if let Some(r) = self.rig().copied() {
            let targets = Targets {
                pan_tilt: Some((r.pan, r.tilt)),
                zoom: None,
            };
            self.send_into(targets, fx, now);
        }
    }

    /// Hold the rig's pan and tilt, and its zoom too if `zoom`, as just
    /// sent to a waking camera, against reads for [`RESTORE_WINDOW`] from
    /// `now`. Only what the camera can do is held.
    fn hold(&mut self, zoom: bool, now: Instant) {
        let Some(r) = self.rig().copied() else {
            return;
        };
        let aim = self.can_aim.then_some((r.pan, r.tilt));
        let zoom = (zoom && self.can_zoom).then_some(r.zoom);
        self.holding = (aim.is_some() || zoom.is_some()).then(|| Holding {
            aim,
            zoom,
            until: now.checked_add(RESTORE_WINDOW).unwrap_or(now),
            resend: false,
        });
    }

    /// Send the rig's pan and tilt again, and its zoom too if `zoom`, for
    /// what the camera can do. The zoom goes out even if it went before: a
    /// camera waking from its own sleep may have dropped it.
    fn resend(&mut self, zoom: bool, fx: &mut Effects, now: Instant) {
        let Some(r) = self.rig().copied() else {
            return;
        };
        let zoom = zoom && self.can_zoom;
        if zoom {
            self.last_zoom_sent = None;
        }
        let targets = Targets {
            pan_tilt: self.can_aim.then_some((r.pan, r.tilt)),
            zoom: zoom.then_some(r.zoom),
        };
        self.send_into(targets, fx, now);
    }

    fn send_into(&mut self, targets: Targets, fx: &mut Effects, now: Instant) {
        if self.connection != Connection::Up {
            return;
        }
        let mut wrote = false;
        if let Some((pan, tilt)) = targets.pan_tilt
            && let Ok(v) = Value::pan_tilt_from_degrees(pan, tilt)
        {
            fx.writes.push((Control::PanTiltAbsolute, v));
            wrote = true;
        }
        if let Some(zoom) = targets.zoom {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "zoom is clamped to the camera's small integer range"
            )]
            let z = zoom.round() as i64;
            if self.last_zoom_sent != Some(z) {
                fx.writes.push((Control::ZoomAbsolute, Value::Int(z)));
                self.last_zoom_sent = Some(z);
                wrote = true;
            }
        }
        if wrote {
            self.writes += 1;
            self.last_write = now;
        }
    }
}
