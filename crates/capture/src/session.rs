//! The AVFoundation side: devices, permission, and a capture session that
//! keeps only the newest frame.
//!
//! # Threads
//!
//! None of the AVFoundation capture classes used here is bound to a thread:
//! their headers put no main-thread (or main-actor) requirement on them,
//! and Apple's guidance is to set a session up and start it on a private
//! serial queue so the main queue is never blocked. What they do need is
//! serialized access. A [`Session`] therefore stays on the thread that owns
//! it (it is not `Send`), hops to its serial capture queue for the blocking
//! calls, and [`Session::open`] builds one entirely on that queue before
//! handing it, whole, to the main thread.

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use camctl_core::identity::UsbIdentity;
use dispatch2::{DispatchObject, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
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
// object whose retain and release (CFRetain, CFRelease) are atomic, so the
// retain may be taken, moved and released on any thread. Its other
// operations read immutable attributes (dimensions, pixel format). The
// buffer comes from AVFoundation's buffer pool, which does not write to a
// buffer it has delivered: the pool reuses it only once every retain on it
// is released. Writing pixels needs the base address, a raw pointer whose
// use is the writer's own unsafe obligation.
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
#[must_use]
pub fn unique_id_of(object: &AnyObject) -> Option<String> {
    let device = object.downcast_ref::<AVCaptureDevice>()?;
    // SAFETY: a property read on a live device.
    Some(unsafe { device.uniqueID() }.to_string())
}

/// Every external and built-in video camera.
#[must_use]
pub fn devices() -> Vec<Device> {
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
    let found = unsafe { discovery.devices() };
    found.iter().map(Device::from_av).collect()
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
                (shared.wake)();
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

/// Stream the format `policy::choose` picks for `want` from `device`, at
/// the fastest supported rate no higher than [`PREVIEW_MAX_FPS`]. Blocks
/// while the camera switches. See [`Session::configure_for`].
fn configure(device: &Device, want: Want) -> Result<Option<Candidate>, CaptureError> {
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
    let result = objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
        // SAFETY: the device is locked for configuration, and the format
        // comes from the device's own list.
        unsafe { av.setActiveFormat(format) };
        if let Some(duration) = duration {
            // SAFETY: still locked, and the duration comes from (or lies
            // within) the format's own rate ranges.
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

/// The capture session, carried onto the capture queue.
struct SessionOnQueue(Retained<AVCaptureSession>);
// SAFETY: Apple documents startRunning and stopRunning as blocking calls to
// make on a background serial queue, which is all this wrapper is used for.
// Retain and release are atomic. `Session::drop` waits for the queue with
// `exec_sync`, so every clone sent there is released before the session is.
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
// SAFETY: the only thread-bound content is the `Device`'s AVCaptureDevice,
// and AVCaptureDevice is not bound to a thread: AVFoundation's headers put
// no main-thread requirement on it, and Apple's capture samples (AVCam) open
// and configure their devices on a private serial session queue rather
// than the main thread, as the capture queue does here. A device is shared
// process-wide anyway (AVFoundation updates its properties from its own
// threads), and changes to its configuration are serialized by
// lockForConfiguration, which `configure` holds around every change. Retain
// and release are atomic, so a caller keeping a clone of the `Device` is
// fine.
unsafe impl Send for SourceToQueue {}

impl SourceToQueue {
    /// Unwrap on the queue; see [`SessionOnQueue::into_inner`].
    fn into_inner(self) -> Source {
        self.0
    }
}

/// What [`Session::open_from`] builds on the capture queue: the parts of a
/// session and what configuring it did, or why it could not be opened.
type Built = Result<(Parts, Result<Option<Candidate>, CaptureError>), CaptureError>;

/// [`Built`] on its way back from the capture queue.
struct BuiltFromQueue(Built);
// SAFETY: the parts are made and configured on the capture queue, which is
// done with them by the time they are sent: this value is the last thing
// the queue's block produces, and the dispatch_async that carries it on
// orders all of the block's work before the delivery block runs. Nothing
// else holds them yet (the session is not running, so no frame callback can
// run). AVCaptureSession, AVCaptureDeviceInput, AVCaptureVideoDataOutput
// and AVCaptureDevice are not bound to a thread: AVFoundation's headers put
// no main-thread requirement on them, and Apple's capture samples create a
// session on the main thread and configure it on a private serial queue.
// They only need access serialized, which handing every one of them over at
// once provides. `FrameSink` is not MainThreadOnly and its ivars are Send
// and Sync; the queue handle and `Arc<Shared>` are Send already.
unsafe impl Send for BuiltFromQueue {}

impl BuiltFromQueue {
    /// Unwrap on the delivery queue; see [`SessionOnQueue::into_inner`].
    fn into_inner(self) -> Built {
        self.0
    }
}

/// The label of every session's serial capture queue.
const CAPTURE_QUEUE: &str = "us.ainslies.camctl.capture";

/// What a [`Session`] is made of, before it is pinned to a thread.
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
        // SAFETY: setters on a live output. The settings name a pixel format
        // the output supports, and the delegate and the serial queue it is
        // called on are kept alive (by `Parts`, then `Session`) for as long
        // as the output.
        unsafe {
            output.setAlwaysDiscardsLateVideoFrames(true);
            output.setVideoSettings(Some(&settings));
            output.setSampleBufferDelegate_queue(
                Some(ProtocolObject::from_ref(&*sink)),
                Some(&queue),
            );
        }
        // SAFETY: a live session, not running; the matching commit follows
        // on every path.
        unsafe { capture.beginConfiguration() };
        let added = add_input_and_output(&capture, &input, &output);
        let mirrored = added && mirror(&output);
        // SAFETY: balances the begin above.
        unsafe { capture.commitConfiguration() };
        if !added {
            return Err(CaptureError::Session);
        }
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

/// Find the camera `source` names and build a configured session for it,
/// on the capture queue (see [`Session::open_from`]).
fn open_on_queue(
    source: Source,
    want: Want,
    wake: Wake,
    queue: DispatchRetained<DispatchQueue>,
) -> Built {
    if authorization() != Authorization::Authorized {
        return Err(CaptureError::NotAuthorized);
    }
    let device = match source {
        Source::Device(device) => device,
        Source::UniqueId(id) => devices()
            .into_iter()
            .find(|d| d.unique_id == id)
            .ok_or(CaptureError::NotConnected)?,
    };
    let parts = Parts::build(device, wake, queue)?;
    let format = configure(&parts.device, want);
    Ok((parts, format))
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

/// A session built by [`Session::open`] or [`Session::open_unique_id`].
#[derive(Debug)]
#[non_exhaustive]
pub struct Opened {
    /// The session, stopped. Call [`Session::start`] to stream.
    pub session: Session,
    /// What configuring the camera for the `want` passed in did, as
    /// [`Session::configure_for`] reports it. An error here leaves the
    /// session usable, streaming whatever format the camera already had.
    pub format: Result<Option<Candidate>, CaptureError>,
}

/// A running (or stopped) capture from one camera.
///
/// A `Session` stays on the thread that made it (the main thread, in the
/// app). Dropping one waits for its capture queue with `exec_sync`, which
/// would trap if it ran on that queue, so a `Session` is not `Send` and
/// cannot be moved there:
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
    _sink: Retained<FrameSink>,
    queue: DispatchRetained<DispatchQueue>,
    shared: Arc<Shared>,
    /// Keeps `Session` off other threads (it is neither `Send` nor `Sync`)
    /// whatever its other fields are, since `Drop` relies on never running
    /// on the capture queue.
    _pinned: PhantomData<*const ()>,
}

impl Session {
    /// Build a stopped session for `device`, on this thread. Blocks while
    /// AVFoundation opens the camera; [`Session::open`] does not. `wake` is
    /// called (on the capture queue) when a frame arrives and none is
    /// waiting to be taken.
    pub fn new(
        device: Device,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Session, CaptureError> {
        let queue = DispatchQueue::new(CAPTURE_QUEUE, DispatchQueueAttr::SERIAL);
        Parts::build(device, Box::new(wake), queue).map(Session::from_parts)
    }

    /// Open `device` without blocking the calling thread: build a session
    /// for it and configure it for `want` (as [`Session::configure_for`]
    /// does) on the session's own serial capture queue, then call `done`
    /// with the result on the main thread, from the main dispatch queue.
    /// The session comes back stopped.
    ///
    /// `wake` is called on the capture queue, as for [`Session::new`].
    /// `done` runs only once the main thread services the main queue (an
    /// AppKit or GPUI run loop does); it is `Send` because it travels
    /// through the capture queue, but it is only ever called on the main
    /// thread, which is where the `Session` it receives must stay.
    pub fn open(
        device: Device,
        want: Want,
        wake: impl Fn() + Send + Sync + 'static,
        done: impl FnOnce(Result<Opened, CaptureError>) + Send + 'static,
    ) {
        Self::open_from(
            Source::Device(device),
            want,
            Box::new(wake),
            DispatchQueue::main().retain(),
            done,
        );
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
    ) {
        Self::open_from(
            Source::UniqueId(unique_id.into()),
            want,
            Box::new(wake),
            DispatchQueue::main().retain(),
            done,
        );
    }

    /// The asynchronous open, delivering to `deliver` (the main queue,
    /// outside tests).
    fn open_from(
        source: Source,
        want: Want,
        wake: Wake,
        deliver: DispatchRetained<DispatchQueue>,
        done: impl FnOnce(Result<Opened, CaptureError>) + Send + 'static,
    ) {
        let queue = DispatchQueue::new(CAPTURE_QUEUE, DispatchQueueAttr::SERIAL);
        let source = SourceToQueue(source);
        let frames_queue = queue.clone();
        hop(
            &queue,
            deliver,
            move || BuiltFromQueue(open_on_queue(source.into_inner(), want, wake, frames_queue)),
            move |built: BuiltFromQueue| {
                done(built.into_inner().map(|(parts, format)| Opened {
                    session: Session::from_parts(parts),
                    format,
                }));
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
            _sink: sink,
            queue,
            shared,
            _pinned: PhantomData,
        }
    }

    /// Stream the format `policy::choose` picks for `want`, at the fastest
    /// supported rate no higher than 30 fps. Leaves the format alone while
    /// another app is using the camera, since changing it would change
    /// their stream too. Returns what is being streamed when camctl set it.
    /// Blocks while the camera switches.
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
    /// without blocking its own thread.
    pub fn when_idle(&self, f: impl FnOnce() + Send + 'static) {
        self.queue.exec_async(f);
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
        // `Session` is not Send (see `_pinned`), so it is never dropped on
        // the capture queue itself, where exec_sync would trap. (`Parts`
        // has no Drop, so an open that fails on the queue is safe there.)
        let session = SessionOnQueue(self.capture.clone());
        self.queue.exec_sync(move || {
            let session = session.into_inner();
            // SAFETY: as in `stop`: a live, retained AVCaptureSession, and
            // stopRunning has no other preconditions.
            unsafe { session.stopRunning() }
        });
        // SAFETY: clearing the delegate with a nil queue is allowed.
        unsafe { self.output.setSampleBufferDelegate_queue(None, None) };
        // A barrier: any callback already queued finishes before the sink
        // and the shared state are released.
        self.queue.exec_sync(|| {});
    }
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

    const WAIT: Duration = Duration::from_secs(10);

    #[test]
    fn hop_builds_on_the_work_queue_and_delivers_on_the_other() {
        let work = DispatchQueue::new("test.camctl.work", DispatchQueueAttr::SERIAL);
        let deliver = DispatchQueue::new("test.camctl.deliver", DispatchQueueAttr::SERIAL);
        let (tx, rx) = mpsc::channel();
        hop(&work, deliver, current_label, move |built: String| {
            tx.send((built, current_label()))
                .expect("the test waits for this message");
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
            move || built_tx.send(()).expect("the test waits for this message"),
            move |()| done_tx.send(()).expect("the test waits for this message"),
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
        Session::open_from(
            Source::UniqueId("0xnot-a-camera".to_owned()),
            Want {
                width: 960,
                height: 540,
                max_width: 1920,
            },
            Box::new(|| {}),
            deliver,
            move |opened: Result<Opened, CaptureError>| {
                let error = opened.err();
                tx.send((error, current_label()))
                    .expect("the test waits for this message");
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
