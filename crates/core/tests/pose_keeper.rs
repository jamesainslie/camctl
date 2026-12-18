//! Sleep, waking and the remembered pose: what the preview sends, reads
//! and keeps as the camera, its control link and its stream come and go.

use std::time::{Duration, Instant};

use camctl_core::motion::{Fov, Limits, PanDirection, Rig, Speeds, Stick, Targets};
use camctl_core::pose::Pose;
use camctl_core::pose_keeper::{
    Effects, Link, PoseKeeper, RESTORE_WINDOW, SETTLE, Sleep, pose_to_keep,
};
use camctl_uvc::{Control, Value};

fn rig() -> Rig {
    Rig {
        pan: -12.0,
        tilt: 4.0,
        zoom: 30.0,
        pan_limits: Limits::new(-130.0, 130.0),
        tilt_limits: Limits::new(-90.0, 90.0),
        zoom_limits: Limits::new(0.0, 100.0),
        pan_direction: PanDirection::LeftPositive,
    }
}

const SPEEDS: Speeds = Speeds {
    pan: 45.0,
    tilt: 35.0,
    zoom: 60.0,
    ramp_seconds: 0.25,
};

/// A link to a Tiny 2 Lite that reads `rig` as it opens.
fn link_at(rig: Rig) -> Link {
    Link {
        rig,
        speeds: SPEEDS,
        fov: Fov {
            horizontal_degrees: 67.2,
            max_zoom_factor: 4.0,
        },
        can_aim: true,
        can_zoom: true,
        sleep_tilt: Some(-80.0),
    }
}

fn link() -> Link {
    link_at(rig())
}

/// A camera that zooms but cannot aim.
fn zoom_only() -> Link {
    Link {
        can_aim: false,
        rig: Rig {
            pan: 0.0,
            tilt: 0.0,
            pan_limits: Limits::new(0.0, 0.0),
            tilt_limits: Limits::new(0.0, 0.0),
            ..rig()
        },
        ..link()
    }
}

const KEPT: Pose = Pose {
    pan: 20.0,
    tilt: -10.0,
    zoom: 55.0,
};

fn aim(pan: f64, tilt: f64) -> (Control, Value) {
    let value = Value::pan_tilt_from_degrees(pan, tilt).expect("test angles are in range");
    (Control::PanTiltAbsolute, value)
}

fn zoom(z: i64) -> (Control, Value) {
    (Control::ZoomAbsolute, Value::Int(z))
}

fn pan_tilt_read(pan: f64, tilt: f64) -> Value {
    Value::pan_tilt_from_degrees(pan, tilt).expect("test angles are in range")
}

/// Move the rig, as input does, and send where it went.
fn move_to(k: &mut PoseKeeper, pan: f64, tilt: f64, now: Instant) -> Effects {
    let moved = k.motion_mut().and_then(|m| m.aim(pan, tilt));
    k.send(
        Targets {
            pan_tilt: moved,
            zoom: None,
        },
        now,
    )
}

fn pan_tilt(k: &PoseKeeper) -> (f64, f64) {
    let r = k.rig().expect("the controls are ready");
    (r.pan, r.tilt)
}

/// A keeper for an awake camera with working controls, a stream showing
/// frames, and a pose it knows from a read.
fn streaming(t0: Instant) -> PoseKeeper {
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(link(), true, t0);
    let later = t0 + SETTLE;
    let fx = k.sync_due(later, true, false);
    assert_eq!(
        fx.reads,
        vec![Control::PanTiltAbsolute, Control::ZoomAbsolute]
    );
    let _ = k.read(Control::PanTiltAbsolute, &pan_tilt_read(-12.0, 4.0), false);
    assert!(k.pose_known());
    k
}

// --- What is worth keeping -------------------------------------------------

#[test]
fn an_awake_camera_keeps_where_it_points() {
    assert_eq!(
        pose_to_keep(Sleep::Awake, true, Some(&rig())),
        Some(Pose {
            pan: -12.0,
            tilt: 4.0,
            zoom: 30.0
        })
    );
}

#[test]
fn a_sleeping_camera_keeps_where_it_wakes_to_not_the_floor() {
    let parked = Rig {
        pan: 0.0,
        tilt: -80.0,
        ..rig()
    };
    let asleep = Sleep::Asleep {
        wake_aim: Some((-12.0, 4.0)),
    };
    let kept = pose_to_keep(asleep, true, Some(&parked)).map(|p| (p.pan, p.tilt));
    assert_eq!(kept, Some((-12.0, 4.0)));
}

#[test]
fn nothing_is_kept_while_the_pose_is_unknown_or_on_its_way() {
    let waking = Sleep::Waking {
        aim: Some((1.0, 2.0)),
        zoom: Some(3.0),
    };
    let cases = [
        (Sleep::Awake, false, Some(rig())),
        (Sleep::Awake, true, None),
        (Sleep::Asleep { wake_aim: None }, true, Some(rig())),
        (waking, true, Some(rig())),
    ];
    for (sleep, known, rig) in cases {
        assert_eq!(pose_to_keep(sleep, known, rig.as_ref()), None, "{sleep:?}");
    }
}

// --- Opening the controls --------------------------------------------------

