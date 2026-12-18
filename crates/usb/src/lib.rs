//! USB transport for [`camctl_uvc`] over `nusb` (IOKit on macOS).
//!
//! Control transfers go to the default pipe and need no exclusive access,
//! so they work while the system camera driver owns the device and other
//! apps are streaming from it.
//!
//! Note: on macOS nusb opens the device exclusively when it can, and keeps
//! that until the device is dropped. The system camera driver claims the
//! camera's interfaces, not the device, so the exclusive device open
//! usually succeeds (ioreg shows the camctl process as the device's
//! `UsbExclusiveOwner`). Streaming is unaffected, since that goes through
//! the interfaces; but a vendor firmware updater that wants the device to
//! itself needs camctl quit first.
//!
//! macOS only: device matching relies on IOKit location IDs.

#![warn(missing_docs)]

use std::borrow::Cow;
use std::time::Duration;

use camctl_core::identity::UsbIdentity;
use camctl_uvc::{Camera, Request, Topology, Transport, TransportError, parse_configuration};
use nusb::MaybeFuture;
use nusb::transfer::{ControlIn, ControlOut, ControlType, Recipient, TransferError};

const CC_VIDEO: u8 = 0x0e;
const SC_VIDEOCONTROL: u8 = 0x01;
const DEFAULT_TIMEOUT: Duration = Duration::from_millis(500);

