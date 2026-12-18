//! Which camera a preview shows, and when it should switch.

use camctl_core::identity::UsbIdentity;
use camctl_core::selection::{Follow, Showing, follow, pick_camera};

const BUILT_IN: &str = "6C707041-05AC-0010-0008-000000000001";
const OBSBOT: &str = "0x1224003564fef9";
const OTHER_USB: &str = "0x1100000046d085e";

#[test]
fn uvc_unique_ids_carry_location_vid_and_pid() {
    assert_eq!(
        UsbIdentity::from_unique_id("0x1224003564fef9"),
        Some(UsbIdentity {
            location: 0x0012_2400,
            vendor_id: 0x3564,
            product_id: 0xfef9,
        })
    );
}

#[test]
fn other_unique_ids_are_not_usb() {
    for id in [
        "6C707041-05AC-0010-0008-000000000001",
        "0x3564fef9",
        "0xzz24003564fef9",
        "0x1122334455667788990",
        "",
    ] {
        assert_eq!(UsbIdentity::from_unique_id(id), None, "{id}");
    }
}

#[test]
fn the_preferred_camera_wins_when_connected() {
    let ids = [BUILT_IN, OBSBOT, OTHER_USB];
    assert_eq!(pick_camera(&ids, Some(OTHER_USB)), Some(2));
    assert_eq!(pick_camera(&ids, Some(BUILT_IN)), Some(0));
}

#[test]
fn without_a_preference_the_first_usb_camera_wins() {
    assert_eq!(pick_camera(&[BUILT_IN, OBSBOT, OTHER_USB], None), Some(1));
}

#[test]
fn a_missing_preferred_camera_falls_back_to_the_default() {
    assert_eq!(pick_camera(&[BUILT_IN, OBSBOT], Some(OTHER_USB)), Some(1));
}

#[test]
fn with_no_usb_camera_the_first_camera_wins() {
    assert_eq!(pick_camera(&[BUILT_IN], None), Some(0));
    assert_eq!(pick_camera(&[], Some(OBSBOT)), None);
}

fn reopen(ids: &[&str], preferred: Option<&str>, showing: Showing<'_>) -> bool {
    follow(ids, preferred, showing) == Follow::Reopen
}

fn healthy(id: &str) -> Showing<'_> {
    Showing {
        target: Some(id),
        healthy: true,
        reconnected: false,
    }
}

#[test]
fn a_healthy_preview_of_the_right_camera_stays() {
    assert!(!reopen(&[BUILT_IN, OBSBOT], None, healthy(OBSBOT)));
    assert!(!reopen(
        &[BUILT_IN, OBSBOT],
        Some(BUILT_IN),
        healthy(BUILT_IN)
    ));
}

#[test]
fn the_wanted_camera_arriving_takes_over_from_a_fallback() {
    // Launched before the OBSBOT was plugged in (or while it was
    // re-enumerating), so the built-in camera was shown.
    assert!(reopen(&[BUILT_IN, OBSBOT], None, healthy(BUILT_IN)));
    assert!(reopen(&[BUILT_IN, OBSBOT], Some(OBSBOT), healthy(BUILT_IN)));
}

#[test]
fn losing_the_shown_camera_falls_back_or_waits() {
    assert!(reopen(&[BUILT_IN], Some(OBSBOT), healthy(OBSBOT)));
    assert!(reopen(&[], Some(OBSBOT), healthy(OBSBOT)));
}

#[test]
fn a_preview_with_nothing_to_show_stays_until_a_camera_comes() {
    let nothing = Showing {
        target: None,
        healthy: false,
        reconnected: false,
    };
    assert!(!reopen(&[], None, nothing));
    assert!(reopen(&[OBSBOT], None, nothing));
}

#[test]
fn a_broken_or_re_enumerated_preview_of_the_wanted_camera_reopens() {
    let broken = Showing {
        target: Some(OBSBOT),
        healthy: false,
        reconnected: false,
    };
    assert!(reopen(&[OBSBOT], None, broken));
    let re_enumerated = Showing {
        target: Some(OBSBOT),
        healthy: true,
        reconnected: true,
    };
    assert!(reopen(&[OBSBOT], None, re_enumerated));
}

#[test]
fn a_usb_identity_reads_as_vid_pid_at_its_location() {
    let id = UsbIdentity {
        location: 0x0012_2400,
        vendor_id: 0x3564,
        product_id: 0xfef9,
    };
    assert_eq!(id.to_string(), "3564:fef9 at 0x00122400");
}
