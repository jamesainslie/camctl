//! Reading what a freshly opened camera can do: where it points, how far
//! it pans, tilts and zooms, and in what steps.
//!
//! A camera that is still starting its stream may stall or time out
//! briefly, so every read is tried a few times ([`Retry`]). The pause
//! between tries is a caller-supplied function, so tests need not sleep.
//!
//! The probe tells refusal from silence. A camera that stalls a request
//! (or answers with bytes that do not decode) does not have that control
//! in any useful sense, and the probe carries on without it. A camera that
//! does not answer at all has a link that is not working yet; that fails
//! the probe only when nothing else answered either, so a camera that
//! answers zoom but not pan and tilt still opens with zoom.

use std::time::Duration;

use camctl_uvc::{Camera, CameraError, Control, ControlRange, Transport, TransportError, Value};

use crate::motion::{Limits, PanDirection, Rig};

/// How often to try a read, and how long to wait between tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// Tries in all, the first included. Zero is taken as one.
    pub attempts: u32,
    /// The pause before each try after the first.
    pub pause: Duration,
}

impl Retry {
    /// Four tries, 150 ms apart: long enough for a camera starting its
    /// stream to settle.
    pub const CAMERA_WAKING: Retry = Retry {
        attempts: 4,
        pause: Duration::from_millis(150),
    };

    /// Call `read` until it succeeds or the tries run out, calling `sleep`
    /// with [`Retry::pause`] between tries. Returns the last result.
    pub fn run<T, E>(
        self,
        mut sleep: impl FnMut(Duration),
        mut read: impl FnMut() -> Result<T, E>,
    ) -> Result<T, E> {
        let mut last = read();
        for _ in 1..self.attempts {
            if last.is_ok() {
                break;
            }
            sleep(self.pause);
            last = read();
        }
        last
    }
}

impl Default for Retry {
    fn default() -> Self {
        Retry::CAMERA_WAKING
    }
}

/// Where a camera points and how far it can turn, in degrees, camera sign.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aim {
    /// Current pan.
    pub pan: f64,
    /// Current tilt, positive is up.
    pub tilt: f64,
    /// How far it pans.
    pub pan_limits: Limits,
    /// How far it tilts.
    pub tilt_limits: Limits,
}

/// A camera's zoom, in its own units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zoom {
    /// Current zoom.
    pub zoom: f64,
    /// How far it zooms.
    pub limits: Limits,
    /// The smallest change it takes, at least 1.
    pub step: f64,
}

/// What a probe found. A part is `None` when the camera does not have
/// that control, refused to read it, or reported it unusably.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Probed {
    /// Absolute pan and tilt.
    pub aim: Option<Aim>,
    /// Absolute zoom.
    pub zoom: Option<Zoom>,
}

impl Probed {
    /// Whether the camera can be aimed.
    #[must_use]
    pub fn can_aim(&self) -> bool {
        self.aim.is_some()
    }

    /// Whether the camera can be zoomed.
    #[must_use]
    pub fn can_zoom(&self) -> bool {
        self.zoom.is_some()
    }

    /// The zoom step, 1 when the camera cannot zoom.
    #[must_use]
    pub fn zoom_step(&self) -> f64 {
        self.zoom.map_or(1.0, |z| z.step)
    }

    /// A motion rig starting where the camera is. An axis the camera
    /// lacks sits at 0 with an empty range.
    #[must_use]
    pub fn rig(&self, pan_direction: PanDirection) -> Rig {
        let none = Limits::new(0.0, 0.0);
        let mut rig = Rig {
            pan: 0.0,
            tilt: 0.0,
            zoom: 0.0,
            pan_limits: none,
            tilt_limits: none,
            zoom_limits: none,
            pan_direction,
        };
        if let Some(aim) = self.aim {
            rig.pan = aim.pan;
            rig.tilt = aim.tilt;
            rig.pan_limits = aim.pan_limits;
            rig.tilt_limits = aim.tilt_limits;
        }
        if let Some(zoom) = self.zoom {
            rig.zoom = zoom.zoom;
            rig.zoom_limits = zoom.limits;
        }
        rig
    }
}

/// Why a probe failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProbeError {
    /// The camera answered nothing: `control` did not answer (timed out,
    /// disconnected or failed in transit) and nothing else answered
    /// either. The link is not working yet; a camera still waking, say.
    #[error("reading {control}")]
    NoAnswer {
        /// The control that did not answer.
        control: Control,
        /// How the read failed.
        #[source]
        source: CameraError,
    },
}

