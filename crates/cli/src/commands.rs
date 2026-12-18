//! The commands that drive one opened camera, over any [`Transport`] so
//! tests can run them against a fake.
//!
//! Directions: `get` and `set pan-tilt` use the camera's own pan sign (an
//! OBSBOT turns left for a positive pan), while `point` always takes and
//! prints degrees right and up, whichever way the camera's axis runs.

use std::io::Write;
use std::time::Duration;

use anyhow::{Context as _, Result};
use camctl_core::motion::sleep_aim;
use camctl_core::pose::Pose;
use camctl_core::probe::{Probed, Retry, probe};
use camctl_core::quirks::CameraQuirks;
use camctl_uvc::{
    Camera, CameraError, Control, ControlInfo, ControlRange, FormatKind, Shape, Transport,
    TransportError, Value,
};
use serde_json::json;

use crate::exit::{self, Exit};
use crate::explain;
use crate::values::{self, degrees, format};

/// The pause between a probe's retries: `std::thread::sleep`, or nothing
/// in tests.
pub type Pause<'a> = &'a mut dyn FnMut(Duration);

/// `controls`: every supported control with its value and range.
pub fn controls<T: Transport>(cam: &Camera<T>, json: bool, out: &mut dyn Write) -> Result<()> {
    let mut rows = Vec::new();
    for c in cam.topology().supported_controls() {
        let value = cam
            .get(c)
            .map_err(|e| format!("{:#}", anyhow::Error::from(e)));
        let range = cam.range(c).ok();
        if json {
            rows.push(control_json(
                c,
                value.as_ref().ok(),
                range.as_ref(),
                value.as_ref().err().map(String::as_str),
            ));
        } else {
            let current = value.map_or_else(|e| format!("({e})"), |v| format(c, &v));
            let range = range.map(|r| describe_range(c, &r)).unwrap_or_default();
            writeln!(out, "{:<30} {current}{range}", c.key())?;
        }
    }
    if json {
        writeln!(out, "{}", serde_json::Value::Array(rows))?;
    }
    Ok(())
}

/// One control as JSON: `{"key", "name", "value", "min", "max", "step",
/// "default", "error"}`. Values are strings in the form `set` takes, or
/// null when the camera does not report them; `error` is null unless the
/// value could not be read.
pub fn control_json(
    c: Control,
    value: Option<&Value>,
    range: Option<&ControlRange>,
    error: Option<&str>,
) -> serde_json::Value {
    let text = |v: Option<&Value>| v.map(|v| format(c, v));
    let range = range.copied().unwrap_or_default();
    json!({
        "key": c.key(),
        "name": c.to_string(),
        "value": text(value),
        "min": text(range.min.as_ref()),
        "max": text(range.max.as_ref()),
        "step": text(range.step.as_ref()),
        "default": text(range.default.as_ref()),
        "error": error,
    })
}

