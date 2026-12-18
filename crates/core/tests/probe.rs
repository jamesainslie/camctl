//! Reading where a camera points and how far it can go, through a fake
//! transport that never touches USB and a sleep that never sleeps.

#![expect(clippy::float_cmp, reason = "probed values are exact conversions")]

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use camctl_core::motion::{Limits, PanDirection, Rig};
use camctl_core::probe::{
    Aim, ProbeError, Probed, Retry, Zoom, pan_tilt_limits, probe, zoom_limits,
};
use camctl_uvc::{
    Camera, CameraError, CameraTerminal, Control, ControlBitmap, ControlRange, Request,
    RequestCode, Topology, Transport, TransportError, Value,
};

use RequestCode::{GetCur, GetMax, GetMin, GetRes};

/// How a control answers requests that have no scripted answer.
#[derive(Clone, Copy)]
enum Silence {
    /// The device stalls: it refuses the request.
    Stall,
    /// The device does not answer at all.
    Timeout,
}

/// Answers GETs by (request code, control) from a table. A request may
/// time out a set number of times before it is answered; one with no
/// answer fails the way `silence` says.
struct FakeTransport {
    answers: HashMap<(RequestCode, u8), Vec<u8>>,
    flaky: RefCell<HashMap<(RequestCode, u8), usize>>,
    silence: HashMap<u8, Silence>,
    sent: RefCell<usize>,
}

fn selector(control: Control) -> u8 {
    control.spec().selector
}

impl FakeTransport {
    fn new() -> Self {
        FakeTransport {
            answers: HashMap::new(),
            flaky: RefCell::new(HashMap::new()),
            silence: HashMap::new(),
            sent: RefCell::new(0),
        }
    }

    fn answer(mut self, code: RequestCode, control: Control, value: Value) -> Self {
        let bytes = value
            .encode(control.spec().shape)
            .expect("test values fit their controls");
        self.answers.insert((code, selector(control)), bytes);
        self
    }

    fn time_out_first(self, code: RequestCode, control: Control, times: usize) -> Self {
        self.flaky
            .borrow_mut()
            .insert((code, selector(control)), times);
        self
    }

    fn unanswered(mut self, control: Control, silence: Silence) -> Self {
        self.silence.insert(selector(control), silence);
        self
    }

    /// A camera at rest, centred, zoomed to 30 of 0..100 in steps of 1,
    /// with the Tiny 2 Lite's pan and tilt range.
    fn tiny_2_lite() -> Self {
        let pt = |pan: i32, tilt: i32| Value::PanTilt { pan, tilt };
        FakeTransport::new()
            .answer(GetCur, Control::PanTiltAbsolute, pt(36_000, -7_200))
            .answer(GetMin, Control::PanTiltAbsolute, pt(-468_000, -324_000))
            .answer(GetMax, Control::PanTiltAbsolute, pt(468_000, 324_000))
            .answer(GetCur, Control::ZoomAbsolute, Value::Int(30))
            .answer(GetMin, Control::ZoomAbsolute, Value::Int(0))
            .answer(GetMax, Control::ZoomAbsolute, Value::Int(100))
            .answer(GetRes, Control::ZoomAbsolute, Value::Int(1))
    }
}

impl Transport for FakeTransport {
    fn control_in(&self, req: &Request) -> Result<Vec<u8>, TransportError> {
        *self.sent.borrow_mut() += 1;
        let sel = u8::try_from(req.value >> 8).expect("the selector is the high byte");
        let key = (req.code, sel);
        if let Some(left) = self.flaky.borrow_mut().get_mut(&key)
            && *left > 0
        {
            *left -= 1;
            return Err(TransportError::Timeout);
        }
        if let Some(bytes) = self.answers.get(&key) {
            return Ok(bytes.clone());
        }
        match self.silence.get(&sel).copied().unwrap_or(Silence::Stall) {
            Silence::Stall => Err(TransportError::Stall),
            Silence::Timeout => Err(TransportError::Timeout),
        }
    }

    fn control_out(&self, _: &Request, _: &[u8]) -> Result<(), TransportError> {
        Ok(())
    }
}

/// A camera terminal advertising `controls`.
fn camera(controls: &[Control], transport: FakeTransport) -> Camera<FakeTransport> {
    let mut bits = vec![0u8; 3];
    for c in controls {
        let bit = c.spec().bit;
        bits[usize::from(bit / 8)] |= 1 << (bit % 8);
    }
    let topology = Topology {
        control_interface: 0,
        uvc_version: 0x0110,
        camera_terminal: Some(CameraTerminal {
            id: 1,
            controls: ControlBitmap::from(bits),
        }),
        processing_units: Vec::new(),
        extension_units: Vec::new(),
        formats: Vec::new(),
    };
    Camera::new(topology, transport)
}

const BOTH: [Control; 2] = [Control::PanTiltAbsolute, Control::ZoomAbsolute];

