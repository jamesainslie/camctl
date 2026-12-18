//! What individual cameras do differently from the UVC specification.
//!
//! One table holds every known camera, read through [`quirks`]. A row
//! matches a vendor and either one product or, with no product, every
//! product of that vendor; the first matching row wins, so product rows
//! come before their vendor's catch-all row.

use crate::motion::{Fov, PanDirection};

/// OBSBOT Tech's USB vendor ID.
const OBSBOT: u16 = 0x3564;
/// OBSBOT Tiny 2 Lite.
const OBSBOT_TINY_2_LITE: u16 = 0xfef9;

/// How one camera model departs from the UVC specification, and what
/// camctl knows about its lens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraQuirks {
    /// Which way positive pan turns the camera.
    pub pan: PanDirection,
    /// The tilt, in degrees, that puts the camera to sleep, when the
    /// bottom of its reported range will not do. `None` means the bottom
    /// of the range.
    pub sleep_tilt: Option<f64>,
    /// The lens, for click-to-aim.
    pub fov: Fov,
}

impl CameraQuirks {
    /// A camera that follows the UVC specification and that camctl knows
    /// nothing else about: positive pan turns right, it sleeps at the
    /// bottom of its tilt range, and its lens is a typical webcam's (so
    /// click-to-aim lands close and a second click refines it).
    pub const UVC: CameraQuirks = CameraQuirks {
        pan: PanDirection::RightPositive,
        sleep_tilt: None,
        fov: Fov::TYPICAL_WEBCAM,
    };
}

impl Default for CameraQuirks {
    fn default() -> Self {
        CameraQuirks::UVC
    }
}

/// One row of [`TABLE`].
struct Row {
    vendor_id: u16,
    /// `None` matches every product of the vendor.
    product_id: Option<u16>,
    quirks: CameraQuirks,
}

/// Every camera camctl knows, most specific first.
const TABLE: &[Row] = &[
    // The Tiny 2 Lite reports -90 degrees of tilt but ignores tilts below
    // about -84; sent to -80 it tips the rest of the way down by itself
    // and enters its own sleep, ignoring pan and tilt until an app opens
    // its video. Its lens is 67.2 degrees horizontal (4:3) with 1x to 4x
    // digital zoom, per OBSBOT's published specifications.
    Row {
        vendor_id: OBSBOT,
        product_id: Some(OBSBOT_TINY_2_LITE),
        quirks: CameraQuirks {
            pan: PanDirection::LeftPositive,
            sleep_tilt: Some(-80.0),
            fov: Fov {
                horizontal_degrees: 67.2,
                max_zoom_factor: 4.0,
            },
        },
    },
    // Every OBSBOT seen so far turns left for positive pan; nothing else
    // about other models is known.
    Row {
        vendor_id: OBSBOT,
        product_id: None,
        quirks: CameraQuirks {
            pan: PanDirection::LeftPositive,
            ..CameraQuirks::UVC
        },
    },
];

/// The quirks of the camera with these USB IDs: the first matching row of
/// camctl's table, or [`CameraQuirks::UVC`] for a camera it does not list.
#[must_use]
pub fn quirks(vendor_id: u16, product_id: u16) -> CameraQuirks {
    TABLE
        .iter()
        .find(|row| row.vendor_id == vendor_id && row.product_id.is_none_or(|p| p == product_id))
        .map_or(CameraQuirks::UVC, |row| row.quirks)
}