/// "[min..max step s, default d]", leaving out what the device does not
/// report and anything meaningless for the control's shape.
fn describe_range(c: Control, r: &ControlRange) -> String {
    if matches!(c.spec().shape, Shape::Bool) {
        return r
            .default
            .map(|d| format!("  [default {}]", format(c, &d)))
            .unwrap_or_default();
    }
    if c == Control::AeMode {
        return r
            .step
            .map(|s| format!("  [modes {}]", format(c, &s)))
            .unwrap_or_default();
    }
    let f = |v: Option<Value>| v.map(|v| format(c, &v));
    let mut parts = Vec::new();
    if let (Some(min), Some(max)) = (f(r.min), f(r.max)) {
        parts.push(format!("{min}..{max}"));
    }
    if let Some(step) = f(r.step).filter(|_| matches!(r.step, Some(Value::Int(_)))) {
        parts.push(format!("step {step}"));
    }
    if let Some(default) = f(r.default) {
        parts.push(format!("default {default}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("  [{}]", parts.join(", "))
    }
}

/// `formats`: the streaming formats and frame rates. As JSON, an array of
/// `{"format", "width", "height", "fps"}`.
pub fn formats<T: Transport>(cam: &Camera<T>, json: bool, out: &mut dyn Write) -> Result<()> {
    let mut rows = Vec::new();
    for f in &cam.topology().formats {
        let name = match f.kind {
            FormatKind::Mjpeg => "MJPEG".to_owned(),
            FormatKind::Uncompressed(cc) | FormatKind::FrameBased(cc) => {
                String::from_utf8_lossy(&cc).into_owned()
            }
        };
        for fr in &f.frames {
            if json {
                rows.push(json!({
                    "format": name,
                    "width": fr.width,
                    "height": fr.height,
                    "fps": fr.fps(),
                }));
            } else {
                let fps: Vec<String> = fr.fps().iter().map(|v| format!("{v}")).collect();
                writeln!(
                    out,
                    "{name:<6} {}x{} @ {} fps",
                    fr.width,
                    fr.height,
                    fps.join(", ")
                )?;
            }
        }
    }
    if json {
        writeln!(out, "{}", serde_json::Value::Array(rows))?;
    }
    Ok(())
}

/// `get`: one control's value, in the form `set` takes. As JSON, the
/// object [`control_json`] describes, range included.
pub fn get<T: Transport>(
    cam: &Camera<T>,
    c: Control,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let value = cam.get(c)?;
    if json {
        let range = cam.range(c).ok();
        writeln!(
            out,
            "{}",
            control_json(c, Some(&value), range.as_ref(), None)
        )?;
    } else {
        writeln!(out, "{}", format(c, &value))?;
    }
    Ok(())
}

/// What `set` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetRequest {
    /// The control.
    pub control: Control,
    /// The value as typed: absolute, or a change with `by`.
    pub value: String,
    /// The value is a change from the current one.
    pub by: bool,
    /// For a move: how long to move before sending the stop.
    pub duration: Option<Duration>,
}

/// Waits out a timed move. One is made, catching signals, just before
/// the move is sent, and dropped only after its stop, so a signal at any
/// point in between still lets camctl send the stop before it exits.
pub trait Hold {
    /// Wait `duration`, or until a signal arrives; false when one cut the
    /// wait short.
    fn wait(&mut self, duration: Duration) -> bool;
    /// How camctl should exit for the signal caught since this hold was
    /// made, if any.
    fn caught(&self) -> Option<Exit>;
}

/// Starts a [`Hold`] for a timed move.
pub type Catch<'a> = &'a mut dyn FnMut() -> Result<Box<dyn Hold>>;

/// `set`: write one control. An absolute value is checked against the
/// camera's range first; a change (`--by`) is added to the current value
/// and held inside the range. A range the camera does not report is not
/// checked, but one it fails to answer for is an error. A move with a
/// duration is stopped after it: `catch` starts the [`Hold`] that waits,
/// before the move is sent, and the stop goes out on every path once the
/// move has been sent, a failed write or a panic included. A refused write
/// is explained (see [`explain::refused_write`]); `selector` is the
/// `--camera` argument to repeat in the suggested command. After a write
/// that is not a timed move, prints the value read back: as text
/// `KEY = VALUE`, or with `json` the object [`control_json`] describes,
/// whose `error` says why a read-back failed.
pub fn set<T: Transport>(
    cam: &Camera<T>,
    request: &SetRequest,
    json: bool,
    selector: Option<&str>,
    catch: Catch<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let c = request.control;
    let key = c.key();
    let moves = values::is_move(c);
    if request.duration.is_some() && !moves {
        return Err(exit::usage(format!(
            "--for applies only to the *-move controls, not {key}"
        )));
    }
    let value = if request.by {
        let delta = values::parse_delta(c, &request.value)?;
        let current = cam.get(c).with_context(|| format!("reading {key}"))?;
        let Some(current) = current.as_int() else {
            return Err(exit::rejected(format!("{key} did not read as a number")));
        };
        Value::Int(values::add_delta(current, delta, &range(cam, c)?))
    } else {
        let value = values::parse_absolute(c, &request.value)?;
        if !moves {
            values::check_range(c, value, &range(cam, c)?)?;
        }
        value
    };
    let Some(duration) = request.duration else {
        write(cam, c, value, selector)?;
        return read_back(cam, c, json, out);
    };
    // Dropped in reverse: the stop goes out before signals are released.
    let mut hold = catch()?;
    let moving = Moving {
        cam,
        control: c,
        stop: Some(values::stopped(value)),
        selector,
    };
    if let Err(e) = write(cam, c, value, selector) {
        // A camera that refused the move never started it, and would
        // refuse the stop too: sending one only adds a confusing error.
        if refused(&e) {
            moving.disarm();
        }
        return Err(e);
    }
    let finished = hold.wait(duration);
    moving.stop().with_context(|| format!("stopping {key}"))?;
    match hold.caught() {
        None if finished => Ok(()),
        caught => {
            let exit = caught.unwrap_or(Exit::Interrupted);
            let what = match exit {
                Exit::Terminated => "terminated",
                Exit::HungUp => "hung up",
                _ => "interrupted",
            };
            Err(exit::signalled(exit, format!("{what}; {key} stopped")))
        }
    }
}

/// `c`'s range, or an empty one when the camera does not report it or
/// lacks the control. A camera that fails to answer is an error.
fn range<T: Transport>(cam: &Camera<T>, c: Control) -> Result<ControlRange> {
    match cam.range(c) {
        Ok(range) => Ok(range),
        Err(
            CameraError::Unsupported(_)
            | CameraError::Request {
                source: TransportError::Stall,
                ..
            },
        ) => Ok(ControlRange::default()),
        Err(e) => Err(anyhow::Error::from(e).context(format!("reading {}'s range", c.key()))),
    }
}

/// After a write, print the value read back. The write succeeded, so a
/// read-back that fails (relative controls often cannot be read) is worth
/// a note, not a failure.
fn read_back<T: Transport>(
    cam: &Camera<T>,
    c: Control,
    json: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let key = c.key();
    match (cam.get(c), json) {
        (Ok(v), false) => writeln!(out, "{key} = {}", format(c, &v))?,
        (Err(e), false) => eprintln!("{key}: set (read-back unavailable: {e:#})"),
        (read, true) => {
            let read = read.map_err(|e| format!("{:#}", anyhow::Error::from(e)));
            let range = cam.range(c).ok();
            writeln!(
                out,
                "{}",
                control_json(
                    c,
                    read.as_ref().ok(),
                    range.as_ref(),
                    read.as_ref().err().map(String::as_str)
                )
            )?;
        }
    }
    Ok(())
}

/// Whether `e` says the camera refused (stalled) a request, rather than
/// failing to answer one it may have carried out.
fn refused(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<CameraError>(),
            Some(CameraError::Request {
                source: TransportError::Stall,
                ..
            })
        )
    })
}