/// Runs a probe, recording each pause instead of sleeping.
fn run(camera: &Camera<FakeTransport>) -> (Result<Probed, ProbeError>, Vec<Duration>) {
    let mut slept = Vec::new();
    let probed = probe(camera, Retry::CAMERA_WAKING, |d| slept.push(d));
    (probed, slept)
}

#[test]
fn a_camera_reports_where_it_points_and_how_far_it_goes() {
    let cam = camera(&BOTH, FakeTransport::tiny_2_lite());
    let (probed, slept) = run(&cam);
    let probed = probed.expect("an answering camera probes");
    assert_eq!(
        probed.aim,
        Some(Aim {
            pan: 10.0,
            tilt: -2.0,
            pan_limits: Limits::new(-130.0, 130.0),
            tilt_limits: Limits::new(-90.0, 90.0),
        })
    );
    assert_eq!(
        probed.zoom,
        Some(Zoom {
            zoom: 30.0,
            limits: Limits::new(0.0, 100.0),
            step: 1.0,
        })
    );
    assert!(slept.is_empty(), "nothing failed, so nothing waited");
}

#[test]
fn the_probe_becomes_a_rig_in_the_cameras_pan_direction() {
    let cam = camera(&BOTH, FakeTransport::tiny_2_lite());
    let probed = run(&cam).0.expect("an answering camera probes");
    assert!(probed.can_aim() && probed.can_zoom());
    assert_eq!(probed.zoom_step(), 1.0);
    assert_eq!(
        probed.rig(PanDirection::LeftPositive),
        Rig {
            pan: 10.0,
            tilt: -2.0,
            zoom: 30.0,
            pan_limits: Limits::new(-130.0, 130.0),
            tilt_limits: Limits::new(-90.0, 90.0),
            zoom_limits: Limits::new(0.0, 100.0),
            pan_direction: PanDirection::LeftPositive,
        }
    );
}

#[test]
fn a_waking_camera_is_asked_again_after_a_pause() {
    let transport =
        FakeTransport::tiny_2_lite().time_out_first(GetCur, Control::PanTiltAbsolute, 2);
    let cam = camera(&BOTH, transport);
    let (probed, slept) = run(&cam);
    assert!(probed.expect("the third try answers").can_aim());
    assert_eq!(slept, vec![Duration::from_millis(150); 2]);
}

#[test]
fn a_camera_that_never_answers_is_an_error_after_every_try() {
    let transport = FakeTransport::new()
        .unanswered(Control::PanTiltAbsolute, Silence::Timeout)
        .unanswered(Control::ZoomAbsolute, Silence::Timeout);
    let cam = camera(&BOTH, transport);
    let (probed, slept) = run(&cam);
    let Err(ProbeError::NoAnswer { control, source }) = probed else {
        panic!("a silent camera is an error, got {probed:?}");
    };
    assert_eq!(control, Control::PanTiltAbsolute);
    assert!(matches!(
        source,
        CameraError::Request {
            source: TransportError::Timeout,
            ..
        }
    ));
    // Four tries at each of the two current values, three pauses each.
    assert_eq!(slept.len(), 6);
    assert_eq!(*cam.transport().sent.borrow(), 8);
}

#[test]
fn the_error_names_what_did_not_answer() {
    let transport = FakeTransport::new().unanswered(Control::PanTiltAbsolute, Silence::Timeout);
    let cam = camera(&[Control::PanTiltAbsolute], transport);
    let err = run(&cam).0.expect_err("a silent camera is an error");
    assert_eq!(err.to_string(), "reading Pan and tilt");
}

#[test]
fn a_camera_that_refuses_pan_and_tilt_opens_with_zoom() {
    let mut transport = FakeTransport::tiny_2_lite();
    transport
        .answers
        .retain(|(_, sel), _| *sel != selector(Control::PanTiltAbsolute));
    let cam = camera(&BOTH, transport);
    let probed = run(&cam).0.expect("a refusal is not a failure");
    assert!(!probed.can_aim());
    assert!(probed.can_zoom());
}

#[test]
fn a_camera_silent_on_pan_and_tilt_still_opens_with_zoom() {
    let mut transport = FakeTransport::tiny_2_lite();
    transport
        .answers
        .retain(|(_, sel), _| *sel != selector(Control::PanTiltAbsolute));
    let transport = transport.unanswered(Control::PanTiltAbsolute, Silence::Timeout);
    let cam = camera(&BOTH, transport);
    let probed = run(&cam).0.expect("zoom answered, so the camera opens");
    assert_eq!(probed.aim, None);
    assert!(probed.can_zoom());
}

