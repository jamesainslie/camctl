//! The AVFoundation side: devices, permission, and a capture session that
//! keeps only the newest frame.
//!
//! # Threads
//!
//! A [`Session`] stays on the thread that owns it (it is not `Send`) and
//! hops to its own serial capture queue for the blocking calls.
//! [`Session::open`] builds one entirely on that queue and hands it back as
//! a [`Pending`], which may cross threads but becomes a `Session` only on
//! the main thread.
//!
//! Every value that carries AVFoundation objects to another thread
//! (`SessionOnQueue`, `SourceToQueue`, [`Pending`]) is `Send` for the same
//! reasons, taken from Apple's documented rules:
//!
//! 1. The capture classes used here (`AVCaptureSession`,
//!    `AVCaptureDevice`, `AVCaptureDeviceInput`,
//!    `AVCaptureVideoDataOutput`) are not bound to a thread. Their headers
//!    mark none of them main-thread-only, and Apple's documentation for
//!    `startRunning` says to set up and start a session on a serial queue
//!    rather than the main queue, as its `AVCam` sample does.
//! 2. Apple does not document them as safe to use from two threads at
//!    once, so camctl never does: each is used by one thread or queue at a
//!    time, and every hand-off goes through `dispatch_async` or
//!    `dispatch_sync`, which order everything the sender did before
//!    everything the receiver does.
//! 3. An `AVCaptureDevice` is shared by every session on that camera.
//!    `lockForConfiguration` gives exclusive access against other
//!    applications, not against other threads of this one, so camctl
//!    serializes its own configuration changes of each camera with a
//!    per-camera mutex (see `exclusively`).
//! 4. Retain and release are atomic, so a retain may be taken and released
//!    on any thread.

use std::collections::HashMap;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use block2::RcBlock;
use camctl_uvc::UsbIdentity;
use dispatch2::{
    DispatchObject, DispatchQueue, DispatchQueueAttr, DispatchRetained, dispatch_get_specific,
};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, MainThreadMarker, define_class, msg_send, sel};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureConnection, AVCaptureDevice, AVCaptureDeviceDiscoverySession,
    AVCaptureDeviceFormat, AVCaptureDeviceInput, AVCaptureDevicePosition,
    AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeExternal, AVCaptureInput,
    AVCaptureOutput, AVCaptureSession, AVCaptureSessionPresetInputPriority,
    AVCaptureVideoDataOutput, AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaTypeVideo,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::{CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetDimensions};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

use crate::policy::{Candidate, Encoding, Want, choose};
use crate::slot::LatestSlot;

/// Why capture could not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CaptureError {
    /// The user has not granted camera access (see [`authorization`]).
    #[error("camera access has not been granted")]
    NotAuthorized,
    /// No connected camera has the unique ID asked for.
    #[error("the camera is not connected")]
    NotConnected,
    /// AVFoundation could not open the camera; carries its reason.
    #[error("the camera could not be opened: {0}")]
    Input(String),
    /// The capture session would not take the camera or the video output.
    #[error("the capture session refused the camera or the video output")]
    Session,
    /// The camera would not stream the chosen format; carries the reason.
    #[error("the camera refused the format: {0}")]
    Configure(String),
    /// The open was cancelled (its [`OpenHandle`] was dropped or
    /// cancelled) before it finished.
    #[error("the camera open was cancelled")]
    Cancelled,
}

/// One captured frame: an IOSurface-backed 420f `CVPixelBuffer`.
///
/// A frame may move to another thread:
///
/// ```
/// fn send<T: Send>() {}
/// send::<camctl_capture::Frame>();
/// ```
#[derive(Debug, Clone)]
pub struct Frame(CFRetained<CVPixelBuffer>);

// SAFETY: a `Frame` owns one retain of a CVPixelBuffer, a CoreFoundation
// object whose retain and release are atomic, so the retain may be moved
// to and released on any thread. A clone sent elsewhere shares the buffer
// with this one, so this also relies on CoreVideo's own operations on a
// buffer (reading its size and format, its attachments, and its
// base-address lock count) being safe to call from several threads at
// once. Apple hands one IOSurface-backed buffer to several threads as a
// matter of course (the capture queue makes it, the renderer reads it),
// but does not document attachment changes or the lock count as
// internally synchronized. camctl never changes either: it reads the size
// and format, which are fixed when the buffer is made, and hands the
// buffer to GPUI's renderer, which reads it. The pixels themselves are
// only reached through the base address, a raw pointer whose use is the
// reader's or writer's own unsafe obligation, and AVFoundation's buffer
// pool reuses a buffer only once every retain on it is released.
unsafe impl Send for Frame {}

impl Frame {
    /// The pixel buffer, borrowed for as long as the frame lives. Retain it
    /// (`CFRetained::from`) to keep it longer.
    #[must_use]
    pub fn pixel_buffer(&self) -> &CVPixelBuffer {
        &self.0
    }

    /// The pixel buffer, owned: what GPUI's `surface` element takes.
    #[must_use]
    pub fn into_pixel_buffer(self) -> CFRetained<CVPixelBuffer> {
        self.0
    }

    /// Width and height, in pixels.
    #[must_use]
    pub fn size(&self) -> (usize, usize) {
        (
            CVPixelBufferGetWidth(&self.0),
            CVPixelBufferGetHeight(&self.0),
        )
    }
}

/// Camera permission, as macOS reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authorization {
    /// The user has not been asked yet.
    NotDetermined,
    /// A policy (parental controls, MDM) forbids camera access.
    Restricted,
    /// The user said no.
    Denied,
    /// camctl may use the camera.
    Authorized,
}

fn video() -> &'static objc2_av_foundation::AVMediaType {
    // SAFETY: an AVFoundation constant, always present on macOS.
    unsafe { AVMediaTypeVideo }.expect("AVMediaTypeVideo exists on macOS")
}

/// Whether camctl may use the camera.
#[must_use]
pub fn authorization() -> Authorization {
    // SAFETY: a class method with a valid media type.
    let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(video()) };
    match status {
        AVAuthorizationStatus::Authorized => Authorization::Authorized,
        AVAuthorizationStatus::Denied => Authorization::Denied,
        AVAuthorizationStatus::Restricted => Authorization::Restricted,
        _ => Authorization::NotDetermined,
    }
}

/// Ask for camera access. `done` runs on an arbitrary queue.
pub fn request_access(done: impl Fn(bool) + Send + Sync + 'static) {
    let block = RcBlock::new(move |granted: Bool| done(granted.as_bool()));
    // SAFETY: the block is copied by AVFoundation and called once.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(video(), &block) };
}

/// A video capture device.
#[derive(Debug, Clone)]
pub struct Device {
    inner: Retained<AVCaptureDevice>,
    /// AVFoundation's unique ID; for UVC cameras it encodes the USB location
    /// and VID/PID (see [`Device::usb_identity`]).
    pub unique_id: String,
    /// The name macOS shows for the camera.
    pub name: String,
}

impl Device {
    fn from_av(inner: Retained<AVCaptureDevice>) -> Device {
        // SAFETY: property reads on a live device.
        let (unique_id, name) = unsafe { (inner.uniqueID(), inner.localizedName()) };
        Device {
            unique_id: unique_id.to_string(),
            name: name.to_string(),
            inner,
        }
    }

    /// The key of this camera's lock in [`CONFIGURING`]: its unique ID,
    /// read from AVFoundation rather than the public field, which a caller
    /// could change, so every `Device` for one camera shares one lock.
    fn configuring_key(&self) -> String {
        // SAFETY: a property read on a live device.
        unsafe { self.inner.uniqueID() }.to_string()
    }

    /// The USB camera's identity read from its unique ID, or `None` for a
    /// camera that is not on USB.
    #[must_use]
    pub fn usb_identity(&self) -> Option<UsbIdentity> {
        UsbIdentity::from_unique_id(&self.unique_id)
    }

    /// USB or built-in, from the shape of its unique ID.
    #[must_use]
    pub fn kind(&self) -> DeviceKind {
        if self.usb_identity().is_some() {
            DeviceKind::Usb
        } else {
            DeviceKind::BuiltIn
        }
    }

