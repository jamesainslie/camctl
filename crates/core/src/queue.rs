//! Control writes off the UI thread, latest value wins.
//!
//! A slider drag or a held key asks for far more writes than a USB control
//! pipe should carry. Each control keeps only its newest requested value;
//! one worker thread sends whatever is pending, so a burst collapses to the
//! write in flight plus the final value. Reads queue the same way and run
//! after the pending writes, so they see the result.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{JoinHandle, ThreadId};

use camctl_uvc::{Camera, CameraError, Control, Transport, Value, ValueError};

/// Requested values not yet written, at most one per control, in the order
/// of each control's latest request. That keeps dependent writes in the
/// order they were asked for: auto focus off, then a manual focus, say.
#[derive(Debug, Default)]
pub struct Pending {
    writes: Vec<(Control, Value)>,
    reads: Vec<Control>,
}

impl Pending {
    /// Request `value` for `control`, replacing any earlier pending value
    /// and moving the control to the back.
    pub fn insert(&mut self, control: Control, value: Value) {
        self.writes.retain(|&(c, _)| c != control);
        self.writes.push((control, value));
    }

    /// Take everything pending, oldest request first.
    pub fn drain(&mut self) -> Vec<(Control, Value)> {
        std::mem::take(&mut self.writes)
    }

    /// Ask for a read of `control`; repeated requests collapse.
    pub fn request_read(&mut self, control: Control) {
        if !self.reads.contains(&control) {
            self.reads.push(control);
        }
    }

    /// Take the requested reads.
    pub fn drain_reads(&mut self) -> Vec<Control> {
        std::mem::take(&mut self.reads)
    }

    /// Whether nothing is waiting, neither writes nor reads.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty() && self.reads.is_empty()
    }
}

/// What happened to one write.
#[derive(Debug)]
pub struct WriteOutcome {
    /// The control written.
    pub control: Control,
    /// The value sent.
    pub value: Value,
    /// Whether the camera took it.
    pub result: Result<(), CameraError>,
}

/// What one read returned.
#[derive(Debug)]
pub struct ReadOutcome {
    /// The control read.
    pub control: Control,
    /// Its current value, or why the read failed.
    pub result: Result<Value, CameraError>,
}

/// Reported by the worker after each write or read.
#[derive(Debug)]
pub enum QueueEvent {
    /// A write finished.
    Wrote(WriteOutcome),
    /// A read finished.
    Read(ReadOutcome),
}

/// How far the worker has been told to stop, in [`Shared::stop`].
const RUNNING: u8 = 0;
/// Send the writes still queued, read nothing more, then exit.
const FINISHING: u8 = 1;
/// Send nothing more after the transfer in flight.
const ABANDONED: u8 = 2;

#[derive(Debug, Default)]
struct Shared {
    pending: Mutex<Pending>,
    ready: Condvar,
    /// [`RUNNING`] until the queue is finished, closed or dropped; it only
    /// ever rises. The worker reads it before every transfer, outside the
    /// lock, so an abandoned batch stops after the transfer in flight.
    stop: AtomicU8,
}

impl Shared {
    /// Tell the worker to stop, `how` being [`FINISHING`] or
    /// [`ABANDONED`].
    fn stop(&self, how: u8) {
        self.stop.fetch_max(how, Ordering::AcqRel);
        // Take the lock before notifying: a worker that read the flag as
        // unset is then already waiting, so it cannot miss the wakeup.
        drop(self.pending.lock().unwrap_or_else(PoisonError::into_inner));
        self.ready.notify_one();
    }

    fn stopping(&self) -> u8 {
        self.stop.load(Ordering::Acquire)
    }
}

/// Owns a camera on a worker thread and applies requested values to it.
#[derive(Debug)]
pub struct ControlQueue {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl ControlQueue {
    /// Move `camera` onto a worker thread. `on_event` runs on that thread
    /// after each write and read.
    ///
    /// # Panics
    ///
    /// If the OS cannot create a thread.
    pub fn spawn<T, F>(camera: Camera<T>, on_event: F) -> ControlQueue
    where
        T: Transport + Send + 'static,
        F: Fn(QueueEvent) + Send + 'static,
    {
        let shared = Arc::new(Shared::default());
        let worker_shared = shared.clone();
        let worker = std::thread::Builder::new()
            .name("camctl-controls".into())
            .spawn(move || run(&worker_shared, &camera, &on_event))
            .expect("spawning a thread only fails when the OS is out of resources");
        ControlQueue {
            shared,
            worker: Some(worker),
        }
    }

    /// Request `value` for `control`. Returns at once.
    pub fn set(&self, control: Control, value: Value) {
        self.shared
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(control, value);
        self.shared.ready.notify_one();
    }

