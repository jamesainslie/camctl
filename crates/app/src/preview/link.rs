//! The USB control link: pan, tilt and zoom over UVC, beside the video.
//!
//! Opening the link finds the camera on the bus by its USB identity and
//! reads where it points ([`camctl_core::probe`]). That blocks, with
//! retries, for as long as a camera that is still starting its stream
//! takes to answer, so it runs on a thread of its own and the result comes
//! back to the preview. Every transfer's result then says whether the link
//! still works; a dead one is dropped and opened again, a few times, with
//! a growing pause between tries.

use std::io;
use std::time::{Duration, Instant};

use camctl_core::health::{ControlHealth, Verdict, reconnect_delay};
use camctl_core::identity::UsbIdentity;
use camctl_core::motion::Speeds;
use camctl_core::pose_keeper::{Effects, Link};
use camctl_core::probe::{ProbeError, Probed, Retry, probe};
use camctl_core::{ControlQueue, QueueEvent, ReadOutcome, WriteOutcome, quirks};
use camctl_usb::{UsbError, UsbTransport};
use camctl_uvc::{CameraError, Control, TransportError};
use futures::channel::mpsc::UnboundedSender;
use futures::channel::oneshot;
use gpui_kit::{Context, Task, Window};

use super::view::{ZoomSlider, degrees};
use super::{Preview, Status, trace};

/// Top speeds for held input.
const SPEEDS: Speeds = Speeds {
    pan: 45.0,
    tilt: 35.0,
    zoom: 60.0,
    ramp_seconds: 0.25,
};
/// Tries at opening USB control before giving up (about 20 s in all, see
/// `reconnect_delay`): a re-enumerating camera takes a moment to return.
pub(super) const MAX_CONTROL_ATTEMPTS: u32 = 8;

type UsbCamera = camctl_uvc::Camera<UsbTransport>;