    /// Whether another app is streaming from it right now.
    #[must_use]
    pub fn in_use_by_another_app(&self) -> bool {
        // SAFETY: a property read on a live device.
        unsafe { self.inner.isInUseByAnotherApplication() }
    }

    /// The formats the device offers, with their policy description.
    #[must_use]
    pub fn candidates(&self) -> Vec<Candidate> {
        self.formats().into_iter().map(|(_, c)| c).collect()
    }

    fn formats(&self) -> Vec<(Retained<AVCaptureDeviceFormat>, Candidate)> {
        let kind = self.kind();
        // SAFETY: a property read on a live device.
        let formats = unsafe { self.inner.formats() };
        formats
            .iter()
            .map(|format| {
                let candidate = candidate_of(&format, kind);
                (format, candidate)
            })
            .collect()
    }
}

/// The policy's description of one of a device's formats.
fn candidate_of(format: &AVCaptureDeviceFormat, kind: DeviceKind) -> Candidate {
    // SAFETY: a property read on a live format.
    let desc = unsafe { format.formatDescription() };
    // SAFETY: field reads on a live video format description.
    let (subtype, dims) = unsafe {
        (
            desc.media_sub_type(),
            CMVideoFormatDescriptionGetDimensions(&desc),
        )
    };
    let max_fps = rate_ranges(format)
        .iter()
        .map(|r| r.max_fps)
        .fold(0.0, f64::max);
    Candidate {
        encoding: encoding_of(subtype, kind),
        width: u32::try_from(dims.width).unwrap_or(0),
        height: u32::try_from(dims.height).unwrap_or(0),
        max_fps,
    }
}

/// One of a format's supported frame rate ranges, read out of AVFoundation.
#[derive(Debug, Clone, Copy)]
struct RateRange {
    min_fps: f64,
    max_fps: f64,
    /// The frame duration at `max_fps`, exactly as the device lists it.
    min_duration: CMTime,
}

fn rate_ranges(format: &AVCaptureDeviceFormat) -> Vec<RateRange> {
    // SAFETY: a property read on a live format.
    let ranges = unsafe { format.videoSupportedFrameRateRanges() };
    ranges
        .iter()
        .map(|r| {
            // SAFETY: property reads on a live frame rate range.
            let (min_fps, max_fps, min_duration) =
                unsafe { (r.minFrameRate(), r.maxFrameRate(), r.minFrameDuration()) };
            RateRange {
                min_fps,
                max_fps,
                min_duration,
            }
        })
        .collect()
}

/// Where a camera's frames come from, which decides what a format costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    /// A USB (UVC) camera.
    Usb,
    /// The Mac's own camera, fed by its image signal processor.
    BuiltIn,
}

/// How frames of a format with this media subtype `FourCC` arrive.
///
/// macOS hides a UVC camera's compression: its MJPEG and H.264 modes are
/// listed as `420v`, already decoded, while true raw modes keep their own
/// subtype (`yuvs` for YUY2). For the built-in camera `420v` is native.
#[must_use]
pub fn encoding_of(subtype: u32, kind: DeviceKind) -> Encoding {
    match (&subtype.to_be_bytes(), kind) {
        (b"yuvs" | b"2vuy" | b"yuv2", _) | (b"420v" | b"420f", DeviceKind::BuiltIn) => {
            Encoding::Uncompressed
        }
        (b"420v" | b"420f" | b"dmb1" | b"jpeg" | b"mjpa" | b"mjpb", DeviceKind::Usb) => {
            Encoding::Mjpeg
        }
        _ => Encoding::Other,
    }
}

/// The names of the notifications AVFoundation posts, on the default
/// `NSNotificationCenter` with the device as the object, when a camera is
/// connected and disconnected: `(connected, disconnected)`. A camera that
/// re-enumerates (after the Mac sleeps, say) posts both.
#[must_use]
pub fn device_notifications() -> (&'static NSString, &'static NSString) {
    // SAFETY: AVFoundation constants, always present on macOS.
    unsafe {
        (
            objc2_av_foundation::AVCaptureDeviceWasConnectedNotification,
            objc2_av_foundation::AVCaptureDeviceWasDisconnectedNotification,
        )
    }
}

/// The unique ID of the camera a device notification is about, given the
/// notification's object. `None` for anything that is not a camera.
///
/// The objects AVFoundation hands out are private classes
/// (`AVCaptureHALDevice`, `AVCaptureDALDevice`) that only claim to be
/// `AVCaptureDevice`s, by overriding `isKindOfClass:`; they do not inherit
/// from it. And `downcast_ref` cannot ask them: in debug builds objc2
/// checks a message's type encoding before sending it, cannot parse their
/// `isKindOfClass:` (`b@:#`), and panics, which aborted camctl on unplug.
/// So a camera is anything whose class has a `uniqueID` that returns an
/// object, looked up in the runtime without sending a message, and whose
/// answer is a string.
#[must_use]
pub fn unique_id_of(object: &AnyObject) -> Option<String> {
    let returns_object = object
        .class()
        .instance_method(sel!(uniqueID))
        .is_some_and(|method| method.return_type().to_bytes() == b"@");
    if !returns_object {
        return None;
    }
    // SAFETY: the class implements `uniqueID` with no arguments and an
    // object return, as its runtime encoding was just checked to say; the
    // object is retained, and nil is taken as no ID.
    let id: Option<Retained<AnyObject>> = unsafe { msg_send![object, uniqueID] };
    id?.downcast::<NSString>().ok().map(|id| id.to_string())
}

/// Every external and built-in video camera.
#[must_use]
pub fn devices() -> Vec<Device> {
    discovered().iter().map(Device::from_av).collect()
}

/// Every external and built-in video camera, as AVFoundation's objects.
fn discovered() -> Retained<NSArray<AVCaptureDevice>> {
    // SAFETY: AVFoundation constants, always present on macOS.
    let (external, built_in) = unsafe {
        (
            AVCaptureDeviceTypeExternal,
            AVCaptureDeviceTypeBuiltInWideAngleCamera,
        )
    };
    let types = NSArray::from_slice(&[external, built_in]);
    // SAFETY: a class method given AVFoundation's own device type and media
    // type constants.
    let discovery = unsafe {
        AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(
            &types,
            Some(video()),
            AVCaptureDevicePosition::Unspecified,
        )
    };
    // SAFETY: a property read on a live discovery session.
    unsafe { discovery.devices() }
}

/// State shared between the capture queue and whoever consumes frames.
///
/// The slot being full means a wake-up is outstanding: the producer wakes
/// the consumer only when it fills an empty slot, and the consumer empties
/// it in one locked step, so no frame is ever left without a wake-up.
struct Shared {
    latest: LatestSlot<Frame>,
    delivered: AtomicU64,
    wake: Wake,
}

/// What a session calls, on its capture queue, when a frame is waiting.
type Wake = Box<dyn Fn() + Send + Sync>;

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("delivered", &self.delivered)
            .finish_non_exhaustive()
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; FrameSink adds no
    // Drop, and its ivars (an Arc of Send + Sync state) may be used from the
    // capture queue, which is why the class is not MainThreadOnly.
    #[unsafe(super(NSObject))]
    #[name = "CamctlFrameSink"]
    #[ivars = Arc<Shared>]
    #[derive(Debug)]
    struct FrameSink;

    // SAFETY: NSObjectProtocol has no requirements beyond being an NSObject.
    unsafe impl NSObjectProtocol for FrameSink {}

    // SAFETY: the method below has the protocol's exact signature
    // (`void (AVCaptureOutput *, CMSampleBufferRef, AVCaptureConnection *)`);
    // every other method of the protocol is optional.
    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for FrameSink {
        // SAFETY: matches the protocol selector and signature, as above.
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn did_output(
            &self,
            _output: &AVCaptureOutput,
            sample: &CMSampleBuffer,
            _connection: &AVCaptureConnection,
        ) {
            // SAFETY: a valid sample buffer for the duration of the call;
            // the image buffer is retained before we keep it.
            let Some(buffer) = (unsafe { sample.image_buffer() }) else {
                return;
            };
            // GPUI's renderer asserts on anything but 420f; never hand it
            // another format, whatever the output was asked for.
            if CVPixelBufferGetPixelFormatType(&buffer)
                != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
            {
                return;
            }
            let shared = self.ivars();
            let was_empty = shared.latest.put(Frame(buffer));
            shared.delivered.fetch_add(1, Ordering::Relaxed);
            if was_empty {
                // A panic must not unwind into AVFoundation's frames.
                contained("wake", || (shared.wake)());
            }
        }
    }
);