    /// Read `control` once the pending writes are done; the value arrives
    /// as a [`QueueEvent::Read`]. Returns at once.
    pub fn read(&self, control: Control) {
        self.shared
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .request_read(control);
        self.shared.ready.notify_one();
    }

    /// Aim the camera: pan and tilt in degrees, camera sign, sent as
    /// [`Control::PanTiltAbsolute`]. Returns at once.
    ///
    /// # Errors
    ///
    /// [`ValueError::BadDegrees`] when either angle is not finite or does
    /// not fit the control; nothing is queued then.
    pub fn aim_degrees(&self, pan: f64, tilt: f64) -> Result<(), ValueError> {
        self.set(
            Control::PanTiltAbsolute,
            Value::pan_tilt_from_degrees(pan, tilt)?,
        );
        Ok(())
    }

    /// Zoom to `z` in the camera's units, sent as
    /// [`Control::ZoomAbsolute`]. Returns at once.
    pub fn zoom(&self, z: i64) {
        self.set(Control::ZoomAbsolute, Value::Int(z));
    }

    /// Stop the worker without waiting for it, abandoning what is queued:
    /// for a link that no longer works, and for callers that must not
    /// block, such as an async executor's thread.
    ///
    /// The worker finishes the transfer in flight, if any, sends nothing
    /// more (not even the rest of a batch it already took), and exits on
    /// its own, releasing the camera; `on_event` may run once more for that
    /// last transfer. Dropping the queue does the same but waits for the
    /// worker to exit, up to one transfer's timeout. To deliver the writes
    /// already asked for, use [`ControlQueue::finish`].
    pub fn close(mut self) {
        self.detach(ABANDONED);
    }

    /// Stop the worker without waiting for it, once every write already
    /// asked for has gone out: for a working link that is being let go,
    /// so a move the user made (or the pose sent on sleep) still reaches
    /// the camera.
    ///
    /// Reads still queued are skipped, as no one is left to take their
    /// results. The worker sends the pending writes (at most one per
    /// control), then exits on its own, releasing the camera; `on_event`
    /// runs for each of those writes. On a dead link each can take a
    /// transfer's timeout, all of it on the worker's thread.
    pub fn finish(mut self) {
        self.detach(FINISHING);
    }

    /// Tell the worker to stop `how`, and detach it, so the `Drop` that
    /// runs next has nothing to join or signal.
    fn detach(&mut self, how: u8) {
        self.shared.stop(how);
        drop(self.worker.take());
    }

    /// The worker's thread id while it runs.
    #[must_use]
    pub fn worker_id(&self) -> Option<ThreadId> {
        self.worker.as_ref().map(|w| w.thread().id())
    }
}

impl Drop for ControlQueue {
    /// Stops the worker, abandoning what is queued as
    /// [`ControlQueue::close`] does, and waits for it to exit, which takes
    /// up to one transfer's timeout when a transfer is in flight. Use
    /// [`ControlQueue::close`] or [`ControlQueue::finish`] where blocking
    /// is not allowed.
    fn drop(&mut self) {
        // Already closed or finished: the worker is on its own.
        let Some(worker) = self.worker.take() else {
            return;
        };
        self.shared.stop(ABANDONED);
        // A panic in the worker is already reported by the panic hook;
        // there is nothing more to do with it while dropping.
        let _ = worker.join();
    }
}

fn run<T: Transport>(shared: &Shared, camera: &Camera<T>, on_event: &dyn Fn(QueueEvent)) {
    loop {
        let (writes, reads, last) = {
            let mut pending = shared
                .ready
                .wait_while(
                    shared
                        .pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner),
                    |p| p.is_empty() && shared.stopping() == RUNNING,
                )
                .unwrap_or_else(PoisonError::into_inner);
            match shared.stopping() {
                RUNNING => (pending.drain(), pending.drain_reads(), false),
                // The last batch: the writes, and no reads.
                FINISHING => (pending.drain(), Vec::new(), true),
                _ => return,
            }
        };
        // Each transfer can take a full timeout on a dead link, so check
        // before every one rather than once per batch.
        for (control, value) in writes {
            if shared.stopping() == ABANDONED {
                return;
            }
            let result = camera.set(control, value);
            on_event(QueueEvent::Wrote(WriteOutcome {
                control,
                value,
                result,
            }));
        }
        if last {
            return;
        }
        for control in reads {
            // Finishing or abandoned, nobody wants the value.
            if shared.stopping() != RUNNING {
                break;
            }
            let result = camera.get(control);
            on_event(QueueEvent::Read(ReadOutcome { control, result }));
        }
    }
}