/// Why the control link could not be opened, or stopped working.
#[derive(Debug, thiserror::Error)]
pub(super) enum LinkError {
    /// No UVC camera with this identity is on the bus: it is still
    /// re-enumerating, say.
    #[error("{0} is not on the USB bus")]
    NotOnBus(UsbIdentity),
    /// The camera is there but could not be opened.
    #[error("could not open the camera over USB")]
    Open(#[source] UsbError),
    /// The camera opened but answered nothing.
    #[error("the camera did not answer")]
    NoAnswer(#[source] ProbeError),
    /// A working link started failing every transfer.
    #[error("the camera stopped answering")]
    Lost(#[source] CameraError),
    /// The link was dropped on purpose, to be opened afresh.
    #[error("{0}")]
    Reopened(String),
    /// The thread that opens the camera could not start, or died.
    #[error("could not start opening the camera")]
    Thread(#[source] io::Error),
}

impl From<UsbError> for LinkError {
    fn from(error: UsbError) -> Self {
        match error {
            UsbError::NotFound(identity) => LinkError::NotOnBus(identity),
            error => LinkError::Open(error),
        }
    }
}

/// The link as the user sees it.
#[derive(Debug, Clone, Copy)]
pub(super) enum LinkStatus<'a> {
    /// Nothing open and nothing being tried.
    Down,
    /// A try at opening the link is waiting or under way.
    Connecting,
    /// Working.
    Up,
    /// Every try failed; the last said why.
    GaveUp(&'a LinkError),
}

/// The bar's hint for the link as it stands.
pub(super) fn hint(status: LinkStatus<'_>) -> String {
    match status {
        LinkStatus::Up => {
            "drag to look · click to aim · scroll to zoom · ? for shortcuts".to_owned()
        }
        LinkStatus::Connecting => "reconnecting to the camera's controls…".to_owned(),
        LinkStatus::Down => "controls lost · choose Reconnect Camera in the menu".to_owned(),
        LinkStatus::GaveUp(error) => {
            format!("no camera controls: {error} · choose Reconnect Camera in the menu")
        }
    }
}

/// What to do after a failed try at a working link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    /// Try again: this is try `attempt` of [`MAX_CONTROL_ATTEMPTS`].
    Retry { attempt: u32 },
    /// That was the last try. The count starts over.
    GiveUp,
}

/// Failed tries at a working link, in a row.
#[derive(Debug, Default)]
pub(super) struct Attempts {
    failed: u32,
}

impl Attempts {
    /// How long to wait before the next try: none for the first.
    pub(super) fn delay(&self) -> Option<Duration> {
        self.failed.checked_sub(1).map(reconnect_delay)
    }

    /// Count one failed try.
    pub(super) fn fail(&mut self) -> Next {
        self.failed += 1;
        if self.failed >= MAX_CONTROL_ATTEMPTS {
            self.failed = 0;
            Next::GiveUp
        } else {
            Next::Retry {
                attempt: self.failed + 1,
            }
        }
    }

    /// A transfer worked, or a fresh start was asked for: earlier tries no
    /// longer count.
    pub(super) fn reset(&mut self) {
        self.failed = 0;
    }
}

/// What one control result says about the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Assessment {
    /// The transfer worked.
    Working,
    /// A write failed, but the link may still work. `answered` when the
    /// camera refused it (a stall) or it never left (a value that does
    /// not encode, a control the camera lacks): the camera did not move,
    /// and a read would get through. Not after a timeout or a failure in
    /// transit, where a read would most likely fail the same way.
    WriteFailed { control: Control, answered: bool },
    /// A read failed, but the link may still work.
    ReadFailed,
    /// The link is dead: drop it and open the camera again.
    Reconnect,
}

/// Note one control result in `health` and say what it means.
pub(super) fn assess(health: &mut ControlHealth, event: &QueueEvent) -> Assessment {
    let (verdict, failed, wrote) = match event {
        QueueEvent::Wrote(w) => (
            health.record(&w.result),
            w.result.is_err(),
            Some((w.control, w.result.as_ref().err().is_some_and(answered))),
        ),
        QueueEvent::Read(r) => (health.record(&r.result), r.result.is_err(), None),
    };
    match (failed, verdict, wrote) {
        (false, _, _) => Assessment::Working,
        (true, Verdict::Reconnect, _) => Assessment::Reconnect,
        (true, Verdict::Fine, Some((control, answered))) => {
            Assessment::WriteFailed { control, answered }
        }
        (true, Verdict::Fine, None) => Assessment::ReadFailed,
    }
}

/// Whether a failed transfer left the camera where it was and the link
/// able to carry a read: the camera refused it, or it was never sent.
fn answered(error: &CameraError) -> bool {
    match error {
        CameraError::Request { source, .. } => matches!(source, TransportError::Stall),
        CameraError::Unsupported(_) | CameraError::Value(_) => true,
        // Whatever else may come is not known to have reached the camera.
        _ => false,
    }
}

/// What to carry out of [`PoseKeeper::write_failed`]'s effects for a
/// write that failed: the read back only when the camera `answered` (see
/// [`Assessment::WriteFailed`]) and the stream is `live`. Before its first
/// frame a camera may still report the pose it slept in, which must not be
/// adopted, let alone kept, as the sync reads are not either.
///
/// [`PoseKeeper::write_failed`]: camctl_core::pose_keeper::PoseKeeper::write_failed
pub(super) fn read_back(mut fx: Effects, answered: bool, live: bool) -> Effects {
    if !(answered && live) {
        fx.reads.clear();
    }
    fx
}

/// Where the link is.
enum LinkState {
    /// Nothing open and nothing being tried: no USB camera, or closed.
    Down,
    /// A try at opening the link: waiting for its turn, or under way.
    /// Replacing the task cancels a try that has not started.
    Connecting {
        /// Held only to keep the try alive.
        _attempt: Task<()>,
    },
    /// A working link, as far as anyone knows.
    Up(ControlQueue),
    /// Every try failed. Reconnect Camera in the menu, or the Mac waking,
    /// tries afresh.
    GaveUp(LinkError),
}

/// The control side of a preview.
pub(super) struct ControlLink {
    state: LinkState,
    /// The camera's USB identity, when it has one: what to reopen when the
    /// link dies.
    pub(super) identity: Option<UsbIdentity>,
    /// Control results, tagged with the generation of the queue that sent
    /// them, so a dropped queue's late results are ignored.
    events: UnboundedSender<(u64, QueueEvent)>,
    generation: u64,
    health: ControlHealth,
    attempts: Attempts,
}

impl ControlLink {
    /// No link yet. Results from the queues it opens go to `events`.
    pub(super) fn new(events: UnboundedSender<(u64, QueueEvent)>) -> Self {
        ControlLink {
            state: LinkState::Down,
            identity: None,
            events,
            generation: 0,
            health: ControlHealth::default(),
            attempts: Attempts::default(),
        }
    }

    /// Whether a result tagged `generation` came from the current queue.
    pub(super) fn is_current(&self, generation: u64) -> bool {
        generation == self.generation
    }

    /// The queue, while the link is up.
    pub(super) fn queue(&self) -> Option<&ControlQueue> {
        match &self.state {
            LinkState::Up(queue) => Some(queue),
            _ => None,
        }
    }

    /// The link as the user sees it.
    pub(super) fn status(&self) -> LinkStatus<'_> {
        match &self.state {
            LinkState::Down => LinkStatus::Down,
            LinkState::Connecting { .. } => LinkStatus::Connecting,
            LinkState::Up(_) => LinkStatus::Up,
            LinkState::GaveUp(error) => LinkStatus::GaveUp(error),
        }
    }

    /// Take the queue out of a working link, which is then down. Results
    /// still on their way from it are ignored.
    fn take_queue(&mut self) -> Option<ControlQueue> {
        if !matches!(self.state, LinkState::Up(_)) {
            return None;
        }
        self.generation += 1;
        match std::mem::replace(&mut self.state, LinkState::Down) {
            LinkState::Up(queue) => Some(queue),
            _ => None,
        }
    }

    /// Put the link in `state`. A working queue it replaces is closed,
    /// abandoning what it has queued (a link being replaced is presumed
    /// dead), and never dropped, which would wait on the UI thread for a
    /// transfer in flight.
    fn replace(&mut self, state: LinkState) {
        if let Some(queue) = self.take_queue() {
            queue.close();
        }
        self.state = state;
    }

    /// Close the link for good: cancel a try under way, and let a working
    /// queue's worker send the writes already asked for (a move the user
    /// made, or the pose sent on sleep) and stop, without waiting for it
    /// (it may be in the middle of a transfer).
    pub(super) fn close(&mut self) {
        if let Some(queue) = self.take_queue() {
            queue.finish();
        }
        self.state = LinkState::Down;
    }
}

impl Drop for ControlLink {
    /// A preview dropped without `shut_down` (its window closed, say) must
    /// not wait on the UI thread for a transfer in flight either.
    fn drop(&mut self) {
        self.close();
    }
}

/// Find, open and probe the USB camera at `identity`. Blocking: run it on
/// a thread of its own.
fn open_link(identity: UsbIdentity) -> Result<(UsbCamera, Probed), LinkError> {
    let camera = camctl_usb::open_at(identity)?;
    let probed =
        probe(&camera, Retry::default(), std::thread::sleep).map_err(LinkError::NoAnswer)?;
    Ok((camera, probed))
}

/// [`open_link`] on a thread of its own. Dropping the future leaves the
/// thread to finish and drop what it opened, off every executor.
async fn open_off_thread(identity: UsbIdentity) -> Result<(UsbCamera, Probed), LinkError> {
    let (tx, rx) = oneshot::channel();
    std::thread::Builder::new()
        .name("camctl-open-controls".into())
        .spawn(move || {
            let _ = tx.send(open_link(identity));
        })
        .map_err(LinkError::Thread)?;
    rx.await.unwrap_or_else(|_| {
        Err(LinkError::Thread(io::Error::other(
            "the thread opening the camera stopped",
        )))
    })
}

impl Preview {
    /// Pair the preview device with its USB device and take over control.
    /// Opening and the first reads run on a thread of their own; a camera
    /// that is busy starting its stream can take a few hundred
    /// milliseconds to answer.
    ///
    /// After a failed try, the next waits a little longer, up to
    /// `MAX_CONTROL_ATTEMPTS` tries.
    pub(super) fn open_controls(&mut self, cx: &mut Context<Self>) {
        let Some(identity) = self.link.identity else {
            return;
        };
        if self.stream.is_closing() {
            return;
        }
        let delay = self.link.attempts.delay();
        let task = cx.spawn(async move |this, cx| {
            if let Some(delay) = delay {
                cx.background_executor().timer(delay).await;
            }
            let opened = open_off_thread(identity).await;
            let _ = this.update(cx, |this, cx| this.controls_opened(opened, cx));
        });
        // Nothing reaches here with the link up today; should anything,
        // the old queue is closed rather than dropped on this thread.
        self.link.replace(LinkState::Connecting { _attempt: task });
    }