impl FrameSink {
    fn new(shared: Arc<Shared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(shared);
        // SAFETY: NSObject's designated initializer on a fresh allocation.
        unsafe { msg_send![super(this), init] }
    }
}

/// Previews never need more than this; 60 fps MJPEG costs twice the
/// decoding for no visible gain in a small window.
const PREVIEW_MAX_FPS: f64 = 30.0;

/// Cameras report rates like 30.00003 fps; treat those as 30.
const FPS_TOLERANCE: f64 = 0.01;

/// A frame duration for at most `max_fps` that the device accepts, given
/// one format's rate ranges: the fastest listed range at or below it, or
/// `max_fps` itself when a continuous range spans it. Devices throw for
/// anything else.
fn frame_duration_at_most(ranges: &[RateRange], max_fps: f64) -> Option<CMTime> {
    if let Some(listed) = ranges
        .iter()
        .filter(|r| r.max_fps <= max_fps + FPS_TOLERANCE)
        .max_by(|a, b| a.max_fps.total_cmp(&b.max_fps))
    {
        return Some(listed.min_duration);
    }
    ranges
        .iter()
        .any(|r| r.min_fps <= max_fps && max_fps <= r.max_fps)
        .then(|| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "frame rates are small whole numbers"
            )]
            let rate = max_fps.round() as i32;
            // SAFETY: CMTimeMake has no preconditions; `rate` is positive,
            // so the time is valid.
            unsafe { CMTime::new(1, rate) }
        })
}

/// One lock per camera, keyed by its unique ID, held around every change
/// camctl makes to that camera's configuration, in any session and on any
/// thread. `lockForConfiguration` keeps other applications out but not
/// other threads of this one, so without it two opens of one camera (or an
/// open and [`Session::configure_for`]) could interleave their format and
/// frame rate changes. Each camera has its own lock so that one stuck in a
/// format change (a wedged camera) holds up only changes to itself, not an
/// open of another camera. The map keeps one entry per camera configured
/// since launch, a handful at most.
static CONFIGURING: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// Run `f` while no other configuration change of the camera with
/// `unique_id` runs in this process. Changes to other cameras go on
/// meanwhile.
fn exclusively<T>(unique_id: &str, f: impl FnOnce() -> T) -> T {
    // The outer lock is held only to find or add this camera's lock, never
    // while waiting for it. Neither mutex guards data a panic could leave
    // half changed, so a poisoned one is used as is.
    let camera = CONFIGURING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(unique_id.to_owned())
        .or_default()
        .clone();
    let _held = camera.lock().unwrap_or_else(PoisonError::into_inner);
    f()
}

/// [`exclusively`] for an open, which may be cancelled while it waits for
/// the camera's lock: once the lock is held, `f` runs only if `cancelled`
/// is still clear, and otherwise the open reports
/// [`CaptureError::Cancelled`] without touching the camera.
fn exclusively_unless_cancelled<T>(
    cancelled: &AtomicBool,
    unique_id: &str,
    f: impl FnOnce() -> T,
) -> Result<T, CaptureError> {
    exclusively(unique_id, || {
        if cancelled.load(Ordering::Acquire) {
            Err(CaptureError::Cancelled)
        } else {
            Ok(f())
        }
    })
}

/// Stream the format `policy::choose` picks for `want` from `device`, at
/// the fastest supported rate no higher than [`PREVIEW_MAX_FPS`]. Blocks
/// while the camera switches, and while any other configuration change of
/// the same camera runs. See [`Session::configure_for`].
fn configure(device: &Device, want: Want) -> Result<Option<Candidate>, CaptureError> {
    exclusively(&device.configuring_key(), || configure_now(device, want))
}

/// [`configure`], with the camera's lock in [`CONFIGURING`] held.
fn configure_now(device: &Device, want: Want) -> Result<Option<Candidate>, CaptureError> {
    if device.in_use_by_another_app() {
        return Ok(None);
    }
    let formats = device.formats();
    let candidates: Vec<Candidate> = formats.iter().map(|(_, c)| *c).collect();
    let Some(index) = choose(&candidates, want) else {
        return Ok(None);
    };
    let (format, candidate) = &formats[index];
    let duration = frame_duration_at_most(&rate_ranges(format), PREVIEW_MAX_FPS);
    let av = &device.inner;
    // SAFETY: a plain method call on a live device.
    unsafe { av.lockForConfiguration() }
        .map_err(|e| CaptureError::Configure(e.localizedDescription().to_string()))?;
    // AVFoundation throws (NSInvalidArgumentException) for a format or
    // frame duration the device does not list; catch it rather than let
    // it unwind into Rust, and unlock either way.
    let result = objc2::exception::catch(AssertUnwindSafe(|| {
        // SAFETY: the device is locked for configuration, the format comes
        // from the device's own list, and this camera's lock in
        // `CONFIGURING` keeps every other change camctl makes to it out
        // until the duration below is set too.
        unsafe { av.setActiveFormat(format) };
        if let Some(duration) = duration {
            // SAFETY: still locked, and the duration comes from (or lies
            // within) the rate ranges of the format just set.
            unsafe { av.setActiveVideoMinFrameDuration(duration) };
        }
    }));
    // SAFETY: balances the lock taken above.
    unsafe { av.unlockForConfiguration() };
    match result {
        Ok(()) => Ok(Some(*candidate)),
        Err(exception) => Err(CaptureError::Configure(
            exception.map_or_else(|| "unknown exception".to_owned(), |e| e.to_string()),
        )),
    }
}

/// Run a caller's callback where a panic must not unwind: in a dispatch
/// block (dispatch2 runs those through an `extern "C"` function, which
/// aborts the process on unwinding) or an AVFoundation delegate method.
/// A panic is caught and reported on stderr; the panic hook has already
/// printed its message.
fn contained(what: &str, f: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        eprintln!("camctl-capture: the {what} callback panicked; carrying on");
    }
}

/// The capture session, carried onto the capture queue.
struct SessionOnQueue(Retained<AVCaptureSession>);
// SAFETY: as the module's Threads notes give: AVCaptureSession is not bound
// to a thread, and Apple's documentation for startRunning and stopRunning
// says to call them, as they block, on a serial queue, which is all this
// wrapper carries a session to. Retain and release are atomic.
unsafe impl Send for SessionOnQueue {}

impl SessionOnQueue {
    /// Unwrap on the queue. A method, so closures capture the whole
    /// (sendable) wrapper rather than just its field.
    fn into_inner(self) -> Retained<AVCaptureSession> {
        self.0
    }
}

/// Which camera [`Session::open_from`] opens.
#[derive(Debug)]
enum Source {
    /// This device.
    Device(Device),
    /// Whichever connected camera has this unique ID, looked up afresh.
    UniqueId(String),
}

/// A [`Source`] on its way to the capture queue.
struct SourceToQueue(Source);
// SAFETY: as the module's Threads notes give: the only thread-affine
// content is the `Device`'s AVCaptureDevice, which is not bound to a
// thread. The queue reads the formats it chooses from and changes the
// configuration only while holding this camera's lock in `CONFIGURING`
// (keyed by its unique ID, so every `Device` for the camera shares it), the
// one thing that keeps the other users of the shared device (other
// sessions, `configure_for` on another thread) from changing it at the
// same time. A caller's own clone of the `Device` only reads properties,
// which AVFoundation itself updates from its own threads. Retain and
// release are atomic.
unsafe impl Send for SourceToQueue {}

impl SourceToQueue {
    /// Unwrap on the queue; see [`SessionOnQueue::into_inner`].
    fn into_inner(self) -> Source {
        self.0
    }
}

/// What [`Session::open_from`] makes on the capture queue: the opened
/// session and what configuring it did, or why it could not be opened.
type Built = Result<(Pending, Result<Option<Candidate>, CaptureError>), CaptureError>;

/// The label of every session's serial capture queue.
const CAPTURE_QUEUE: &str = "us.ainslies.camctl.capture";