/// A move that has been, or is about to be, sent. [`Moving::stop`] sends
/// its stop; if that never happens, because a write failed or something
/// panicked, dropping it sends the stop instead, unless
/// [`Moving::disarm`] said the move never started.
struct Moving<'a, T: Transport> {
    cam: &'a Camera<T>,
    control: Control,
    /// The stop, until it has been sent.
    stop: Option<Value>,
    selector: Option<&'a str>,
}

impl<T: Transport> Moving<'_, T> {
    /// Send the stop.
    fn stop(mut self) -> Result<()> {
        match self.stop.take() {
            Some(stop) => write(self.cam, self.control, stop, self.selector),
            None => Ok(()),
        }
    }

    /// Forget the stop: the camera refused the move, so it never started.
    fn disarm(mut self) {
        self.stop = None;
    }
}

impl<T: Transport> Drop for Moving<'_, T> {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take()
            && let Err(e) = self.cam.set(self.control, stop)
        {
            // eprintln! panics when stderr fails, and a panic in a drop
            // during unwinding aborts.
            exit::complain(format_args!(
                "camctl: stopping {}: {:#}",
                self.control.key(),
                anyhow::Error::from(e)
            ));
        }
    }
}

/// Set `c`, explaining a stall in terms of the camera's automatic modes.
fn write<T: Transport>(
    cam: &Camera<T>,
    c: Control,
    value: Value,
    selector: Option<&str>,
) -> Result<()> {
    match cam.set(c, value) {
        Ok(()) => Ok(()),
        Err(
            e @ CameraError::Request {
                source: TransportError::Stall,
                ..
            },
        ) => {
            let disabled = cam.info(c).ok().map(ControlInfo::disabled_by_auto);
            Err(anyhow::Error::from(e).context(explain::refused_write(c, disabled, selector)))
        }
        Err(e) => Err(e.into()),
    }
}