    fn controls_opened(
        &mut self,
        opened: Result<(UsbCamera, Probed), LinkError>,
        cx: &mut Context<Self>,
    ) {
        if self.stream.is_closing() {
            return;
        }
        match opened {
            // The count of failed tries starts over only once a transfer on
            // the new link works (see `on_queue_event`): a link that opens
            // and then fails every write must not reopen forever.
            Ok((camera, probed)) => self.controls_ready(camera, &probed, cx),
            Err(error) => {
                trace(&format!(
                    "no USB control for this camera ({})",
                    crate::events::describe(&error)
                ));
                self.retry_controls(error, cx);
            }
        }
    }

    /// Count one failed try at a working control link and try again after
    /// a pause, or give up after `MAX_CONTROL_ATTEMPTS` in a row and say
    /// why in the bar.
    fn retry_controls(&mut self, error: LinkError, cx: &mut Context<Self>) {
        match self.link.attempts.fail() {
            Next::GiveUp => {
                trace(&format!(
                    "giving up on USB control after {MAX_CONTROL_ATTEMPTS} tries"
                ));
                self.link.replace(LinkState::GaveUp(error));
                cx.notify();
            }
            Next::Retry { attempt } => {
                trace(&format!(
                    "trying USB control again (try {attempt} of {MAX_CONTROL_ATTEMPTS})"
                ));
                self.open_controls(cx);
            }
        }
    }