/// The key a capture queue is tagged under: the queue's own address, which
/// no other live queue has. See [`on_queue`].
fn tag_key(queue: &DispatchQueue) -> NonNull<c_void> {
    NonNull::from(queue).cast()
}

/// A new serial capture queue, tagged so [`on_queue`] can tell when it is
/// the one running the caller.
fn capture_queue() -> DispatchRetained<DispatchQueue> {
    let queue = DispatchQueue::new(CAPTURE_QUEUE, DispatchQueueAttr::SERIAL);
    // dispatch2 stores the boxed destructor as the context, which is never
    // null; the context's value is not otherwise used.
    queue.set_specific(tag_key(&queue).cast(), || {});
    queue
}

/// Whether the caller is running on `queue`, a queue from
/// [`capture_queue`]. Only that queue (and queues targeting it, which
/// camctl makes none of) answers for its tag.
fn on_queue(queue: &DispatchQueue) -> bool {
    // SAFETY: dispatch_get_specific compares the key as a pointer and never
    // dereferences it.
    !unsafe { dispatch_get_specific(tag_key(queue)) }.is_null()
}

/// What a [`Session`] is made of, before it is pinned to a thread.
#[derive(Debug)]
struct Parts {
    capture: Retained<AVCaptureSession>,
    device: Device,
    output: Retained<AVCaptureVideoDataOutput>,
    mirrored: bool,
    sink: Retained<FrameSink>,
    queue: DispatchRetained<DispatchQueue>,
    shared: Arc<Shared>,
}

impl Parts {
    /// A stopped capture of `device` whose frames arrive on `queue`. Blocks
    /// while AVFoundation opens the camera.
    fn build(
        device: Device,
        wake: Wake,
        queue: DispatchRetained<DispatchQueue>,
    ) -> Result<Parts, CaptureError> {
        if authorization() != Authorization::Authorized {
            return Err(CaptureError::NotAuthorized);
        }
        let shared = Arc::new(Shared {
            latest: LatestSlot::default(),
            delivered: AtomicU64::new(0),
            wake,
        });
        let sink = FrameSink::new(shared.clone());
        // SAFETY: a plain initializer.
        let capture = unsafe { AVCaptureSession::new() };
        // SAFETY: a class method on a live device; objc2 turns the error
        // out-parameter into the `Err`.
        let input = unsafe { AVCaptureDeviceInput::deviceInputWithDevice_error(&device.inner) }
            .map_err(|e| CaptureError::Input(e.localizedDescription().to_string()))?;
        // SAFETY: a plain initializer.
        let output = unsafe { AVCaptureVideoDataOutput::new() };
        let settings = video_settings();
        // An Objective-C exception from any of these (a rejected video
        // setting, say) would abort the process unwinding out of a dispatch
        // block; catch it and report the session as refused.
        let set_up = objc2::exception::catch(AssertUnwindSafe(|| {
            // SAFETY: setters on a live output. The settings name a pixel
            // format the output supports, and the delegate and the serial
            // queue it is called on are kept alive (by `Parts`, then
            // `Session`) for as long as the output.
            unsafe {
                output.setAlwaysDiscardsLateVideoFrames(true);
                output.setVideoSettings(Some(&settings));
                output.setSampleBufferDelegate_queue(
                    Some(ProtocolObject::from_ref(&*sink)),
                    Some(&queue),
                );
            }
            // SAFETY: a live session, not running; the matching commit
            // follows unless something threw, in which case the session is
            // thrown away.
            unsafe { capture.beginConfiguration() };
            let added = add_input_and_output(&capture, &input, &output);
            let mirrored = added && mirror(&output);
            // SAFETY: balances the begin above.
            unsafe { capture.commitConfiguration() };
            (added, mirrored)
        }));
        let Ok((true, mirrored)) = set_up else {
            return Err(CaptureError::Session);
        };
        Ok(Parts {
            capture,
            device,
            output,
            mirrored,
            sink,
            queue,
            shared,
        })
    }
}

/// Add `input` and `output` to `capture`, inside its begin and commit
/// configuration. Returns whether both went in.
fn add_input_and_output(
    capture: &AVCaptureSession,
    input: &AVCaptureInput,
    output: &AVCaptureOutput,
) -> bool {
    // SAFETY: queries on a live session with a live input and output.
    if !unsafe { capture.canAddInput(input) && capture.canAddOutput(output) } {
        return false;
    }
    // SAFETY: the session said it can take both.
    unsafe {
        capture.addInput(input);
        capture.addOutput(output);
    }
    // Any other preset lets the session change the device's active format
    // by itself, which would also change the stream of an app already
    // using the camera.
    // SAFETY: an AVFoundation constant, always present on macOS.
    let preset = unsafe { AVCaptureSessionPresetInputPriority };
    // SAFETY: a query on a live session with a valid preset.
    if unsafe { capture.canSetSessionPreset(preset) } {
        // SAFETY: the session said it accepts the preset.
        unsafe { capture.setSessionPreset(preset) };
    }
    true
}

/// The steps of an open, each skipped once `cancelled` is set: `find` the
/// camera, `build` a session for it, then `configure` the camera. A
/// cancelled open reports [`CaptureError::Cancelled`] and leaves the
/// camera's format alone. `configure` may wait for the camera's lock, so
/// it checks `cancelled` again once it holds it (see
/// [`exclusively_unless_cancelled`]) and returns `Cancelled` itself.
fn staged<D, P, F>(
    cancelled: &AtomicBool,
    find: impl FnOnce() -> Result<D, CaptureError>,
    build: impl FnOnce(D) -> Result<P, CaptureError>,
    configure: impl FnOnce(&P) -> Result<F, CaptureError>,
) -> Result<(P, F), CaptureError> {
    let go_on = || {
        if cancelled.load(Ordering::Acquire) {
            Err(CaptureError::Cancelled)
        } else {
            Ok(())
        }
    };
    go_on()?;
    let device = find()?;
    go_on()?;
    let parts = build(device)?;
    go_on()?;
    let format = configure(&parts)?;
    Ok((parts, format))
}

/// Find the camera `source` names and build a configured session for it,
/// on the capture queue (see [`Session::open_from`]), unless the open is
/// `cancelled` first.
fn open_on_queue(
    source: Source,
    want: Want,
    wake: Wake,
    queue: DispatchRetained<DispatchQueue>,
    cancelled: &AtomicBool,
) -> Built {
    staged(
        cancelled,
        || {
            if authorization() != Authorization::Authorized {
                return Err(CaptureError::NotAuthorized);
            }
            match source {
                Source::Device(device) => Ok(device),
                Source::UniqueId(id) => devices()
                    .into_iter()
                    .find(|d| d.unique_id == id)
                    .ok_or(CaptureError::NotConnected),
            }
        },
        |device| Parts::build(device, wake, queue),
        |parts| {
            exclusively_unless_cancelled(cancelled, &parts.device.configuring_key(), || {
                configure_now(&parts.device, want)
            })
        },
    )
    .map(|(parts, format)| (Pending(parts), format))
}

/// Run `build` on `work`, then hand what it made to `done` on `deliver`.
fn hop<T: Send + 'static>(
    work: &DispatchQueue,
    deliver: DispatchRetained<DispatchQueue>,
    build: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + Send + 'static,
) {
    work.exec_async(move || {
        let made = build();
        deliver.exec_async(move || done(made));
    });
}

/// A session opened by [`Session::open`], on its way to the main thread.
///
/// It is `Send`, so any channel can carry it, but only the main thread can
/// turn it into a [`Session`] ([`Pending::into_session`]). One dropped
/// without being turned into a session releases the camera on whatever
/// thread drops it, without blocking: it never started.
///
/// ```
/// fn send<T: Send>() {}
/// send::<camctl_capture::Pending>();
/// send::<Result<camctl_capture::Opened, camctl_capture::CaptureError>>();
/// ```
#[derive(Debug)]
pub struct Pending(Parts);

