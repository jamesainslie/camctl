//! Which USB device a camera is.

use std::fmt;

/// A USB camera's place on the bus and its USB IDs: plain data, with no
/// I/O. The location tells identical cameras apart; the vendor and product
/// IDs say which quirks apply (`camctl_core::quirks::quirks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UsbIdentity {
    /// IOKit location ID: stable per port.
    pub location: u32,
    /// USB vendor ID (idVendor).
    pub vendor_id: u16,
    /// USB product ID (idProduct).
    pub product_id: u16,
}

impl UsbIdentity {
    /// The identity encoded in a UVC camera's AVFoundation unique ID:
    /// `0x` + location ID + VID (4 hex digits) + PID (4 hex digits), e.g.
    /// `0x1224003564fef9` is location 0x00122400, VID 0x3564, PID 0xfef9.
    /// `None` for anything else (built-in cameras use a UUID).
    #[must_use]
    pub fn from_unique_id(unique_id: &str) -> Option<Self> {
        let hex = unique_id.strip_prefix("0x")?;
        if hex.len() <= 8 || hex.len() > 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let (location, ids) = hex.split_at(hex.len() - 8);
        let (vendor, product) = ids.split_at(4);
        Some(UsbIdentity {
            location: u32::from_str_radix(location, 16).ok()?,
            vendor_id: u16::from_str_radix(vendor, 16).ok()?,
            product_id: u16::from_str_radix(product, 16).ok()?,
        })
    }
}

impl fmt::Display for UsbIdentity {
    /// `VID:PID at LOCATION`, e.g. `3564:fef9 at 0x00122400`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04x}:{:04x} at {:#010x}",
            self.vendor_id, self.product_id, self.location
        )
    }
}