/// Read where the camera points and how far it turns.
fn probed<T: Transport>(cam: &Camera<T>, pause: Pause<'_>) -> Result<Probed> {
    Ok(probe(cam, Retry::default(), pause)?)
}

/// `point` with no arguments: where the camera points, in degrees right
/// and up, and its zoom. As text `right R up U zoom Z`, leaving out what
/// the camera lacks; as JSON `{"right", "up", "zoom"}` with nulls.
pub fn aim<T: Transport>(
    cam: &Camera<T>,
    quirks: CameraQuirks,
    json: bool,
    pause: Pause<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let probed = probed(cam, pause)?;
    if !probed.can_aim() && !probed.can_zoom() {
        return Err(exit::rejected("this camera can neither aim nor zoom"));
    }
    let sign = quirks.pan.sign();
    let right = probed.aim.map(|a| degrees(a.pan * sign));
    let up = probed.aim.map(|a| degrees(a.tilt));
    let zoom = probed.zoom.map(|z| degrees(z.zoom));
    if json {
        writeln!(out, "{}", aim_json(right, up, zoom))?;
    } else {
        let mut parts = Vec::new();
        if let (Some(right), Some(up)) = (right, up) {
            parts.push(format!("right {right} up {up}"));
        }
        if let Some(zoom) = zoom {
            parts.push(format!("zoom {zoom}"));
        }
        writeln!(out, "{}", parts.join(" "))?;
    }
    Ok(())
}

/// `point RIGHT UP`: aim the camera, in degrees right and up from centre
/// whatever its own pan sign. With `by`, turn by that much from where it
/// points, stopping at the ends of its range; without, refuse an aim
/// outside the range. With `json`, prints the aim sent and the zoom, in
/// the shape [`aim`] prints; without, prints nothing.
pub fn point<T: Transport>(
    cam: &Camera<T>,
    quirks: CameraQuirks,
    (right, up): (f64, f64),
    by: bool,
    json: bool,
    pause: Pause<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let probed = probed(cam, pause)?;
    let Some(aim) = probed.aim else {
        return Err(exit::rejected(
            "this camera cannot aim, or does not report how far it pans and tilts",
        ));
    };
    let sign = quirks.pan.sign();
    let (pan, tilt) = if by {
        (
            aim.pan_limits.clamp(aim.pan + right * sign),
            aim.tilt_limits.clamp(aim.tilt + up),
        )
    } else {
        let (pan, tilt) = (right * sign, up);
        let (lo, hi) = (aim.pan_limits.min() * sign, aim.pan_limits.max() * sign);
        let (lo, hi) = (lo.min(hi), lo.max(hi));
        if !(lo..=hi).contains(&right) {
            return Err(exit::rejected(format!(
                "point: right {} is outside the camera's range {}..{} degrees",
                degrees(right),
                degrees(lo),
                degrees(hi)
            )));
        }
        let (lo, hi) = (aim.tilt_limits.min(), aim.tilt_limits.max());
        if !(lo..=hi).contains(&tilt) {
            return Err(exit::rejected(format!(
                "point: up {} is outside the camera's range {}..{} degrees",
                degrees(tilt),
                degrees(lo),
                degrees(hi)
            )));
        }
        (pan, tilt)
    };
    cam.set(
        Control::PanTiltAbsolute,
        Value::pan_tilt_from_degrees(pan, tilt)?,
    )?;
    if json {
        let zoom = probed.zoom.map(|z| degrees(z.zoom));
        writeln!(
            out,
            "{}",
            aim_json(Some(degrees(pan * sign)), Some(degrees(tilt)), zoom)
        )?;
    }
    Ok(())
}

