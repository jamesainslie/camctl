//! Which USB device a camera is: its identity, and how AVFoundation's
//! unique ID encodes it.

use camctl_uvc::UsbIdentity;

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
fn a_usb_identity_reads_as_vid_pid_at_its_location() {
    let id = UsbIdentity {
        location: 0x0012_2400,
        vendor_id: 0x3564,
        product_id: 0xfef9,
    };
    assert_eq!(id.to_string(), "3564:fef9 at 0x00122400");
}