#[test]
fn a_new_keeper_has_no_rig_and_sends_nothing() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    assert!(k.rig().is_none());
    assert!(!k.is_asleep());
    assert!(!k.can_aim() && !k.can_zoom());
    let fx = k.send(
        Targets {
            pan_tilt: Some((1.0, 1.0)),
            zoom: Some(10.0),
        },
        t0,
    );
    assert_eq!(fx, Effects::default());
}

#[test]
fn controls_without_a_remembered_pose_send_nothing_and_know_nothing() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let fx = k.controls_ready(link(), false, t0);
    assert_eq!(fx, Effects::default());
    assert_eq!(k.sleep_state(), Sleep::Awake);
    assert!(!k.pose_known());
    assert_eq!(k.rig(), Some(&rig()));
    assert!(k.can_aim() && k.can_zoom());
}

#[test]
fn controls_send_the_remembered_pose_and_resend_it_on_the_first_frame() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    k.recall(Some(KEPT));
    let fx = k.controls_ready(link(), false, t0);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    assert_eq!(fx.persist, None);
    // The slider starts at the zoom being restored.
    assert_eq!(k.rig().map(|r| r.zoom), Some(55.0));
    assert_eq!(
        k.sleep_state(),
        Sleep::Waking {
            aim: Some((20.0, -10.0)),
            zoom: Some(55.0)
        }
    );
    // Not yet known: the camera may still be asleep and ignoring it.
    assert!(!k.pose_known());

    let fx = k.first_frame(t0);
    // The zoom goes again even though it was just sent.
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    assert_eq!(k.sleep_state(), Sleep::Awake);
    assert!(k.pose_known());
    assert_eq!(k.first_frame(t0), Effects::default());
}

#[test]
fn controls_opened_while_streaming_are_awake_at_once() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    k.recall(Some(KEPT));
    let fx = k.controls_ready(link(), true, t0);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    assert_eq!(k.sleep_state(), Sleep::Awake);
    assert!(k.pose_known());
}

#[test]
fn a_restored_zoom_is_held_inside_the_range_and_skipped_without_zoom() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    k.recall(Some(Pose {
        zoom: 400.0,
        ..KEPT
    }));
    let fx = k.controls_ready(link(), false, t0);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(100)]);
    assert_eq!(k.rig().map(|r| r.zoom), Some(100.0));

    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    k.recall(Some(KEPT));
    let no_zoom = Link {
        can_zoom: false,
        ..link()
    };
    let fx = k.controls_ready(no_zoom, false, t0);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0)]);
    assert_eq!(k.rig().map(|r| r.zoom), Some(30.0));
}

#[test]
fn a_first_frame_without_controls_leaves_the_pose_for_the_controls() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    k.recall(Some(KEPT));
    let _ = k.controls_ready(link(), false, t0);
    k.link_lost();
    assert_eq!(k.first_frame(t0), Effects::default());
    assert!(matches!(k.sleep_state(), Sleep::Waking { .. }));
    // Reconnected while streaming: the pose goes out and is known.
    let fx = k.controls_ready(link(), true, t0);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    assert_eq!(k.sleep_state(), Sleep::Awake);
    assert!(k.pose_known());
}

#[test]
fn reconnecting_keeps_a_move_from_the_old_link_and_restores_it() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let t1 = t0 + Duration::from_secs(10);
    let fx = move_to(&mut k, 40.0, 5.0, t1);
    assert_eq!(fx.writes, vec![aim(40.0, 5.0)]);
    // The new link reads the camera reset to the centre.
    let reset = Rig {
        pan: 0.0,
        tilt: 0.0,
        zoom: 0.0,
        ..rig()
    };
    let fx = k.controls_ready(link_at(reset), true, t1);
    let kept = Pose {
        pan: 40.0,
        tilt: 5.0,
        zoom: 30.0,
    };
    assert_eq!(fx.persist, Some(kept));
    assert_eq!(k.remembered(), Some(kept));
    assert_eq!(fx.writes, vec![aim(40.0, 5.0), zoom(30)]);
}

#[test]
fn a_new_link_forgets_where_the_camera_pointed() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let _ = k.controls_ready(link(), false, t0);
    // The remembered pose (kept as the link changed) goes out, but only a
    // frame says the camera obeyed.
    assert!(!k.pose_known());
}

// --- Opened asleep ---------------------------------------------------------

#[test]
fn controls_for_a_sleeping_camera_park_it_and_wake_to_the_remembered_aim() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Asleep { wake_aim: None }, t0);
    k.recall(Some(KEPT));
    let fx = k.controls_ready(link(), false, t0);
    assert_eq!(fx.writes, vec![aim(0.0, -80.0)]);
    assert_eq!(
        k.sleep_state(),
        Sleep::Asleep {
            wake_aim: Some((20.0, -10.0))
        }
    );
    assert!(k.is_asleep());
}

#[test]
fn a_carried_over_wake_aim_beats_the_remembered_one() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(
        Sleep::Asleep {
            wake_aim: Some((7.0, 8.0)),
        },
        t0,
    );
    k.recall(Some(KEPT));
    let _ = k.controls_ready(link(), false, t0);
    assert_eq!(
        k.sleep_state(),
        Sleep::Asleep {
            wake_aim: Some((7.0, 8.0))
        }
    );
}

