#![expect(clippy::float_cmp, reason = "signs and lens constants compare exactly")]

use camctl_core::motion::{Fov, PanDirection};
use camctl_core::quirks::{CameraQuirks, quirks};

const OBSBOT: u16 = 0x3564;
const TINY_2_LITE: u16 = 0xfef9;
const LOGITECH: u16 = 0x046d;

#[test]
fn pan_directions_have_a_sign() {
    assert_eq!(PanDirection::RightPositive.sign(), 1.0);
    assert_eq!(PanDirection::LeftPositive.sign(), -1.0);
}

#[test]
fn obsbot_cameras_pan_left_for_positive_values() {
    assert_eq!(quirks(OBSBOT, TINY_2_LITE).pan, PanDirection::LeftPositive);
    // Matched by vendor: every OBSBOT seen so far turns left.
    assert_eq!(quirks(OBSBOT, 0x0001).pan, PanDirection::LeftPositive);
}

#[test]
fn other_cameras_follow_the_uvc_convention() {
    assert_eq!(quirks(LOGITECH, 0x085e).pan, PanDirection::RightPositive);
}

#[test]
fn the_tiny_2_lite_lens_is_known() {
    assert_eq!(
        quirks(OBSBOT, TINY_2_LITE).fov,
        Fov {
            horizontal_degrees: 67.2,
            max_zoom_factor: 4.0,
        }
    );
}

#[test]
fn the_tiny_2_lite_sleeps_at_a_tilt_it_obeys() {
    // It reports -90 degrees but ignores tilts below about -84.
    assert_eq!(quirks(OBSBOT, TINY_2_LITE).sleep_tilt, Some(-80.0));
}

#[test]
fn other_cameras_sleep_at_the_bottom_of_their_range() {
    assert_eq!(quirks(LOGITECH, 0x085e).sleep_tilt, None);
    // Matched by product, unlike the pan direction: other OBSBOT models
    // are untested.
    assert_eq!(quirks(OBSBOT, 0x0001).sleep_tilt, None);
}

#[test]
fn unknown_cameras_get_a_typical_webcam_lens_without_zoom_magnification() {
    let fov = quirks(LOGITECH, 0x085e).fov;
    assert_eq!(fov, Fov::TYPICAL_WEBCAM);
    assert_eq!(fov.max_zoom_factor, 1.0);
    assert_eq!(quirks(OBSBOT, 0x0001).fov, Fov::TYPICAL_WEBCAM);
}

#[test]
fn unknown_cameras_get_the_uvc_defaults() {
    assert_eq!(quirks(LOGITECH, 0x085e), CameraQuirks::UVC);
    assert_eq!(
        CameraQuirks::UVC,
        CameraQuirks {
            pan: PanDirection::RightPositive,
            sleep_tilt: None,
            fov: Fov::TYPICAL_WEBCAM,
        }
    );
}