/// Pan and tilt limits in degrees from a reported range, its ends in
/// either order. `None` unless both ends are reported and finite.
#[must_use]
pub fn pan_tilt_limits(range: &ControlRange) -> Option<(Limits, Limits)> {
    let lo = range.min.and_then(|v| v.pan_tilt_degrees())?;
    let hi = range.max.and_then(|v| v.pan_tilt_degrees())?;
    Some((
        Limits::from_range(lo.0, hi.0)?,
        Limits::from_range(lo.1, hi.1)?,
    ))
}

/// Zoom limits and step from a reported range. What the camera does not
/// report is assumed: 0 to 100 in steps of 1. A step below 1 becomes 1.
#[must_use]
pub fn zoom_limits(range: &ControlRange) -> (Limits, f64) {
    #[expect(clippy::cast_precision_loss, reason = "zoom units are small integers")]
    let (min, max, step) = (
        range.min.and_then(|v| v.as_int()).unwrap_or(0) as f64,
        range.max.and_then(|v| v.as_int()).unwrap_or(100) as f64,
        range.step.and_then(|v| v.as_int()).unwrap_or(1).max(1) as f64,
    );
    // Integers converted to f64 are always finite, so `from_range` holds.
    (
        Limits::from_range(min, max).unwrap_or(Limits::new(min, max)),
        step,
    )
}

/// Read `camera`'s pan, tilt and zoom: current values and ranges. Each
/// read is tried as `retry` says, with `sleep` called between tries
/// (`std::thread::sleep` in the app). Blocking; call it off the UI thread.
pub fn probe<T: Transport>(
    camera: &Camera<T>,
    retry: Retry,
    mut sleep: impl FnMut(Duration),
) -> Result<Probed, ProbeError> {
    let pan_tilt = read_control(camera, Control::PanTiltAbsolute, retry, &mut sleep);
    let zoom = read_control(camera, Control::ZoomAbsolute, retry, &mut sleep);
    // Fail only when nothing the camera has answered (as opposed to
    // refused). Pan and tilt's error wins when both are silent.
    let (pan_tilt, zoom) = match (pan_tilt, zoom) {
        (Err(e), Err(_) | Ok(None)) | (Ok(None), Err(e)) => return Err(e),
        (pan_tilt, zoom) => (pan_tilt.ok().flatten(), zoom.ok().flatten()),
    };
    Ok(Probed {
        aim: pan_tilt.and_then(|(now, range)| aim_from(now, &range)),
        zoom: zoom.and_then(|(now, range)| zoom_from(now, &range)),
    })
}

fn aim_from(now: Value, range: &ControlRange) -> Option<Aim> {
    let (pan, tilt) = now.pan_tilt_degrees()?;
    let (pan_limits, tilt_limits) = pan_tilt_limits(range)?;
    Some(Aim {
        pan,
        tilt,
        pan_limits,
        tilt_limits,
    })
}

fn zoom_from(now: Value, range: &ControlRange) -> Option<Zoom> {
    let Value::Int(now) = now else {
        return None;
    };
    let (limits, step) = zoom_limits(range);
    #[expect(clippy::cast_precision_loss, reason = "zoom units are small integers")]
    let zoom = now as f64;
    Some(Zoom { zoom, limits, step })
}

/// The current value and range of `control`, read with retries. `None`
/// when the camera does not have the control or refuses the reads; an
/// error when it did not answer at all.
fn read_control<T: Transport>(
    camera: &Camera<T>,
    control: Control,
    retry: Retry,
    sleep: &mut impl FnMut(Duration),
) -> Result<Option<(Value, ControlRange)>, ProbeError> {
    if !camera.topology().supports(control) {
        return Ok(None);
    }
    let classify = |source: CameraError| {
        if is_silence(&source) {
            Err(ProbeError::NoAnswer { control, source })
        } else {
            Ok(None)
        }
    };
    let now = match retry.run(&mut *sleep, || camera.get(control)) {
        Ok(now) => now,
        Err(e) => return classify(e),
    };
    match retry.run(&mut *sleep, || camera.range(control)) {
        Ok(range) => Ok(Some((now, range))),
        Err(e) => classify(e),
    }
}

/// Whether a failed read means the camera did not answer, as opposed to
/// refusing (a stall) or answering something unusable.
fn is_silence(e: &CameraError) -> bool {
    matches!(e, CameraError::Request { source, .. } if !matches!(source, TransportError::Stall))
}