#[test]
fn a_camera_silent_on_zoom_still_opens_with_pan_and_tilt() {
    let mut transport = FakeTransport::tiny_2_lite();
    transport
        .answers
        .retain(|(_, sel), _| *sel != selector(Control::ZoomAbsolute));
    let transport = transport.unanswered(Control::ZoomAbsolute, Silence::Timeout);
    let cam = camera(&BOTH, transport);
    let probed = run(&cam).0.expect("pan and tilt answered");
    assert!(probed.can_aim());
    assert_eq!(probed.zoom, None);
}

#[test]
fn silence_on_one_and_a_refusal_on_the_other_is_an_error() {
    let transport = FakeTransport::new()
        .unanswered(Control::PanTiltAbsolute, Silence::Stall)
        .unanswered(Control::ZoomAbsolute, Silence::Timeout);
    let cam = camera(&BOTH, transport);
    let Err(ProbeError::NoAnswer { control, .. }) = run(&cam).0 else {
        panic!("nothing answered");
    };
    assert_eq!(control, Control::ZoomAbsolute);
}

#[test]
fn a_camera_without_either_control_probes_empty_without_asking() {
    let cam = camera(&[], FakeTransport::new());
    let probed = run(&cam).0.expect("nothing to read is not a failure");
    assert_eq!(probed, Probed::default());
    assert_eq!(*cam.transport().sent.borrow(), 0);
    assert_eq!(
        probed.rig(PanDirection::RightPositive),
        Rig {
            pan: 0.0,
            tilt: 0.0,
            zoom: 0.0,
            pan_limits: Limits::new(0.0, 0.0),
            tilt_limits: Limits::new(0.0, 0.0),
            zoom_limits: Limits::new(0.0, 0.0),
            pan_direction: PanDirection::RightPositive,
        }
    );
    assert_eq!(probed.zoom_step(), 1.0);
}

#[test]
fn a_zoom_without_a_reported_range_assumes_0_to_100_in_steps_of_1() {
    let transport = FakeTransport::new().answer(GetCur, Control::ZoomAbsolute, Value::Int(12));
    let cam = camera(&[Control::ZoomAbsolute], transport);
    let probed = run(&cam).0.expect("the zoom answers");
    assert_eq!(
        probed.zoom,
        Some(Zoom {
            zoom: 12.0,
            limits: Limits::new(0.0, 100.0),
            step: 1.0,
        })
    );
}

#[test]
fn a_pan_tilt_range_without_both_ends_cannot_aim() {
    let transport = FakeTransport::new()
        .answer(
            GetCur,
            Control::PanTiltAbsolute,
            Value::PanTilt { pan: 0, tilt: 0 },
        )
        .answer(
            GetMin,
            Control::PanTiltAbsolute,
            Value::PanTilt { pan: -1, tilt: -1 },
        );
    let cam = camera(&[Control::PanTiltAbsolute], transport);
    let probed = run(&cam).0.expect("a partial range is not a failure");
    assert_eq!(probed.aim, None);
}

#[test]
fn retry_runs_once_on_success_and_at_least_once_when_told_zero() {
    let mut slept = 0;
    let mut calls = 0;
    let once = Retry::CAMERA_WAKING.run(
        |_| slept += 1,
        || {
            calls += 1;
            Ok::<_, ()>(7)
        },
    );
    assert_eq!((once, calls, slept), (Ok(7), 1, 0));

    let mut calls = 0;
    let never = Retry {
        attempts: 0,
        pause: Duration::from_secs(1),
    }
    .run(
        |_| panic!("one try has no pause"),
        || {
            calls += 1;
            Err::<(), _>("no")
        },
    );
    assert_eq!((never, calls), (Err("no"), 1));
}

#[test]
fn the_default_retry_is_four_tries_150_ms_apart() {
    assert_eq!(
        Retry::default(),
        Retry {
            attempts: 4,
            pause: Duration::from_millis(150),
        }
    );
}

#[test]
fn pan_tilt_limits_come_from_either_order_of_ends() {
    let range = ControlRange {
        min: Some(Value::PanTilt {
            pan: 468_000,
            tilt: 324_000,
        }),
        max: Some(Value::PanTilt {
            pan: -468_000,
            tilt: -324_000,
        }),
        ..ControlRange::default()
    };
    assert_eq!(
        pan_tilt_limits(&range),
        Some((Limits::new(-130.0, 130.0), Limits::new(-90.0, 90.0)))
    );
    assert_eq!(pan_tilt_limits(&ControlRange::default()), None);
}

#[test]
fn zoom_limits_fill_in_what_the_camera_does_not_report() {
    let range = ControlRange {
        min: Some(Value::Int(100)),
        max: Some(Value::Int(400)),
        step: Some(Value::Int(0)),
        default: None,
    };
    // A zero step would never move; it becomes 1.
    assert_eq!(zoom_limits(&range), (Limits::new(100.0, 400.0), 1.0));
    assert_eq!(
        zoom_limits(&ControlRange::default()),
        (Limits::new(0.0, 100.0), 1.0)
    );
}