/// An aim as JSON, `{"right", "up", "zoom"}`: each number as printed in
/// text, or null when the camera lacks it.
fn aim_json(right: Option<String>, up: Option<String>, zoom: Option<String>) -> serde_json::Value {
    let number = |text: Option<String>| text.and_then(|t| t.parse::<serde_json::Number>().ok());
    json!({ "right": number(right), "up": number(up), "zoom": number(zoom) })
}

/// `home`: centre the camera and zoom all the way out.
pub fn home<T: Transport>(cam: &Camera<T>, pause: Pause<'_>) -> Result<()> {
    let probed = probed(cam, pause)?;
    if !probed.can_aim() && !probed.can_zoom() {
        return Err(exit::rejected("this camera can neither aim nor zoom"));
    }
    if let Some(aim) = probed.aim {
        cam.set(
            Control::PanTiltAbsolute,
            Value::pan_tilt_from_degrees(aim.pan_limits.clamp(0.0), aim.tilt_limits.clamp(0.0))?,
        )?;
    }
    if let Some(zoom) = probed.zoom {
        cam.set(Control::ZoomAbsolute, Value::Int(whole(zoom.limits.min())))?;
    }
    Ok(())
}

/// `sleep`: pan centred, the lens tilted as far down as the camera obeys.
pub fn sleep<T: Transport>(cam: &Camera<T>, quirks: CameraQuirks, pause: Pause<'_>) -> Result<()> {
    let Some(aim) = probed(cam, pause)?.aim else {
        return Err(exit::rejected(
            "this camera cannot aim, or does not report how far it pans and tilts, so it cannot point down to sleep",
        ));
    };
    let (pan, tilt) = sleep_aim(aim.pan_limits, aim.tilt_limits, quirks.sleep_tilt);
    cam.set(
        Control::PanTiltAbsolute,
        Value::pan_tilt_from_degrees(pan, tilt)?,
    )?;
    Ok(())
}

/// `wake`: back to `saved`, the pose camctl.app remembered for this
/// camera (pan, tilt and zoom), or to centre with zoom left alone when it
/// remembered none. Sends only what the camera has: a camera without pan
/// and tilt still gets its zoom back. Rejected when there is nothing it
/// can send.
pub fn wake<T: Transport>(cam: &Camera<T>, saved: Option<Pose>) -> Result<()> {
    let topology = cam.topology();
    let aims = topology.supports(Control::PanTiltAbsolute);
    let zoom = saved
        .filter(|_| topology.supports(Control::ZoomAbsolute))
        .map(|pose| Value::Int(whole(pose.zoom)));
    if !aims && zoom.is_none() {
        return Err(exit::rejected(if saved.is_some() {
            "this camera can neither aim nor zoom"
        } else {
            "this camera cannot aim, and camctl.app saved no zoom for it"
        }));
    }
    if aims {
        let aim = match saved {
            Some(pose) => Value::pan_tilt_from_degrees(pose.pan, pose.tilt)?,
            None => Value::PanTilt { pan: 0, tilt: 0 },
        };
        cam.set(Control::PanTiltAbsolute, aim)?;
    }
    if let Some(zoom) = zoom {
        cam.set(Control::ZoomAbsolute, zoom)?;
    }
    Ok(())
}

/// A zoom position in the camera's whole units.
#[expect(
    clippy::cast_possible_truncation,
    reason = "zoom positions are small whole numbers; `as` saturates anything else"
)]
fn whole(v: f64) -> i64 {
    v.round() as i64
}