// SAFETY: as the module's Threads notes give. The parts are made and
// configured on the capture queue, which is done with them once it sends
// them: a `Pending` is the last thing the queue's block makes, and the
// dispatch_async that carries it to the delivery queue orders all of that
// work before anything the receiver does. None of the AVFoundation objects
// in it is bound to a thread, and from then on one thread at a time has
// them: whoever holds the `Pending`, and then the main thread, which alone
// makes a `Session` of it. No frame callback can run meanwhile, as the
// session has not started. `FrameSink` is not MainThreadOnly and its ivars
// are Send and Sync; the queue handle and `Arc<Shared>` are Send already.
// Dropping one anywhere only releases retains, which is atomic; `Parts` has
// no Drop of its own.
unsafe impl Send for Pending {}

impl Pending {
    /// The session, stopped, for the main thread to keep. Call
    /// [`Session::start`] to stream.
    #[must_use]
    pub fn into_session(self, _main_thread: MainThreadMarker) -> Session {
        Session::from_parts(self.0)
    }

    /// The camera opened.
    #[must_use]
    pub fn device(&self) -> &Device {
        &self.0.device
    }
}

/// A session built by [`Session::open`] or [`Session::open_unique_id`].
#[derive(Debug)]
#[non_exhaustive]
pub struct Opened {
    /// The session, stopped, to make a [`Session`] of on the main thread.
    pub pending: Pending,
    /// What configuring the camera for the `want` passed in did, as
    /// [`Session::configure_for`] reports it. An error here leaves the
    /// session usable, streaming whatever format the camera already had.
    pub format: Result<Option<Candidate>, CaptureError>,
}

/// An open in flight, from [`Session::open`]. Dropping it, or calling
/// [`OpenHandle::cancel`], cancels the open.
///
/// A cancelled open skips every step it has not started (finding the
/// camera, opening it, setting its format), so it does not change the
/// camera's format unless it was already doing so, and its `done` gets
/// [`CaptureError::Cancelled`] in place of a session. An open still waiting
/// for another change of the same camera to finish has not started setting
/// its format, so a cancel then leaves the format alone too. A cancel made
/// on the main thread before `done` is called always wins, since both run
/// there.
#[derive(Debug)]
#[must_use = "dropping the handle cancels the open"]
pub struct OpenHandle {
    cancelled: Arc<AtomicBool>,
}

