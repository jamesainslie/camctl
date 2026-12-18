//! Camera capture through AVFoundation, delivering frames as IOSurface
//! backed 420f `CVPixelBuffer`s, the format GPUI's `surface` element draws
//! without copying.
//!
//! Which camera to show, and a USB camera's identity, are pure policy and
//! live in `camctl_core::selection` and `camctl_core::identity`.

#![warn(missing_docs)]

pub mod policy;
mod session;
mod slot;

pub use session::{
    Authorization, CaptureError, Device, DeviceKind, Frame, OpenHandle, Opened, Pending, Session,
    authorization, device_notifications, devices, encoding_of, request_access, unique_id_of,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_cameras_report_decoded_mjpeg_as_420v() {
        // Seen on an OBSBOT Tiny 2 Lite: its YUY2 modes arrive as `yuvs`,
        // its MJPEG modes as `420v` after macOS decodes them.
        use policy::Encoding::{Mjpeg, Other, Uncompressed};
        let code = |s: &[u8; 4]| u32::from_be_bytes(*s);
        assert_eq!(encoding_of(code(b"yuvs"), DeviceKind::Usb), Uncompressed);
        assert_eq!(encoding_of(code(b"420v"), DeviceKind::Usb), Mjpeg);
        assert_eq!(encoding_of(code(b"dmb1"), DeviceKind::Usb), Mjpeg);
        assert_eq!(encoding_of(code(b"avc1"), DeviceKind::Usb), Other);
    }

    #[test]
    fn built_in_cameras_produce_420v_natively() {
        let code = |s: &[u8; 4]| u32::from_be_bytes(*s);
        assert_eq!(
            encoding_of(code(b"420v"), DeviceKind::BuiltIn),
            policy::Encoding::Uncompressed
        );
    }
}