#[test]
fn with_nothing_else_to_wake_to_the_camera_wakes_where_it_was_read() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Asleep { wake_aim: None }, t0);
    let _ = k.controls_ready(link(), false, t0);
    assert_eq!(
        k.sleep_state(),
        Sleep::Asleep {
            wake_aim: Some((-12.0, 4.0))
        }
    );
}

#[test]
fn a_sleeping_camera_that_cannot_aim_is_not_parked() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Asleep { wake_aim: None }, t0);
    let fx = k.controls_ready(zoom_only(), false, t0);
    assert_eq!(fx.writes, vec![]);
    assert_eq!(k.sleep_state(), Sleep::Asleep { wake_aim: None });
}

// --- Sleep and wake --------------------------------------------------------

#[test]
fn sleep_parks_the_lens_and_remembers_where_to_wake() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    if let Some(m) = k.motion_mut() {
        m.set_stick(Stick {
            right: 1.0,
            up: 0.0,
            zoom_in: 0.0,
        });
    }
    let fx = k.sleep(t0);
    assert_eq!(fx.writes, vec![aim(0.0, -80.0)]);
    assert_eq!(fx.asleep, Some(true));
    assert_eq!(
        k.sleep_state(),
        Sleep::Asleep {
            wake_aim: Some((-12.0, 4.0))
        }
    );
    // Held input is dropped.
    assert!(k.motion().is_some_and(|m| !m.is_active()));
    // Asleep already: nothing more.
    assert_eq!(k.sleep(t0), Effects::default());
}

#[test]
fn sleep_drops_held_input_on_a_camera_that_cannot_aim() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(zoom_only(), true, t0);
    if let Some(m) = k.motion_mut() {
        m.set_stick(Stick {
            right: 0.0,
            up: 0.0,
            zoom_in: 1.0,
        });
    }
    let fx = k.sleep(t0);
    assert_eq!(fx.writes, vec![]);
    assert_eq!(fx.asleep, Some(true));
    assert_eq!(k.sleep_state(), Sleep::Asleep { wake_aim: None });
    assert!(k.motion().is_some_and(|m| !m.is_active()));
}

#[test]
fn sleep_before_the_controls_keeps_the_aim_still_on_its_way() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(
        Sleep::Waking {
            aim: Some((3.0, 4.0)),
            zoom: None,
        },
        t0,
    );
    let fx = k.sleep(t0);
    assert_eq!(fx.writes, vec![]);
    assert_eq!(
        k.sleep_state(),
        Sleep::Asleep {
            wake_aim: Some((3.0, 4.0))
        }
    );
}

#[test]
fn wake_aims_back_and_waits_for_a_frame() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let _ = k.sleep(t0);
    let fx = k.wake(t0);
    assert_eq!(fx.writes, vec![aim(-12.0, 4.0)]);
    assert_eq!(fx.asleep, Some(false));
    assert_eq!(
        k.sleep_state(),
        Sleep::Waking {
            aim: Some((-12.0, 4.0)),
            zoom: None
        }
    );
    assert_eq!(pan_tilt(&k), (-12.0, 4.0));
    // The first frame sends the aim once more, and not the zoom.
    let fx = k.first_frame(t0);
    assert_eq!(fx.writes, vec![aim(-12.0, 4.0)]);
    assert_eq!(k.sleep_state(), Sleep::Awake);
    // Awake already: nothing more.
    assert_eq!(k.wake(t0), Effects::default());
}

#[test]
fn waking_before_the_controls_leaves_the_aim_to_them() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(
        Sleep::Asleep {
            wake_aim: Some((5.0, 6.0)),
        },
        t0,
    );
    let fx = k.wake(t0);
    assert_eq!(fx.writes, vec![]);
    assert_eq!(fx.asleep, Some(false));
    let fx = k.controls_ready(link(), false, t0);
    assert_eq!(fx.writes, vec![aim(5.0, 6.0)]);
    assert_eq!(pan_tilt(&k), (5.0, 6.0));
}

#[test]
fn waking_with_nowhere_to_aim_is_simply_awake() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Asleep { wake_aim: None }, t0);
    let fx = k.wake(t0);
    assert_eq!(fx.asleep, Some(false));
    assert_eq!(k.sleep_state(), Sleep::Awake);
}

#[test]
fn waking_a_camera_that_cannot_aim_sends_no_pan_or_tilt() {
    // Fixed: the preview used to send pan and tilt on waking a camera
    // that cannot aim, when it had a remembered pose to wake to.
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Asleep { wake_aim: None }, t0);
    k.recall(Some(KEPT));
    let _ = k.controls_ready(zoom_only(), false, t0);
    let fx = k.wake(t0);
    assert_eq!(fx.writes, vec![]);
    assert_eq!(fx.asleep, Some(false));
}

#[test]
fn toggling_sleeps_then_wakes() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    assert_eq!(k.toggle_sleep(t0).asleep, Some(true));
    assert!(k.is_asleep());
    assert_eq!(k.toggle_sleep(t0).asleep, Some(false));
    assert!(!k.is_asleep());
}

// --- Resuming the stream ---------------------------------------------------