impl OpenHandle {
    fn new() -> OpenHandle {
        OpenHandle {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Cancel the open, as dropping the handle does.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Drop for OpenHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A running (or stopped) capture from one camera.
///
/// A `Session` stays on the thread that made it (the main thread, in the
/// app); it is not `Send`:
///
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<camctl_capture::Session>();
/// ```
#[derive(Debug)]
pub struct Session {
    capture: Retained<AVCaptureSession>,
    device: Device,
    output: Retained<AVCaptureVideoDataOutput>,
    /// Whether frames arrive mirrored left to right, as a mirror shows you.
    mirrored: bool,
    sink: Retained<FrameSink>,
    queue: DispatchRetained<DispatchQueue>,
    shared: Arc<Shared>,
    /// Keeps `Session` off other threads (it is neither `Send` nor `Sync`)
    /// whatever its other fields are. `Drop` copes with running on the
    /// capture queue anyway (see [`on_queue`]), since a thread can run
    /// blocks for several queues.
    _pinned: PhantomData<*const ()>,
}

impl Session {
    /// Build a stopped session for `device`, on this thread. Blocks while
    /// AVFoundation opens the camera; [`Session::open`] does not. `wake` is
    /// called (on the capture queue) when a frame arrives and none is
    /// waiting to be taken. It must not block on the thread that owns the
    /// session; a panic in it is caught and reported on stderr.
    pub fn new(
        device: Device,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Session, CaptureError> {
        Parts::build(device, Box::new(wake), capture_queue()).map(Session::from_parts)
    }

    /// Open `device` without blocking the calling thread: build a session
    /// for it and configure it for `want` (as [`Session::configure_for`]
    /// does) on the session's own serial capture queue, then call `done`
    /// with the result. The session comes back stopped, as a [`Pending`]
    /// for the main thread to make a [`Session`] of.
    ///
    /// `done` runs on the main thread, from the main dispatch queue, and
    /// only once the main thread services that queue (an AppKit or GPUI
    /// run loop does). Blocking the main thread to wait for it (a channel's
    /// blocking receive, `block_on`) therefore deadlocks: wait for it
    /// asynchronously instead. A panic in `done` is caught and reported on
    /// stderr.
    ///
    /// Dropping the returned handle cancels the open (see [`OpenHandle`]).
    /// Before opening a camera again, drop or stop any session already on
    /// it, so the two do not fight over its format.
    ///
    /// An open that never finishes (a wedged camera) cannot be stopped:
    /// cancelling it, or giving up on it, only means its result is thrown
    /// away if it ever comes. Every open runs on a capture queue of its own,
    /// so a later open never queues behind a stuck one. Format changes are
    /// serialized per camera, though, so an open stuck setting its camera's
    /// format makes a later open of the same camera (and
    /// [`Session::configure_for`] on it) wait for that change before
    /// configuring, and `done` is not called until it ends. Cancelling the
    /// later open does not end its wait either; it reports
    /// [`CaptureError::Cancelled`] once the stuck change returns. Opens of
    /// other cameras are not held up. An open stuck before it sets the
    /// format (finding or opening the camera) holds no camctl lock, so it
    /// holds up nothing in camctl, whatever AVFoundation itself does.
    ///
    /// `wake` is called on the capture queue, as for [`Session::new`].
    pub fn open(
        device: Device,
        want: Want,
        wake: impl Fn() + Send + Sync + 'static,
        done: impl FnOnce(Result<Opened, CaptureError>) + Send + 'static,
    ) -> OpenHandle {
        Self::open_from(
            Source::Device(device),
            want,
            Box::new(wake),
            DispatchQueue::main().retain(),
            done,
        )
    }

    /// [`Session::open`] for whichever connected camera has `unique_id`,
    /// looked up on the capture queue too, so a camera that reconnected
    /// (after sleep, say) is found afresh. `done` gets
    /// [`CaptureError::NotConnected`] when no camera has that ID.
    pub fn open_unique_id(
        unique_id: impl Into<String>,
        want: Want,
        wake: impl Fn() + Send + Sync + 'static,
        done: impl FnOnce(Result<Opened, CaptureError>) + Send + 'static,
    ) -> OpenHandle {
        Self::open_from(
            Source::UniqueId(unique_id.into()),
            want,
            Box::new(wake),
            DispatchQueue::main().retain(),
            done,
        )
    }

    /// The asynchronous open, delivering to `deliver` (the main queue,
    /// outside tests).
    fn open_from(
        source: Source,
        want: Want,
        wake: Wake,
        deliver: DispatchRetained<DispatchQueue>,
        done: impl FnOnce(Result<Opened, CaptureError>) + Send + 'static,
    ) -> OpenHandle {
        let queue = capture_queue();
        let handle = OpenHandle::new();
        Self::open_on(&queue, source, want, wake, deliver, &handle, done);
        handle
    }

    /// [`Session::open_from`] on a given capture queue.
    fn open_on(
        queue: &DispatchQueue,
        source: Source,
        want: Want,
        wake: Wake,
        deliver: DispatchRetained<DispatchQueue>,
        handle: &OpenHandle,
        done: impl FnOnce(Result<Opened, CaptureError>) + Send + 'static,
    ) {
        let source = SourceToQueue(source);
        let frames_queue = queue.retain();
        let before_steps = handle.cancelled.clone();
        let at_delivery = handle.cancelled.clone();
        hop(
            queue,
            deliver,
            move || open_on_queue(source.into_inner(), want, wake, frames_queue, &before_steps),
            move |built: Built| {
                let opened = if at_delivery.load(Ordering::Acquire) {
                    Err(CaptureError::Cancelled)
                } else {
                    built.map(|(pending, format)| Opened { pending, format })
                };
                contained("done", move || done(opened));
            },
        );
    }

    /// Pin built parts to this thread as a session.
    fn from_parts(parts: Parts) -> Session {
        let Parts {
            capture,
            device,
            output,
            mirrored,
            sink,
            queue,
            shared,
        } = parts;
        Session {
            capture,
            device,
            output,
            mirrored,
            sink,
            queue,
            shared,
            _pinned: PhantomData,
        }
    }

    /// Stream the format `policy::choose` picks for `want`, at the fastest
    /// supported rate no higher than 30 fps. Leaves the format alone while
    /// another app is using the camera, since changing it would change
    /// their stream too. Returns what is being streamed when camctl set it.
    /// Blocks while the camera switches, and while another session (or an
    /// open in flight) configures the same camera, since camctl makes one
    /// configuration change of a camera at a time. Changes to other cameras
    /// do not hold it up.
    pub fn configure_for(&self, want: Want) -> Result<Option<Candidate>, CaptureError> {
        configure(&self.device, want)
    }

    /// Whether frames arrive mirrored left to right. A camera whose
    /// connection cannot mirror delivers them as the lens sees them.
    #[must_use]
    pub fn is_mirrored(&self) -> bool {
        self.mirrored
    }

    /// Start streaming (asynchronously, on the capture queue).
    pub fn start(&self) {
        let session = SessionOnQueue(self.capture.clone());
        self.queue.exec_async(move || {
            let session = session.into_inner();
            // SAFETY: a live, retained AVCaptureSession, and startRunning
            // has no other preconditions. It blocks until the session runs,
            // which is why it runs here on the capture queue.
            unsafe { session.startRunning() }
        });
    }

    /// Stop streaming; the camera light goes off.
    pub fn stop(&self) {
        let session = SessionOnQueue(self.capture.clone());
        self.queue.exec_async(move || {
            let session = session.into_inner();
            // SAFETY: a live, retained AVCaptureSession, and stopRunning has
            // no other preconditions. It blocks until the session stops,
            // which is why it runs here on the capture queue.
            unsafe { session.stopRunning() }
        });
    }

    /// The newest frame, if one arrived since the last call. Emptying the
    /// slot re-arms the wake-up, so answer every wake with a call, even when
    /// the frame will be thrown away.
    #[must_use]
    pub fn take_frame(&self) -> Option<Frame> {
        self.shared.latest.take()
    }

    /// Start a stopped stream afresh: drop a frame left over from before
    /// the stop, then start.
    pub fn start_fresh(&self) {
        let _ = self.shared.latest.take();
        self.start();
    }

    /// Run `f` on the capture queue after everything already queued there
    /// (a stop, say) has finished. Lets a caller wait for a stuck camera
    /// without blocking its own thread. A panic in `f` is caught and
    /// reported on stderr.
    pub fn when_idle(&self, f: impl FnOnce() + Send + 'static) {
        self.queue.exec_async(move || contained("when_idle", f));
    }

    /// Frames delivered by AVFoundation since the session was built.
    #[must_use]
    pub fn frames_delivered(&self) -> u64 {
        self.shared.delivered.load(Ordering::Relaxed)
    }

    /// The camera this session captures from.
    #[must_use]
    pub fn device(&self) -> &Device {
        &self.device
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        halt(
            &self.queue,
            &self.capture,
            &self.output,
            (self.sink.clone(), self.shared.clone()),
        );
    }
}

/// Stop `capture`, whose frames `output` delivers on `queue`, and detach
/// the output's delegate; `keep` (the delegate and what it uses) is
/// released only once no frame callback can still be running.
///
/// From any other thread this waits for the queue. On the queue itself,
/// where waiting for it would trap (a thread can run blocks for several
/// queues, so a `Session` can be dropped there), it stops inline instead:
/// nothing else runs on a serial queue meanwhile, and `keep` goes in a
/// block after any callback already queued.
fn halt(
    queue: &DispatchQueue,
    capture: &AVCaptureSession,
    output: &AVCaptureVideoDataOutput,
    keep: impl Send + 'static,
) {
    if on_queue(queue) {
        // SAFETY: a live session, and stopRunning has no other
        // preconditions. Called on the capture queue, where it belongs.
        unsafe { capture.stopRunning() };
        // SAFETY: clearing the delegate with a nil queue is allowed.
        unsafe { output.setSampleBufferDelegate_queue(None, None) };
        queue.exec_async(move || drop(keep));
        return;
    }
    let session = SessionOnQueue(objc2::Message::retain(capture));
    queue.exec_sync(move || {
        let session = session.into_inner();
        // SAFETY: as in `stop`: a live, retained AVCaptureSession, and
        // stopRunning has no other preconditions.
        unsafe { session.stopRunning() }
    });
    // SAFETY: clearing the delegate with a nil queue is allowed.
    unsafe { output.setSampleBufferDelegate_queue(None, None) };
    // A barrier: any callback already queued finishes before the sink and
    // the shared state are released.
    queue.exec_sync(|| {});
    drop(keep);
}

/// Ask `output`'s video connection for mirrored frames, so the preview
/// shows the user as a mirror does. Returns whether frames will arrive
/// mirrored.
fn mirror(output: &AVCaptureVideoDataOutput) -> bool {
    // SAFETY: plain property access on a live output and its connection.
    let Some(connection) = (unsafe { output.connectionWithMediaType(video()) }) else {
        return false;
    };
    // SAFETY: as above.
    if !unsafe { connection.isVideoMirroringSupported() } {
        return false;
    }
    // Setting `videoMirrored` throws (NSInvalidArgumentException) while
    // the connection adjusts mirroring by itself, or cannot mirror; catch
    // it rather than let it unwind into Rust. Either way, the answer is
    // read back from the connection below.
    let _ = objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
        // SAFETY: mirroring is supported, and automatic adjustment is
        // turned off before `videoMirrored` is set, as AVFoundation needs.
        unsafe {
            connection.setAutomaticallyAdjustsVideoMirroring(false);
            connection.setVideoMirrored(true);
        }
    }));
    // SAFETY: as above.
    unsafe { connection.isVideoMirrored() }
}

/// 420f, Metal compatible: what GPUI's surface renderer requires.
fn video_settings() -> Retained<NSDictionary<NSString, AnyObject>> {
    let as_ns = |s: &CFString| -> &NSString {
        // SAFETY: CFString and NSString are toll-free bridged.
        unsafe { &*std::ptr::from_ref(s).cast::<NSString>() }
    };
    // SAFETY: CoreVideo constants, always present.
    let (format_key, metal_key) = unsafe {
        (
            as_ns(kCVPixelBufferPixelFormatTypeKey),
            as_ns(kCVPixelBufferMetalCompatibilityKey),
        )
    };
    let format = NSNumber::new_u32(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange);
    let metal = NSNumber::new_bool(true);
    let objects: [&AnyObject; 2] = [&format, &metal];
    NSDictionary::from_slices(&[format_key, metal_key], &objects)
}

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// The label of the dispatch queue running the caller.
    fn current_label() -> String {
        let label = DispatchQueue::label(None);
        // SAFETY: libdispatch returns a NUL-terminated label that lives as
        // long as the queue, which is running this call.
        unsafe { CStr::from_ptr(label.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn what_is_not_a_camera_has_no_unique_id() {
        assert_eq!(unique_id_of(&NSString::from_str("not a camera")), None);
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and this class
        // adds no ivars or Drop.
        #[unsafe(super(NSObject))]
        #[name = "CamctlTestNumberedThing"]
        struct NumberedThing;

        impl NumberedThing {
            #[unsafe(method(uniqueID))]
            fn unique_id(&self) -> i64 {
                7
            }
        }
    );

    define_class!(
        // SAFETY: as for NumberedThing.
        #[unsafe(super(NSObject))]
        #[name = "CamctlTestObjectThing"]
        struct ObjectThing;

        impl ObjectThing {
            #[unsafe(method_id(uniqueID))]
            fn unique_id(&self) -> Retained<NSObject> {
                NSObject::new()
            }
        }
    );

    #[test]
    fn a_unique_id_that_is_not_a_string_is_no_id() {
        // SAFETY: plain init of NSObject subclasses with no ivars.
        let numbered: Retained<NumberedThing> = unsafe { msg_send![NumberedThing::alloc(), init] };
        assert_eq!(unique_id_of(&numbered), None);
        // SAFETY: as above.
        let object: Retained<ObjectThing> = unsafe { msg_send![ObjectThing::alloc(), init] };
        assert_eq!(unique_id_of(&object), None);
    }

    #[test]
    fn every_connected_camera_gives_its_unique_id() {
        // The objects AVFoundation hands out (AVCaptureHALDevice and
        // AVCaptureDALDevice) are not subclasses of AVCaptureDevice; they
        // only say they are. Passes vacuously on a Mac with no camera.
        for device in &discovered() {
            // SAFETY: a property read on a live device.
            let want = unsafe { device.uniqueID() }.to_string();
            assert_eq!(unique_id_of(&device), Some(want), "{:?}", device.class());
        }
    }

    const WAIT: Duration = Duration::from_secs(10);

    const WANT: Want = Want {
        width: 960,
        height: 540,
        max_width: 1920,
    };

    /// A camera no Mac has.
    fn missing() -> Source {
        Source::UniqueId("0xnot-a-camera".to_owned())
    }

    #[test]
    fn hop_builds_on_the_work_queue_and_delivers_on_the_other() {
        let work = DispatchQueue::new("test.camctl.work", DispatchQueueAttr::SERIAL);
        let deliver = DispatchQueue::new("test.camctl.deliver", DispatchQueueAttr::SERIAL);
        let (tx, rx) = mpsc::channel();
        hop(&work, deliver, current_label, move |built: String| {
            // Never panic here: dispatch blocks cannot unwind. If the test
            // gave up waiting, the message just goes nowhere.
            let _ = tx.send((built, current_label()));
        });
        let (built_on, delivered_on) = rx.recv_timeout(WAIT).expect("done runs");
        assert_eq!(built_on, "test.camctl.work");
        assert_eq!(delivered_on, "test.camctl.deliver");
    }

    #[test]
    fn hop_waits_for_the_delivery_queue() {
        let work = DispatchQueue::new("test.camctl.work", DispatchQueueAttr::SERIAL);
        let deliver = DispatchQueue::new("test.camctl.deliver", DispatchQueueAttr::SERIAL);
        deliver.suspend();
        let (built_tx, built_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        hop(
            &work,
            deliver.clone(),
            move || {
                let _ = built_tx.send(());
            },
            move |()| {
                let _ = done_tx.send(());
            },
        );
        built_rx.recv_timeout(WAIT).expect("build runs");
        // Let the work queue finish handing over before checking.
        work.exec_sync(|| {});
        assert!(done_rx.try_recv().is_err(), "done ran on a suspended queue");
        deliver.resume();
        done_rx.recv_timeout(WAIT).expect("done runs once resumed");
    }

    #[test]
    fn opening_a_camera_that_is_not_connected_reports_why_on_the_delivery_queue() {
        let deliver = DispatchQueue::new("test.camctl.deliver", DispatchQueueAttr::SERIAL);
        let (tx, rx) = mpsc::channel();
        let _open = Session::open_from(
            missing(),
            WANT,
            Box::new(|| {}),
            deliver,
            move |opened: Result<Opened, CaptureError>| {
                let _ = tx.send((opened.err(), current_label()));
            },
        );
        let (error, delivered_on) = rx.recv_timeout(WAIT).expect("done runs");
        assert!(
            matches!(
                error,
                Some(CaptureError::NotAuthorized | CaptureError::NotConnected)
            ),
            "{error:?}"
        );
        assert_eq!(delivered_on, "test.camctl.deliver");
    }

    #[test]
    fn a_panic_in_done_does_not_take_the_process_down() {
        let deliver = DispatchQueue::new("test.camctl.deliver", DispatchQueueAttr::SERIAL);
        let (tx, rx) = mpsc::channel();
        let _open = Session::open_from(
            missing(),
            WANT,
            Box::new(|| {}),
            deliver.clone(),
            move |_opened: Result<Opened, CaptureError>| {
                let _ = tx.send(());
                panic!("a caller's bug");
            },
        );
        rx.recv_timeout(WAIT).expect("done runs");
        // Wait for the delivery block to finish unwinding: had the panic
        // escaped it, the process would have aborted here.
        deliver.exec_sync(|| {});
    }

    #[test]
    fn a_panic_in_a_callback_on_a_queue_is_contained() {
        let queue = capture_queue();
        let (tx, rx) = mpsc::channel();
        queue.exec_async(move || {
            contained("test", || panic!("a caller's bug"));
            let _ = tx.send(());
        });
        rx.recv_timeout(WAIT)
            .expect("the block carries on after the panic");
    }

    #[test]
    fn an_open_cancelled_before_its_queue_runs_it_reports_cancelled() {
        let queue = capture_queue();
        queue.suspend();
        let deliver = DispatchQueue::new("test.camctl.deliver", DispatchQueueAttr::SERIAL);
        let (tx, rx) = mpsc::channel();
        let open = OpenHandle::new();
        Session::open_on(
            &queue,
            missing(),
            WANT,
            Box::new(|| {}),
            deliver,
            &open,
            move |opened: Result<Opened, CaptureError>| {
                let _ = tx.send(opened.err());
            },
        );
        open.cancel();
        queue.resume();
        // Cancelled however far the queue got, since delivery checks the
        // flag too. Whether the queue skipped its steps is tested on its
        // own, by the open_on_queue test below.
        let error = rx.recv_timeout(WAIT).expect("done runs");
        assert!(matches!(error, Some(CaptureError::Cancelled)), "{error:?}");
    }

    #[test]
    fn an_open_cancelled_before_its_steps_never_looks_for_the_camera() {
        let open = |cancelled: bool| {
            open_on_queue(
                missing(),
                WANT,
                Box::new(|| {}),
                capture_queue(),
                &AtomicBool::new(cancelled),
            )
        };
        // Not NotConnected: it never looked for the camera.
        let built = open(true);
        assert!(matches!(built, Err(CaptureError::Cancelled)), "{built:?}");
        // The same open, not cancelled, does look, and finds nothing.
        let built = open(false);
        assert!(
            matches!(
                built,
                Err(CaptureError::NotAuthorized | CaptureError::NotConnected)
            ),
            "{built:?}"
        );
    }

    #[test]
    fn dropping_the_handle_before_delivery_reports_cancelled() {
        let queue = capture_queue();
        let deliver = DispatchQueue::new("test.camctl.deliver", DispatchQueueAttr::SERIAL);
        deliver.suspend();
        let (tx, rx) = mpsc::channel();
        let open = OpenHandle::new();
        Session::open_on(
            &queue,
            missing(),
            WANT,
            Box::new(|| {}),
            deliver.clone(),
            &open,
            move |opened: Result<Opened, CaptureError>| {
                let _ = tx.send(opened.err());
            },
        );
        // The open has run and its result waits on the delivery queue.
        queue.exec_sync(|| {});
        drop(open);
        deliver.resume();
        let error = rx.recv_timeout(WAIT).expect("done runs");
        assert!(matches!(error, Some(CaptureError::Cancelled)), "{error:?}");
    }

    /// Run [`staged`] with steps that log themselves, cancelling the open
    /// while the step named `cancel_in` runs (or before any, for "start").
    /// The configure step waits for its camera's configuration lock
    /// ("wait") before it changes anything ("configure"), as an open's
    /// does.
    fn steps_run(cancel_in: &str) -> (Vec<&'static str>, Result<(), CaptureError>) {
        let cancelled = AtomicBool::new(cancel_in == "start");
        let ran = std::cell::RefCell::new(Vec::new());
        let step = |name: &'static str| {
            ran.borrow_mut().push(name);
            if name == cancel_in {
                cancelled.store(true, Ordering::Release);
            }
        };
        let result = staged(
            &cancelled,
            || {
                step("find");
                Ok(())
            },
            |()| {
                step("build");
                Ok(())
            },
            |()| {
                step("wait");
                exclusively_unless_cancelled(&cancelled, "test.camctl.steps", || {
                    step("configure");
                })
            },
        )
        .map(|((), ())| ());
        (ran.into_inner(), result)
    }

    #[test]
    fn a_cancelled_open_skips_every_step_it_has_not_started() {
        let cancelled = |r: &Result<(), CaptureError>| matches!(r, Err(CaptureError::Cancelled));
        let (ran, result) = steps_run("start");
        assert!(ran.is_empty() && cancelled(&result), "{ran:?} {result:?}");
        let (ran, result) = steps_run("find");
        assert!(ran == ["find"] && cancelled(&result), "{ran:?} {result:?}");
        // Cancelled once the session is built: the camera's format is
        // left alone.
        let (ran, result) = steps_run("build");
        assert!(
            ran == ["find", "build"] && cancelled(&result),
            "{ran:?} {result:?}"
        );
        // Cancelled while waiting for the camera's configuration lock: the
        // format is left alone too.
        let (ran, result) = steps_run("wait");
        assert!(
            ran == ["find", "build", "wait"] && cancelled(&result),
            "{ran:?} {result:?}"
        );
        let (ran, result) = steps_run("never");
        assert!(
            ran == ["find", "build", "wait", "configure"] && result.is_ok(),
            "{ran:?} {result:?}"
        );
    }

    #[test]
    fn a_capture_queue_knows_when_it_is_running_the_caller() {
        let queue = capture_queue();
        let other = capture_queue();
        assert!(!on_queue(&queue), "the test thread is not the queue");
        let (tx, rx) = mpsc::channel();
        let (inner, outer) = (queue.clone(), other.clone());
        queue.exec_async(move || {
            let _ = tx.send((on_queue(&inner), on_queue(&outer)));
        });
        let (mine, theirs) = rx.recv_timeout(WAIT).expect("the block runs");
        assert!(mine, "the queue sees its own tag");
        assert!(!theirs, "and not another capture queue's");
    }

    /// A session's AVFoundation objects, without a camera, for `halt`.
    struct Stoppable {
        capture: Retained<AVCaptureSession>,
        output: Retained<AVCaptureVideoDataOutput>,
        sink: Retained<FrameSink>,
        shared: Arc<Shared>,
    }

    // SAFETY: as the module's Threads notes give for `Pending`: none of
    // these classes is bound to a thread, and the tests use the value on
    // one thread at a time, handing it over through dispatch.
    unsafe impl Send for Stoppable {}

    impl Stoppable {
        /// A stopped session and an output delivering to `queue`.
        fn new(queue: &DispatchQueue) -> Stoppable {
            let shared = Arc::new(Shared {
                latest: LatestSlot::default(),
                delivered: AtomicU64::new(0),
                wake: Box::new(|| {}),
            });
            let sink = FrameSink::new(shared.clone());
            // SAFETY: plain initializers.
            let (capture, output) =
                unsafe { (AVCaptureSession::new(), AVCaptureVideoDataOutput::new()) };
            // SAFETY: the delegate and its serial queue outlive the output's
            // use of them: `halt` detaches the delegate.
            unsafe {
                output.setSampleBufferDelegate_queue(
                    Some(ProtocolObject::from_ref(&*sink)),
                    Some(queue),
                );
            }
            Stoppable {
                capture,
                output,
                sink,
                shared,
            }
        }

        /// `halt` the session, as `Session::drop` does; returns whether
        /// the output's delegate was detached.
        fn halt(self, queue: &DispatchQueue) -> bool {
            halt(
                queue,
                &self.capture,
                &self.output,
                (self.sink.clone(), self.shared.clone()),
            );
            // SAFETY: a property read on a live output.
            unsafe { self.output.sampleBufferDelegate() }.is_none()
        }
    }

    #[test]
    fn a_session_halts_from_another_thread() {
        let queue = capture_queue();
        assert!(Stoppable::new(&queue).halt(&queue));
    }

    #[test]
    fn a_session_halts_on_its_own_capture_queue_without_trapping() {
        let queue = capture_queue();
        let session = Stoppable::new(&queue);
        let (tx, rx) = mpsc::channel();
        let inner = queue.clone();
        queue.exec_async(move || {
            let _ = tx.send(session.halt(&inner));
        });
        let detached = rx.recv_timeout(WAIT).expect("halt returns on its queue");
        assert!(detached);
        // The kept parts go in a block after it; let that run too.
        queue.exec_sync(|| {});
    }

    #[test]
    fn configuration_changes_never_overlap() {
        let inside = Arc::new(AtomicU64::new(0));
        let most = Arc::new(AtomicU64::new(0));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (inside, most) = (inside.clone(), most.clone());
                std::thread::spawn(move || {
                    for _ in 0..5 {
                        exclusively("test.camctl.overlap", || {
                            let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                            most.fetch_max(now, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(2));
                            inside.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("no thread panics");
        }
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_panic_while_configuring_does_not_wedge_later_changes() {
        let id = "test.camctl.panic";
        let panicked =
            std::thread::spawn(move || exclusively(id, || panic!("a bug mid-change"))).join();
        assert!(panicked.is_err());
        assert_eq!(exclusively(id, || 7), 7);
    }

    /// Hold `unique_id`'s configuration lock on another thread, as a
    /// change that never finishes would, until the returned sender is
    /// dropped. Returns once the lock is held.
    fn hold(unique_id: &'static str) -> (mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            exclusively(unique_id, || {
                let _ = held_tx.send(());
                let _ = release_rx.recv();
            });
        });
        held_rx.recv_timeout(WAIT).expect("the lock is taken");
        (release_tx, holder)
    }

    /// Take `unique_id`'s configuration lock on another thread; the
    /// receiver hears once it has.
    fn take(unique_id: &'static str) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            exclusively(unique_id, || {
                let _ = tx.send(());
            });
        });
        rx
    }