    /// The control link is dead (the camera re-enumerated, say): drop it
    /// and open the camera again. Input meanwhile moves nothing.
    fn lose_controls(&mut self, error: LinkError, cx: &mut Context<Self>) {
        let Some(queue) = self.link.take_queue() else {
            return;
        };
        trace(&format!(
            "USB control lost ({}); reconnecting",
            crate::events::describe(&error)
        ));
        self.keeper.link_lost();
        // The worker may be mid-transfer: it stops on its own.
        queue.close();
        self.retry_controls(error, cx);
        cx.notify();
    }

    /// Reopen USB control whether or not it seems to work: after the Mac
    /// wakes, a handle may be dead before any transfer has said so. This
    /// is a fresh start, not a failure, so earlier tries are forgotten.
    pub fn reconnect_controls(&mut self, why: &str, cx: &mut Context<Self>) {
        self.link.attempts.reset();
        if self.link.queue().is_some() {
            self.lose_controls(LinkError::Reopened(why.to_owned()), cx);
        } else if self.link.identity.is_some()
            && !matches!(self.link.state, LinkState::Connecting { .. })
        {
            self.open_controls(cx);
        }
    }

    /// A link opened: hand the camera to a control queue, and let the
    /// keeper aim it where it should point.
    fn controls_ready(&mut self, camera: UsbCamera, probed: &Probed, cx: &mut Context<Self>) {
        let Some(identity) = self.link.identity else {
            return;
        };
        let quirks = quirks::quirks(identity.vendor_id, identity.product_id);
        let was = self.keeper.sleep_state();
        let fx = self.keeper.controls_ready(
            Link {
                rig: probed.rig(quirks.pan),
                speeds: SPEEDS,
                fov: quirks.fov,
                can_aim: probed.can_aim(),
                can_zoom: probed.can_zoom(),
                sleep_tilt: quirks.sleep_tilt,
            },
            self.status == Status::Live,
            Instant::now(),
        );
        if let Some(pose) = super::restoring(was, self.keeper.remembered()) {
            trace(&format!(
                "restoring pan {} tilt {} zoom {}",
                degrees(pose.pan),
                degrees(pose.tilt),
                pose.zoom.round()
            ));
        }
        // Opened again after the link died: the new slider replaces the
        // old one and its subscription.
        let rig = self.keeper.rig().copied();
        self.zoom = match rig {
            Some(rig) if self.keeper.can_zoom() => {
                Some(ZoomSlider::new(&rig, probed.zoom_step(), cx))
            }
            _ => None,
        };
        self.link.health = ControlHealth::default();
        // A working queue is closed before the new one's generation is
        // taken, so the new one's results count and the old one's do not.
        self.link.replace(LinkState::Down);
        self.link.generation += 1;
        let generation = self.link.generation;
        let events = self.link.events.clone();
        let queue = ControlQueue::spawn(camera, move |event| {
            if let QueueEvent::Wrote(w) = &event
                && let Err(e) = &w.result
            {
                trace(&format!(
                    "{} = {} failed: {}",
                    w.control.key(),
                    w.value.display(w.control),
                    crate::events::describe(e)
                ));
            }
            let _ = events.unbounded_send((generation, event));
        });
        self.link.state = LinkState::Up(queue);
        trace("controls ready");
        // The keeper's writes belong on the new link, so they go now.
        let _ = self.run_effects(fx, cx);
        cx.notify();
    }