#[test]
fn resuming_a_known_pose_sends_it_again_with_the_first_frame() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    // A zoom read marks that zoom as sent.
    let _ = k.sync_due(t0 + SETTLE, true, false);
    let _ = k.read(Control::ZoomAbsolute, &Value::Int(30), false);
    k.resumed();
    assert_eq!(
        k.sleep_state(),
        Sleep::Waking {
            aim: Some((-12.0, 4.0)),
            zoom: Some(30.0)
        }
    );
    let fx = k.first_frame(t0);
    assert_eq!(fx.writes, vec![aim(-12.0, 4.0), zoom(30)]);
}

#[test]
fn resuming_sends_only_what_the_camera_can_do() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(zoom_only(), true, t0);
    let _ = k.sync_due(t0 + SETTLE, true, false);
    let _ = k.read(Control::ZoomAbsolute, &Value::Int(30), false);
    k.resumed();
    assert_eq!(
        k.sleep_state(),
        Sleep::Waking {
            aim: None,
            zoom: Some(30.0)
        }
    );
}

#[test]
fn resuming_an_unknown_pose_or_a_sleeping_camera_changes_nothing() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(link(), false, t0);
    k.resumed();
    assert_eq!(k.sleep_state(), Sleep::Awake);

    let mut k = streaming(t0);
    let _ = k.sleep(t0);
    let asleep = k.sleep_state();
    k.resumed();
    assert_eq!(k.sleep_state(), asleep);
}

// --- Sending ---------------------------------------------------------------

#[test]
fn a_zoom_that_rounds_to_the_unit_last_sent_is_not_sent_again() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let z = |v: f64| Targets {
        pan_tilt: None,
        zoom: Some(v),
    };
    assert_eq!(k.send(z(40.2), t0).writes, vec![zoom(40)]);
    assert_eq!(k.send(z(39.8), t0).writes, vec![]);
    assert_eq!(k.send(z(40.6), t0).writes, vec![zoom(41)]);
}

#[test]
fn an_angle_that_cannot_be_encoded_is_not_sent() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let fx = k.send(
        Targets {
            pan_tilt: Some((f64::NAN, 0.0)),
            zoom: None,
        },
        t0,
    );
    assert_eq!(fx.writes, vec![]);
}

#[test]
fn after_the_link_is_lost_nothing_is_sent() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    k.link_lost();
    let fx = k.send(
        Targets {
            pan_tilt: Some((1.0, 1.0)),
            zoom: Some(10.0),
        },
        t0,
    );
    assert_eq!(fx, Effects::default());
    assert_eq!(k.sync_due(t0 + SETTLE * 4, true, false).reads, vec![]);
}

// --- Reading the camera back -----------------------------------------------

#[test]
fn reads_wait_until_the_motor_has_settled() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let t1 = t0 + Duration::from_secs(10);
    let _ = move_to(&mut k, 1.0, 1.0, t1);
    assert_eq!(k.sync_due(t1 + SETTLE / 2, true, false).reads, vec![]);
    assert_eq!(
        k.sync_due(t1 + SETTLE, true, false).reads,
        vec![Control::PanTiltAbsolute, Control::ZoomAbsolute]
    );
}

#[test]
fn reads_wait_for_the_first_settle_after_opening() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(link(), true, t0);
    assert_eq!(k.sync_due(t0, true, false).reads, vec![]);
}

#[test]
fn reads_need_frames_a_link_and_no_held_input() {
    let t0 = Instant::now();
    let later = t0 + SETTLE;
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    // Before its first frame a camera may still report the pose it slept
    // in.
    let _ = k.controls_ready(link(), false, t0);
    assert_eq!(k.sync_due(later, false, false).reads, vec![]);
    assert_eq!(k.sync_due(later, true, true).reads, vec![]);
    assert_eq!(
        k.sync_due(later, true, false).reads,
        vec![Control::PanTiltAbsolute, Control::ZoomAbsolute]
    );
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    assert_eq!(k.sync_due(later, true, false).reads, vec![]);
}

#[test]
fn only_what_the_camera_can_do_is_read() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(zoom_only(), true, t0);
    assert_eq!(
        k.sync_due(t0 + SETTLE, true, false).reads,
        vec![Control::ZoomAbsolute]
    );
}

#[test]
fn a_read_moves_the_rig_and_makes_the_pose_known() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(link(), true, t0);
    let _ = k.sync_due(t0 + SETTLE, true, false);
    let fx = k.read(Control::PanTiltAbsolute, &pan_tilt_read(30.0, -5.0), false);
    assert_eq!(fx.adopted, Some(Control::PanTiltAbsolute));
    assert_eq!(pan_tilt(&k), (30.0, -5.0));
    assert!(k.pose_known());
}

#[test]
fn a_zoom_read_alone_does_not_make_an_aiming_camera_known() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(link(), true, t0);
    let _ = k.sync_due(t0 + SETTLE, true, false);
    let fx = k.read(Control::ZoomAbsolute, &Value::Int(70), false);
    assert_eq!(fx.adopted, Some(Control::ZoomAbsolute));
    assert_eq!(k.rig().map(|r| r.zoom), Some(70.0));
    assert!(!k.pose_known());
    // It counts as sent.
    let fx = k.send(
        Targets {
            pan_tilt: None,
            zoom: Some(70.0),
        },
        t0 + SETTLE,
    );
    assert_eq!(fx.writes, vec![]);
}