    #[test]
    fn configuring_one_camera_does_not_wait_for_another() {
        let (release, holder) = hold("test.camctl.wedged");
        take("test.camctl.other")
            .recv_timeout(WAIT)
            .expect("another camera configures while the first is stuck");
        drop(release);
        holder.join().expect("the holder finishes");
    }

    #[test]
    fn configuring_a_camera_waits_for_its_own_change_in_progress() {
        let (release, holder) = hold("test.camctl.busy");
        let taken = take("test.camctl.busy");
        assert!(
            taken.recv_timeout(Duration::from_millis(200)).is_err(),
            "a second change of the same camera waits"
        );
        drop(release);
        taken
            .recv_timeout(WAIT)
            .expect("and goes ahead once the first ends");
        holder.join().expect("the holder finishes");
    }

    #[test]
    fn an_open_cancelled_while_waiting_to_configure_changes_nothing() {
        let id = "test.camctl.cancel-wait";
        let (release, holder) = hold(id);
        let cancelled = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let waiter = {
            let cancelled = cancelled.clone();
            std::thread::spawn(move || {
                let mut configured = false;
                let result = exclusively_unless_cancelled(&cancelled, id, || configured = true);
                let _ = tx.send((result, configured));
            })
        };
        // Whether or not the waiter has reached the lock yet, it cannot
        // take it before the release below, so the cancel lands while it
        // waits.
        cancelled.store(true, Ordering::Release);
        drop(release);
        let (result, configured) = rx.recv_timeout(WAIT).expect("the waiter gets the lock");
        assert!(matches!(result, Err(CaptureError::Cancelled)), "{result:?}");
        assert!(!configured, "the camera's format was changed");
        waiter.join().expect("the waiter finishes");
        holder.join().expect("the holder finishes");
        // Not cancelled, the change runs.
        let result = exclusively_unless_cancelled(&AtomicBool::new(false), id, || 7);
        assert!(matches!(result, Ok(7)), "{result:?}");
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "test rates are small whole numbers of millihertz"
    )]
    fn listed(fps: f64) -> RateRange {
        RateRange {
            min_fps: fps,
            max_fps: fps,
            // SAFETY: CMTimeMake has no preconditions.
            min_duration: unsafe { CMTime::new(1000, (fps * 1000.0) as i32) },
        }
    }

    #[test]
    fn the_fastest_listed_rate_within_the_cap_wins() {
        let ranges = [listed(60.0), listed(30.000_03), listed(15.0)];
        let duration = frame_duration_at_most(&ranges, 30.0).expect("30 fps is listed");
        assert_eq!((duration.value, duration.timescale), (1000, 30_000));
    }

    #[test]
    fn a_continuous_range_spanning_the_cap_streams_at_the_cap() {
        let ranges = [RateRange {
            min_fps: 1.0,
            ..listed(60.0)
        }];
        let duration = frame_duration_at_most(&ranges, 30.0).expect("1 to 60 fps spans 30");
        assert_eq!((duration.value, duration.timescale), (1, 30));
    }

    #[test]
    fn a_format_only_faster_than_the_cap_gets_no_duration() {
        assert!(frame_duration_at_most(&[listed(60.0)], 30.0).is_none());
    }
}