/// Why a camera could not be listed or opened.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UsbError {
    /// The system would not list USB devices.
    #[error("USB enumeration failed")]
    List(#[source] nusb::Error),
    /// The camera was listed but could not be opened, for example
    /// because it was unplugged in between or the system refused access.
    #[error("could not open the camera")]
    Open(#[source] nusb::Error),
    /// No UVC camera with this identity is connected.
    #[error("{0} is not on the bus")]
    NotFound(UsbIdentity),
    /// The camera opened but its active configuration descriptor could
    /// not be read, for example because it is unconfigured.
    #[error("could not read the active configuration")]
    Configuration(#[source] nusb::ActiveConfigurationError),
    /// The configuration descriptor was read but is not a UVC camera's
    /// that camctl can parse.
    #[error(transparent)]
    Parse(#[from] camctl_uvc::ParseError),
}

/// A UVC camera found on the bus, not yet opened.
#[derive(Debug, Clone)]
pub struct CameraInfo {
    /// USB vendor ID (`idVendor`), such as `0x3564` for OBSBOT.
    pub vendor_id: u16,
    /// USB product ID (`idProduct`), assigned by the vendor.
    pub product_id: u16,
    /// IOKit location ID: stable per port, distinguishes identical cameras.
    pub location_id: u32,
    /// The manufacturer string descriptor, or `None` when the device
    /// reports none.
    pub manufacturer: Option<String>,
    /// The product string descriptor, or `None` when the device reports
    /// none; see [`CameraInfo::name`] for a name that is always there.
    pub product: Option<String>,
    /// The serial number string descriptor, or `None` when the device
    /// reports none. Informational only: [`CameraInfo::identity`], not
    /// the serial, is what tells cameras apart.
    pub serial: Option<String>,
    info: nusb::DeviceInfo,
}

impl CameraInfo {
    /// Product name, or "VID:PID" when the device has none.
    #[must_use]
    pub fn name(&self) -> Cow<'_, str> {
        display_name(self.product.as_deref(), self.vendor_id, self.product_id)
    }

    /// The camera's location and USB IDs.
    #[must_use]
    pub fn identity(&self) -> UsbIdentity {
        UsbIdentity {
            location: self.location_id,
            vendor_id: self.vendor_id,
            product_id: self.product_id,
        }
    }

    /// The camera's active configuration descriptor as raw bytes, class
    /// descriptors included: what [`parse_configuration`] reads. Opens the
    /// device to read it. Blocking.
    pub fn configuration_descriptor(&self) -> Result<Vec<u8>, UsbError> {
        let device = self.info.open().wait().map_err(UsbError::Open)?;
        let config = device
            .active_configuration()
            .map_err(UsbError::Configuration)?;
        Ok(config.as_bytes().to_vec())
    }

    /// Open the camera and parse its configuration descriptor. Blocking;
    /// call it off the UI thread.
    pub fn open(&self) -> Result<Camera<UsbTransport>, UsbError> {
        let device = self.info.open().wait().map_err(UsbError::Open)?;
        let topology = read_topology(&device)?;
        Ok(Camera::new(
            topology,
            UsbTransport {
                device,
                timeout: DEFAULT_TIMEOUT,
            },
        ))
    }
}

/// `product`, or "VID:PID" without one.
fn display_name(product: Option<&str>, vendor_id: u16, product_id: u16) -> Cow<'_, str> {
    product.map_or_else(
        || Cow::Owned(format!("{vendor_id:04x}:{product_id:04x}")),
        Cow::Borrowed,
    )
}

/// Find the UVC camera at `identity` (its location, vendor ID and product
/// ID must all match) and open it. Blocking.
pub fn open_at(identity: UsbIdentity) -> Result<Camera<UsbTransport>, UsbError> {
    list_cameras()?
        .iter()
        .find(|c| c.identity() == identity)
        .ok_or(UsbError::NotFound(identity))?
        .open()
}

fn read_topology(device: &nusb::Device) -> Result<Topology, UsbError> {
    let config = device
        .active_configuration()
        .map_err(UsbError::Configuration)?;
    Ok(parse_configuration(config.as_bytes())?)
}

/// Every connected device with a UVC video control interface, in a
/// stable order (by USB location). Blocking: it asks IOKit for the device
/// list, so call it off the UI thread.
pub fn list_cameras() -> Result<Vec<CameraInfo>, UsbError> {
    let devices = nusb::list_devices().wait().map_err(UsbError::List)?;
    let mut cameras: Vec<CameraInfo> = devices
        .filter(|d| {
            d.interfaces()
                .any(|i| i.class() == CC_VIDEO && i.subclass() == SC_VIDEOCONTROL)
        })
        .map(|d| CameraInfo {
            vendor_id: d.vendor_id(),
            product_id: d.product_id(),
            location_id: d.location_id(),
            manufacturer: d.manufacturer_string().map(str::to_owned),
            product: d.product_string().map(str::to_owned),
            serial: d.serial_number().map(str::to_owned),
            info: d,
        })
        .collect();
    cameras.sort_by_key(|c| c.location_id);
    Ok(cameras)
}

/// [`Transport`] over an opened `nusb` device.
///
/// Each transfer blocks the calling thread until the camera answers or
/// 500 ms pass, which is reported as [`TransportError::Timeout`]. The
/// device stays open, and exclusively so when macOS allows it (see the
/// crate docs), until the transport is dropped.
pub struct UsbTransport {
    device: nusb::Device,
    timeout: Duration,
}

impl std::fmt::Debug for UsbTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsbTransport")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

fn map_error(e: TransferError) -> TransportError {
    match e {
        TransferError::Stall => TransportError::Stall,
        TransferError::Cancelled => TransportError::Timeout,
        TransferError::Disconnected => TransportError::Disconnected,
        other => TransportError::Other(Box::new(other)),
    }
}

impl Transport for UsbTransport {
    fn control_in(&self, req: &Request) -> Result<Vec<u8>, TransportError> {
        self.device
            .control_in(
                ControlIn {
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request: req.code.into(),
                    value: req.value,
                    index: req.index,
                    length: req.length,
                },
                self.timeout,
            )
            .wait()
            .map_err(map_error)
    }

    fn control_out(&self, req: &Request, data: &[u8]) -> Result<(), TransportError> {
        // nusb takes the length from `data`; the two must agree.
        debug_assert_eq!(usize::from(req.length), data.len());
        self.device
            .control_out(
                ControlOut {
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request: req.code.into(),
                    value: req.value,
                    index: req.index,
                    data,
                },
                self.timeout,
            )
            .wait()
            .map_err(map_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stall_timeout_and_disconnect_map_through() {
        assert!(matches!(
            map_error(TransferError::Stall),
            TransportError::Stall
        ));
        assert!(matches!(
            map_error(TransferError::Disconnected),
            TransportError::Disconnected
        ));
        assert!(matches!(
            map_error(TransferError::Cancelled),
            TransportError::Timeout
        ));
    }

    #[test]
    fn a_named_camera_lends_its_name() {
        let name = display_name(Some("OBSBOT Tiny 2 Lite"), 0x3564, 0xfef9);
        assert!(matches!(name, Cow::Borrowed("OBSBOT Tiny 2 Lite")));
    }

    #[test]
    fn an_unnamed_camera_is_named_by_its_ids() {
        assert_eq!(display_name(None, 0x046d, 0x085e), "046d:085e");
    }

    #[test]
    fn a_camera_missing_from_the_bus_says_where_it_was_looked_for() {
        let err = UsbError::NotFound(UsbIdentity {
            location: 0x0012_2400,
            vendor_id: 0x3564,
            product_id: 0xfef9,
        });
        assert_eq!(err.to_string(), "3564:fef9 at 0x00122400 is not on the bus");
    }

    #[test]
    fn other_errors_keep_their_source() {
        let TransportError::Other(source) = map_error(TransferError::Fault) else {
            panic!("a fault is an Other error");
        };
        assert!(matches!(
            source.downcast_ref::<TransferError>(),
            Some(TransferError::Fault)
        ));
    }
}