#[test]
fn a_zoom_read_makes_a_camera_that_cannot_aim_known() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(zoom_only(), true, t0);
    let _ = k.sync_due(t0 + SETTLE, true, false);
    let _ = k.read(Control::ZoomAbsolute, &Value::Int(70), false);
    assert!(k.pose_known());
}

#[test]
fn a_read_asked_before_a_write_is_stale() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(link(), true, t0);
    let later = t0 + SETTLE;
    let _ = k.sync_due(later, true, false);
    let _ = move_to(&mut k, 50.0, 0.0, later);
    let fx = k.read(Control::PanTiltAbsolute, &pan_tilt_read(-12.0, 4.0), false);
    assert_eq!(fx, Effects::default());
    assert_eq!(pan_tilt(&k), (50.0, 0.0));
    assert!(!k.pose_known());
}

#[test]
fn a_write_that_sends_nothing_does_not_make_reads_stale() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let t1 = t0 + Duration::from_secs(10);
    let _ = k.sync_due(t1, true, false);
    // The zoom unit last sent (as read) goes nowhere.
    let _ = k.read(Control::ZoomAbsolute, &Value::Int(30), false);
    let _ = k.send(
        Targets {
            pan_tilt: None,
            zoom: Some(30.2),
        },
        t1,
    );
    let fx = k.read(Control::PanTiltAbsolute, &pan_tilt_read(1.0, 2.0), false);
    assert_eq!(fx.adopted, Some(Control::PanTiltAbsolute));
}

#[test]
fn reads_are_ignored_before_any_was_asked_for() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(link(), true, t0);
    let fx = k.read(Control::PanTiltAbsolute, &pan_tilt_read(1.0, 2.0), false);
    assert_eq!(fx, Effects::default());
}

#[test]
fn reads_are_ignored_while_the_user_moves_the_camera() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let _ = k.sync_due(t0 + SETTLE, true, false);
    let read = pan_tilt_read(1.0, 2.0);
    assert_eq!(
        k.read(Control::PanTiltAbsolute, &read, true),
        Effects::default()
    );
    if let Some(m) = k.motion_mut() {
        m.set_stick(Stick {
            right: 1.0,
            up: 0.0,
            zoom_in: 0.0,
        });
    }
    assert_eq!(
        k.read(Control::PanTiltAbsolute, &read, false),
        Effects::default()
    );
    assert_eq!(pan_tilt(&k), (-12.0, 4.0));
}

#[test]
fn reads_are_ignored_until_the_aim_after_waking_goes_out() {
    // Until then the camera may still report where it slept.
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let _ = k.sync_due(t0 + SETTLE, true, false);
    k.resumed();
    let fx = k.read(Control::PanTiltAbsolute, &pan_tilt_read(0.0, -80.0), false);
    assert_eq!(fx, Effects::default());
    assert_eq!(pan_tilt(&k), (-12.0, 4.0));
}

#[test]
fn reads_of_other_controls_or_shapes_are_ignored() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let _ = k.sync_due(t0 + SETTLE, true, false);
    assert_eq!(
        k.read(Control::ZoomAbsolute, &pan_tilt_read(1.0, 2.0), false),
        Effects::default()
    );
    assert_eq!(
        k.read(Control::PanTiltAbsolute, &Value::Int(3), false),
        Effects::default()
    );
    assert_eq!(
        k.read(Control::Brightness, &Value::Int(3), false),
        Effects::default()
    );
}

// --- Holding a restored pose -----------------------------------------------

/// A keeper that restored [`KEPT`] to a camera now awake and streaming:
/// the pose has gone out with the first frame at `t0`.
fn restored(t0: Instant) -> PoseKeeper {
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    k.recall(Some(KEPT));
    let _ = k.controls_ready(link(), false, t0);
    let fx = k.first_frame(t0);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    k
}

/// Ask for a read at `now` and answer it with the camera at `pan`, `tilt`
/// and `z`.
fn read_back(k: &mut PoseKeeper, now: Instant, pan: f64, tilt: f64, z: i64) -> Effects {
    let fx = k.sync_due(now, true, false);
    assert_eq!(
        fx.reads,
        vec![Control::PanTiltAbsolute, Control::ZoomAbsolute],
        "a read is due at {now:?}"
    );
    let a = k.read(Control::PanTiltAbsolute, &pan_tilt_read(pan, tilt), false);
    let b = k.read(Control::ZoomAbsolute, &Value::Int(z), false);
    Effects {
        adopted: a.adopted.or(b.adopted),
        ..fx
    }
}

#[test]
fn a_restore_the_camera_overrode_is_sent_again_not_kept() {
    // Replugged or waking from its own sleep, a Tiny 2 Lite runs a sweep
    // of its own that ignores the restore and ends at centre.
    let t0 = Instant::now();
    let mut k = restored(t0);
    let t1 = t0 + SETTLE;
    let fx = read_back(&mut k, t1, 0.0, 0.0, 0);
    assert_eq!(fx.adopted, None, "centre is not adopted");
    assert_eq!(pan_tilt(&k), (20.0, -10.0));
    assert_eq!(k.rig().map(|r| r.zoom), Some(55.0));

    // The next sync sends the pose again, and keeps nothing new: the
    // remembered pose is never replaced by where the sweep left it.
    let t2 = t1 + Duration::from_secs(2);
    let fx = k.sync_due(t2, true, false);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    assert_eq!(fx.reads, vec![], "the resend needs time to settle");
    assert_eq!(fx.persist, None);
    assert_eq!(k.remembered(), Some(KEPT));

    // Once the camera reads back there, it is confirmed...
    let t3 = t2 + SETTLE;
    let fx = read_back(&mut k, t3, 20.0, -10.0, 55);
    assert!(fx.adopted.is_some());
    assert_eq!(k.sync_due(t3, true, false).writes, vec![]);
    // ...and after that the camera is followed as before, wherever it goes.
    let t4 = t3 + SETTLE;
    let fx = read_back(&mut k, t4, 3.0, 1.0, 10);
    assert!(fx.adopted.is_some());
    assert_eq!(pan_tilt(&k), (3.0, 1.0));
}

