//! Which USB device a camera is.
//!
//! [`UsbIdentity`] is plain data and lives in `camctl-uvc`, below both
//! this crate and the USB transport; it is re-exported here so this path
//! keeps working.

pub use camctl_uvc::UsbIdentity;