    /// Adopt positions the camera reports, unless the user moved it since
    /// the read was asked for, or is moving it now.
    ///
    /// Every result also says whether the control link still works; a dead
    /// one is reopened. A write that failed on a link that still works
    /// leaves the rig where the write was meant to send the camera, so the
    /// camera is read back at once and the readout follows it.
    pub(super) fn on_queue_event(
        &mut self,
        event: QueueEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match assess(&mut self.link.health, &event) {
            // A working link: failed tries before it no longer count.
            Assessment::Working => self.link.attempts.reset(),
            Assessment::Reconnect => {
                let (QueueEvent::Wrote(WriteOutcome {
                    result: Err(error), ..
                })
                | QueueEvent::Read(ReadOutcome {
                    result: Err(error), ..
                })) = event
                else {
                    return;
                };
                self.lose_controls(LinkError::Lost(error), cx);
                return;
            }
            Assessment::WriteFailed { control, answered } => {
                let fx = read_back(self.keeper.write_failed(control), answered, self.is_live());
                let _ = self.run_effects(fx, cx);
            }
            Assessment::ReadFailed => {}
        }
        let QueueEvent::Read(read) = event else {
            return;
        };
        let Ok(value) = &read.result else {
            return;
        };
        let fx = self.keeper.read(read.control, value, self.input.ticking);
        if let Some(control) = self.run_effects(fx, cx) {
            if control == Control::ZoomAbsolute {
                self.sync_slider(window, cx);
            }
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use camctl_core::health::{ControlHealth, reconnect_delay};
    use camctl_core::identity::UsbIdentity;
    use camctl_core::pose::Pose;
    use camctl_core::pose_keeper::Effects;
    use camctl_core::probe::ProbeError;
    use camctl_core::{ControlQueue, QueueEvent};
    use camctl_core::{ReadOutcome, WriteOutcome};
    use camctl_uvc::{
        Camera, CameraError, Control, Request, RequestCode, Transport, TransportError, Value,
        ValueError, parse_configuration,
    };
    use futures::channel::mpsc::unbounded;

    use super::{
        Assessment, Attempts, ControlLink, LinkError, LinkState, LinkStatus, MAX_CONTROL_ATTEMPTS,
        Next, assess, hint, read_back,
    };

    const TINY2_LITE: &[u8] =
        include_bytes!("../../../uvc/tests/fixtures/obsbot-tiny-2-lite-config.bin");

    /// Records every transfer, then holds it until the test opens the
    /// gate. The worker drops `alive` when it exits, which the test sees
    /// as a disconnected channel.
    struct Gated {
        attempts: Arc<Mutex<Vec<&'static str>>>,
        started: Mutex<mpsc::Sender<()>>,
        gate: Mutex<mpsc::Receiver<()>>,
        #[expect(dead_code, reason = "held for its drop")]
        alive: mpsc::Sender<()>,
    }

    impl Gated {
        fn hold(&self, kind: &'static str) -> Result<(), TransportError> {
            self.attempts.lock().expect("attempts lock").push(kind);
            let _ = self.started.lock().expect("started lock").send(());
            self.gate
                .lock()
                .expect("gate lock")
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| TransportError::Timeout)
        }
    }

    impl Transport for Gated {
        fn control_in(&self, _req: &Request) -> Result<Vec<u8>, TransportError> {
            self.hold("read")?;
            Ok(vec![42, 0])
        }
        fn control_out(&self, _req: &Request, _data: &[u8]) -> Result<(), TransportError> {
            self.hold("write")
        }
    }

    /// A working link whose first zoom write is in flight, held at the
    /// gate, with a gain write queued behind it.
    struct Busy {
        link: ControlLink,
        attempts: Arc<Mutex<Vec<&'static str>>>,
        open: mpsc::Sender<()>,
        exited: mpsc::Receiver<()>,
    }

    fn busy() -> Busy {
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let (open, gate) = mpsc::channel();
        let (started_tx, started) = mpsc::channel();
        let (alive, exited) = mpsc::channel();
        let camera = Camera::new(
            parse_configuration(TINY2_LITE).expect("the Tiny 2 Lite fixture parses"),
            Gated {
                attempts: attempts.clone(),
                started: Mutex::new(started_tx),
                gate: Mutex::new(gate),
                alive,
            },
        );
        let (events, _) = unbounded();
        let mut link = ControlLink::new(events);
        link.state = LinkState::Up(ControlQueue::spawn(camera, |_| {}));
        let queue = link.queue().expect("the link is up");
        queue.set(Control::ZoomAbsolute, Value::Int(1));
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        queue.set(Control::Gain, Value::Int(3));
        Busy {
            link,
            attempts,
            open,
            exited,
        }
    }

    #[test]
    fn closing_a_working_link_delivers_its_writes_without_waiting() {
        let mut b = busy();
        b.link.close();
        assert!(matches!(b.link.status(), LinkStatus::Down));
        assert_eq!(
            b.exited.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "close returns while the transfer is in flight"
        );
        b.open.send(()).unwrap();
        b.open.send(()).unwrap();
        assert_eq!(
            b.exited.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(
            *b.attempts.lock().unwrap(),
            ["write", "write"],
            "the queued write still goes out"
        );
    }

    #[test]
    fn replacing_a_working_link_abandons_it_without_waiting() {
        let mut b = busy();
        b.link.replace(LinkState::Down);
        assert_eq!(
            b.exited.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "replacing returns while the transfer is in flight"
        );
        b.open.send(()).unwrap();
        assert_eq!(
            b.exited.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert_eq!(*b.attempts.lock().unwrap(), ["write"]);
    }

    fn failed(source: TransportError) -> CameraError {
        CameraError::Request {
            control: Control::PanTiltAbsolute,
            code: RequestCode::SetCur,
            source,
        }
    }

    fn wrote(control: Control, result: Result<(), CameraError>) -> QueueEvent {
        QueueEvent::Wrote(WriteOutcome {
            control,
            value: Value::Int(1),
            result,
        })
    }

    fn read(result: Result<Value, CameraError>) -> QueueEvent {
        QueueEvent::Read(ReadOutcome {
            control: Control::ZoomAbsolute,
            result,
        })
    }

    #[test]
    fn the_first_try_goes_at_once_and_later_ones_back_off() {
        let mut attempts = Attempts::default();
        assert_eq!(attempts.delay(), None);
        assert_eq!(attempts.fail(), Next::Retry { attempt: 2 });
        assert_eq!(attempts.delay(), Some(reconnect_delay(0)));
        assert_eq!(attempts.fail(), Next::Retry { attempt: 3 });
        assert_eq!(attempts.delay(), Some(reconnect_delay(1)));
    }

    #[test]
    fn tries_give_up_after_the_last_and_then_start_over() {
        let mut attempts = Attempts::default();
        for attempt in 2..=MAX_CONTROL_ATTEMPTS {
            assert_eq!(attempts.fail(), Next::Retry { attempt });
        }
        assert_eq!(attempts.fail(), Next::GiveUp);
        assert_eq!(attempts.delay(), None, "a fresh start goes at once");
        assert_eq!(attempts.fail(), Next::Retry { attempt: 2 });
    }

    #[test]
    fn a_working_transfer_forgets_failed_tries() {
        let mut attempts = Attempts::default();
        let _ = attempts.fail();
        let _ = attempts.fail();
        attempts.reset();
        assert_eq!(attempts.delay(), None);
        assert_eq!(attempts.fail(), Next::Retry { attempt: 2 });
    }

    #[test]
    fn results_say_whether_the_link_works() {
        let mut health = ControlHealth::default();
        assert_eq!(
            assess(&mut health, &wrote(Control::ZoomAbsolute, Ok(()))),
            Assessment::Working
        );
        assert_eq!(
            assess(&mut health, &read(Ok(Value::Int(3)))),
            Assessment::Working
        );
    }

    #[test]
    fn a_failed_write_is_named_so_it_can_be_read_back() {
        let mut health = ControlHealth::default();
        let event = wrote(Control::ZoomAbsolute, Err(failed(TransportError::Stall)));
        assert_eq!(
            assess(&mut health, &event),
            Assessment::WriteFailed {
                control: Control::ZoomAbsolute,
                answered: true
            }
        );
        let event = read(Err(failed(TransportError::Stall)));
        assert_eq!(assess(&mut health, &event), Assessment::ReadFailed);
    }

    #[test]
    fn only_a_write_the_camera_answered_or_never_got_is_read_back() {
        let mut health = ControlHealth::default();
        let mut answered =
            |error| match assess(&mut health, &wrote(Control::ZoomAbsolute, Err(error))) {
                Assessment::WriteFailed { answered, .. } => answered,
                other => panic!("{other:?}"),
            };
        // The camera refused it, or it never left: the camera did not move.
        assert!(answered(failed(TransportError::Stall)));
        assert!(answered(CameraError::Value(ValueError::NotASwitch(2))));
        assert!(answered(CameraError::Unsupported(Control::ZoomAbsolute)));
        // Lost in transit: a read would most likely be lost too.
        assert!(!answered(failed(TransportError::Timeout)));
        assert!(!answered(failed(TransportError::Other("busy".into()))));
    }

    fn reading_back() -> Effects {
        Effects {
            reads: vec![Control::PanTiltAbsolute],
            persist: Some(Pose {
                pan: 1.0,
                tilt: 2.0,
                zoom: 3.0,
            }),
            ..Effects::default()
        }
    }

    #[test]
    fn a_failed_write_is_read_back_only_from_a_live_camera_that_answered() {
        assert_eq!(read_back(reading_back(), true, true), reading_back());
        // Before its first frame a camera may report the pose it slept in.
        let fx = read_back(reading_back(), true, false);
        assert!(fx.reads.is_empty());
        assert_eq!(fx.persist, reading_back().persist, "the rest stands");
        // A read after a timeout costs another timeout.
        assert!(read_back(reading_back(), false, true).reads.is_empty());
    }

    #[test]
    fn a_dead_link_asks_for_a_reconnect() {
        let mut health = ControlHealth::default();
        let gone = wrote(
            Control::PanTiltAbsolute,
            Err(failed(TransportError::Disconnected)),
        );
        assert_eq!(assess(&mut health, &gone), Assessment::Reconnect);
        let timeout = || read(Err(failed(TransportError::Timeout)));
        assert_eq!(assess(&mut health, &timeout()), Assessment::ReadFailed);
        assert_eq!(assess(&mut health, &timeout()), Assessment::ReadFailed);
        assert_eq!(assess(&mut health, &timeout()), Assessment::Reconnect);
    }

    #[test]
    fn usb_errors_say_whether_the_camera_was_on_the_bus() {
        let identity = UsbIdentity {
            location: 0x0012_2400,
            vendor_id: 0x3564,
            product_id: 0xfef9,
        };
        let error = LinkError::from(camctl_usb::UsbError::NotFound(identity));
        assert!(matches!(error, LinkError::NotOnBus(id) if id == identity));
        assert_eq!(
            error.to_string(),
            "3564:fef9 at 0x00122400 is not on the USB bus"
        );
    }

    #[test]
    fn the_hint_follows_the_link() {
        assert_eq!(
            hint(LinkStatus::Up),
            "drag to look · click to aim · scroll to zoom · ? for shortcuts"
        );
        assert_eq!(
            hint(LinkStatus::Connecting),
            "reconnecting to the camera's controls…"
        );
        assert_eq!(
            hint(LinkStatus::Down),
            "controls lost · choose Reconnect Camera in the menu"
        );
    }

    #[test]
    fn giving_up_says_why_and_what_to_do() {
        let error = LinkError::NoAnswer(ProbeError::NoAnswer {
            control: Control::PanTiltAbsolute,
            source: failed(TransportError::Timeout),
        });
        assert_eq!(
            hint(LinkStatus::GaveUp(&error)),
            "no camera controls: the camera did not answer · choose Reconnect Camera in the menu"
        );
    }
}