#[test]
fn a_restore_read_back_where_it_was_sent_needs_no_resend() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    // Whole degrees, as the camera reports them, count as there.
    let fx = read_back(&mut k, t0 + SETTLE, 20.0, -11.0, 55);
    assert!(fx.adopted.is_some());
    assert_eq!(pan_tilt(&k), (20.0, -11.0));
    assert_eq!(k.sync_due(t0 + SETTLE * 2, true, false).writes, vec![]);
}

#[test]
fn a_camera_that_never_gets_there_is_followed_once_the_window_closes() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    let late = t0 + RESTORE_WINDOW;
    let fx = read_back(&mut k, late, 0.0, 0.0, 0);
    assert!(fx.adopted.is_some());
    assert_eq!(pan_tilt(&k), (0.0, 0.0));
    assert_eq!(k.sync_due(late + SETTLE, true, false).writes, vec![]);
}

#[test]
fn aiming_lets_go_of_the_aim_but_not_the_zoom() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    let t1 = t0 + Duration::from_millis(200);
    let _ = move_to(&mut k, 5.0, 5.0, t1);
    // Where the user aimed, or wherever it went, is followed: the old aim
    // is not forced back. The zoom they did not touch is still held.
    let fx = read_back(&mut k, t1 + SETTLE, 0.0, 0.0, 0);
    assert_eq!(fx.adopted, Some(Control::PanTiltAbsolute));
    assert_eq!(pan_tilt(&k), (0.0, 0.0));
    assert_eq!(k.rig().map(|r| r.zoom), Some(55.0));
    let fx = k.sync_due(t1 + SETTLE + Duration::from_secs(2), true, false);
    assert_eq!(fx.writes, vec![zoom(55)]);
}

#[test]
fn zooming_lets_go_of_the_zoom_but_not_the_aim() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    let t1 = t0 + Duration::from_millis(200);
    let fx = k.send(
        Targets {
            pan_tilt: None,
            zoom: Some(10.0),
        },
        t1,
    );
    assert_eq!(fx.writes, vec![zoom(10)]);
    let fx = read_back(&mut k, t1 + SETTLE, 0.0, 0.0, 10);
    assert_eq!(fx.adopted, Some(Control::ZoomAbsolute));
    assert_eq!(pan_tilt(&k), (20.0, -10.0));
    let fx = k.sync_due(t1 + SETTLE + Duration::from_secs(2), true, false);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0)]);
}

#[test]
fn a_zoom_too_small_to_send_keeps_the_zoom_held() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    let t1 = t0 + Duration::from_millis(200);
    // 55.3 rounds to the 55 the restore sent, so nothing goes out.
    let fx = k.send(
        Targets {
            pan_tilt: None,
            zoom: Some(55.3),
        },
        t1,
    );
    assert_eq!(fx.writes, vec![]);
    // The sweep's zoom is not taken for the user's.
    assert_eq!(read_back(&mut k, t0 + SETTLE, 0.0, 0.0, 0).adopted, None);
    assert_eq!(k.rig().map(|r| r.zoom), Some(55.0));
    let fx = k.sync_due(t0 + SETTLE + Duration::from_secs(2), true, false);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
}

#[test]
fn moving_both_lets_go_of_everything() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    let t1 = t0 + Duration::from_millis(200);
    let _ = k.send(
        Targets {
            pan_tilt: Some((5.0, 5.0)),
            zoom: Some(10.0),
        },
        t1,
    );
    let fx = read_back(&mut k, t1 + SETTLE, 0.0, 0.0, 0);
    assert!(fx.adopted.is_some());
    assert_eq!(k.sync_due(t1 + SETTLE * 2, true, false).writes, vec![]);
}

#[test]
fn only_what_still_disagrees_goes_out_again() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    // The aim arrived; the zoom did not.
    let fx = read_back(&mut k, t0 + SETTLE, 20.0, -10.0, 0);
    assert_eq!(fx.adopted, Some(Control::PanTiltAbsolute));
    let fx = k.sync_due(t0 + SETTLE + Duration::from_secs(2), true, false);
    assert_eq!(fx.writes, vec![zoom(55)]);
}

#[test]
fn a_resend_due_as_the_window_closes_still_goes_out_once() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    // The last read before the window closes disagrees.
    let t1 = t0 + RESTORE_WINDOW.saturating_sub(Duration::from_millis(100));
    assert_eq!(read_back(&mut k, t1, 0.0, 0.0, 0).adopted, None);
    // The sync after the window still sends it, and gives it time...
    let t2 = t0 + RESTORE_WINDOW + Duration::from_secs(1);
    let fx = k.sync_due(t2, true, false);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    assert_eq!(fx.persist, None);
    // ...and only then lets the camera be followed wherever it ended.
    let fx = read_back(&mut k, t2 + SETTLE, 0.0, 0.0, 0);
    assert!(fx.adopted.is_some());
    assert_eq!(pan_tilt(&k), (0.0, 0.0));
}

#[test]
fn a_window_that_closes_while_unplugged_holds_again_on_reconnect() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    assert_eq!(read_back(&mut k, t0 + SETTLE, 0.0, 0.0, 0).adopted, None);
    k.link_lost();
    // The window closes with the camera gone: nothing can go out.
    let t1 = t0 + RESTORE_WINDOW + Duration::from_secs(1);
    assert_eq!(k.sync_due(t1, true, false).writes, vec![]);
    // Plugged back in, the kept pose is restored and held afresh.
    let centred = Rig {
        pan: 0.0,
        tilt: 0.0,
        zoom: 0.0,
        ..rig()
    };
    let fx = k.controls_ready(link_at(centred), true, t1);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    assert_eq!(read_back(&mut k, t1 + SETTLE, 0.0, 0.0, 0).adopted, None);
    assert_eq!(pan_tilt(&k), (20.0, -10.0));
}

#[test]
fn sleeping_ends_the_restore() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    // A resend is due when the user puts the camera to sleep.
    let t1 = t0 + SETTLE;
    assert_eq!(read_back(&mut k, t1, 0.0, 0.0, 0).adopted, None);
    let _ = k.sleep(t1 + Duration::from_millis(100));
    let _ = k.wake(t1 + Duration::from_millis(200));
    // Waking aims once and waits for a frame: the old resend is gone.
    let later = t1 + Duration::from_millis(200) + SETTLE;
    assert_eq!(k.sync_due(later, true, false).writes, vec![]);
}

#[test]
fn reconnecting_holds_the_restore_afresh() {
    let t0 = Instant::now();
    let mut k = restored(t0);
    k.link_lost();
    let t1 = t0 + Duration::from_secs(1);
    let centred = Rig {
        pan: 0.0,
        tilt: 0.0,
        zoom: 0.0,
        ..rig()
    };
    let fx = k.controls_ready(link_at(centred), true, t1);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
    assert_eq!(read_back(&mut k, t1 + SETTLE, 0.0, 0.0, 0).adopted, None);
    let fx = k.sync_due(t1 + SETTLE + Duration::from_secs(2), true, false);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
}

#[test]
fn a_camera_that_only_zooms_holds_only_the_zoom() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    k.recall(Some(KEPT));
    let _ = k.controls_ready(zoom_only(), false, t0);
    assert_eq!(k.first_frame(t0).writes, vec![zoom(55)]);
    let t1 = t0 + SETTLE;
    assert_eq!(
        k.sync_due(t1, true, false).reads,
        vec![Control::ZoomAbsolute]
    );
    assert_eq!(
        k.read(Control::ZoomAbsolute, &Value::Int(0), false).adopted,
        None
    );
    let fx = k.sync_due(t1 + Duration::from_secs(2), true, false);
    assert_eq!(fx.writes, vec![zoom(55)]);
}

#[test]
fn controls_opened_while_streaming_hold_the_restore_too() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    k.recall(Some(KEPT));
    let _ = k.controls_ready(link(), true, t0);
    let fx = read_back(&mut k, t0 + SETTLE, 0.0, 0.0, 0);
    assert_eq!(fx.adopted, None);
    let fx = k.sync_due(t0 + SETTLE * 2, true, false);
    assert_eq!(fx.writes, vec![aim(20.0, -10.0), zoom(55)]);
}

#[test]
fn a_pose_read_while_streaming_on_its_own_is_not_held() {
    // Nothing was restored: a camera opened with no remembered pose is
    // followed from its first read, as before.
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let fx = read_back(&mut k, t0 + SETTLE * 2, 7.0, 8.0, 9);
    assert!(fx.adopted.is_some());
    assert_eq!(pan_tilt(&k), (7.0, 8.0));
}

// --- Keeping the pose ------------------------------------------------------

#[test]
fn each_sync_keeps_a_pose_that_moved_once() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let t1 = t0 + Duration::from_secs(10);
    let kept = Pose {
        pan: -12.0,
        tilt: 4.0,
        zoom: 30.0,
    };
    assert_eq!(k.sync_due(t1, true, false).persist, Some(kept));
    assert_eq!(k.remembered(), Some(kept));
    assert_eq!(k.sync_due(t1, true, false).persist, None);
    // Kept whether or not a read is due.
    let _ = move_to(&mut k, 1.0, 2.0, t1);
    assert_eq!(
        k.sync_due(t1, false, false).persist,
        Some(Pose {
            pan: 1.0,
            tilt: 2.0,
            zoom: 30.0
        })
    );
}

#[test]
fn a_sleeping_camera_keeps_its_wake_aim() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let _ = k.sleep(t0);
    assert_eq!(
        k.sync_due(t0, false, false).persist,
        Some(Pose {
            pan: -12.0,
            tilt: 4.0,
            zoom: 30.0
        })
    );
}

#[test]
fn nothing_is_kept_until_the_pose_is_known() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(link(), true, t0);
    assert_eq!(k.sync_due(t0 + SETTLE, true, false).persist, None);
}

#[test]
fn shutting_down_keeps_the_last_move_and_nothing_after() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let _ = move_to(&mut k, 9.0, 9.0, t0);
    let fx = k.shut_down();
    assert_eq!(
        fx.persist,
        Some(Pose {
            pan: 9.0,
            tilt: 9.0,
            zoom: 30.0
        })
    );
    // Closed: nothing more is kept or sent.
    if let Some(m) = k.motion_mut() {
        let _ = m.aim(50.0, 0.0);
    }
    assert_eq!(k.sync_due(t0 + SETTLE * 4, true, false), Effects::default());
    assert_eq!(
        k.send(
            Targets {
                pan_tilt: Some((1.0, 1.0)),
                zoom: None
            },
            t0
        ),
        Effects::default()
    );
}

#[test]
fn a_shut_down_keeper_stays_shut_whatever_the_link_does() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let _ = k.shut_down();
    k.link_lost();
    let fx = k.controls_ready(link(), true, t0);
    assert_eq!(fx, Effects::default());
    assert_eq!(move_to(&mut k, 30.0, 0.0, t0), Effects::default());
    assert_eq!(k.sync_due(t0 + SETTLE * 4, true, false), Effects::default());
}

// --- Writes that fail --------------------------------------------------------

#[test]
fn a_failed_aim_is_read_back_at_once_so_the_rig_follows_the_camera() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let t1 = t0 + Duration::from_secs(10);
    let _ = move_to(&mut k, 40.0, 10.0, t1);
    assert_eq!(pan_tilt(&k), (40.0, 10.0));
    // No settling wait: the camera did not move.
    let fx = k.write_failed(Control::PanTiltAbsolute, true);
    assert_eq!(fx.reads, vec![Control::PanTiltAbsolute]);
    assert_eq!(fx.writes, vec![]);
    let fx = k.read(Control::PanTiltAbsolute, &pan_tilt_read(-12.0, 4.0), false);
    assert_eq!(fx.adopted, Some(Control::PanTiltAbsolute));
    assert_eq!(pan_tilt(&k), (-12.0, 4.0));
}

#[test]
fn a_failed_zoom_is_read_back_and_the_same_unit_goes_out_again() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    let to_60 = Targets {
        pan_tilt: None,
        zoom: Some(60.0),
    };
    assert_eq!(k.send(to_60, t0).writes, vec![zoom(60)]);
    let fx = k.write_failed(Control::ZoomAbsolute, true);
    assert_eq!(fx.reads, vec![Control::ZoomAbsolute]);
    // Without the failure, 60 would count as sent already.
    assert_eq!(k.send(to_60, t0).writes, vec![zoom(60)]);
}

#[test]
fn a_failed_write_reads_back_only_what_the_camera_can_do_on_a_working_link() {
    let t0 = Instant::now();
    let mut k = PoseKeeper::new(Sleep::Awake, t0);
    let _ = k.controls_ready(zoom_only(), true, t0);
    assert_eq!(
        k.write_failed(Control::PanTiltAbsolute, true),
        Effects::default()
    );
    assert_eq!(
        k.write_failed(Control::ZoomAbsolute, true).reads,
        vec![Control::ZoomAbsolute]
    );
    // Other controls are not the keeper's.
    assert_eq!(
        k.write_failed(Control::Brightness, true),
        Effects::default()
    );
    // Nothing is read without a link, or once shut down.
    k.link_lost();
    assert_eq!(
        k.write_failed(Control::ZoomAbsolute, true),
        Effects::default()
    );
    let mut k = streaming(t0);
    let _ = k.shut_down();
    assert_eq!(
        k.write_failed(Control::PanTiltAbsolute, true),
        Effects::default()
    );
}

#[test]
fn a_failed_write_not_read_back_leaves_an_earlier_read_untrusted() {
    let t0 = Instant::now();
    let mut k = streaming(t0);
    // A sync read goes out, then a write the camera refuses.
    let t1 = t0 + Duration::from_secs(10);
    assert_eq!(
        k.sync_due(t1, true, false).reads,
        vec![Control::PanTiltAbsolute, Control::ZoomAbsolute]
    );
    let _ = move_to(&mut k, 40.0, 10.0, t1);
    // Not read back (the stream is not live, or the camera never answered).
    let fx = k.write_failed(Control::PanTiltAbsolute, false);
    assert_eq!(fx, Effects::default());
    // The sync read was asked before the write, so it is still stale.
    let fx = k.read(Control::PanTiltAbsolute, &pan_tilt_read(-12.0, 4.0), false);
    assert_eq!(fx.adopted, None);
    assert_eq!(pan_tilt(&k), (40.0, 10.0));
    // A failed zoom still counts as unsent, read back or not.
    let to_60 = Targets {
        pan_tilt: None,
        zoom: Some(60.0),
    };
    assert_eq!(k.send(to_60, t1).writes, vec![zoom(60)]);
    assert_eq!(
        k.write_failed(Control::ZoomAbsolute, false),
        Effects::default()
    );
    assert_eq!(k.send(to_60, t1).writes, vec![zoom(60)]);
}
