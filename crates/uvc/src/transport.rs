//! UVC class requests and the transport that carries them.

use crate::control::ControlAddress;

/// UVC class-specific request codes (`bRequest`, UVC 1.1 table A-8).
///
/// The discriminant is the wire value, so `code as u8` (or
/// `u8::from(code)`) is what goes in the setup packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RequestCode {
    /// `SET_CUR`: write the control's current value. The only
    /// host-to-device request.
    SetCur = 0x01,
    /// `GET_CUR`: read the control's current value.
    GetCur = 0x81,
    /// `GET_MIN`: read the smallest value the control accepts.
    GetMin = 0x82,
    /// `GET_MAX`: read the largest value the control accepts.
    GetMax = 0x83,
    /// `GET_RES`: read the step between accepted values. For the
    /// auto-exposure mode control it is the bitmap of supported modes.
    GetRes = 0x84,
    /// `GET_LEN`: read the length of the control's data, used by extension
    /// unit controls whose size the descriptor does not give.
    GetLen = 0x85,
    /// `GET_INFO`: read the one-byte capability bitmap (see
    /// [`ControlInfo`](crate::ControlInfo)).
    GetInfo = 0x86,
    /// `GET_DEF`: read the control's factory default value.
    GetDef = 0x87,
}

impl From<RequestCode> for u8 {
    fn from(code: RequestCode) -> u8 {
        code as u8
    }
}

impl std::fmt::Display for RequestCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RequestCode::SetCur => "SET_CUR",
            RequestCode::GetCur => "GET_CUR",
            RequestCode::GetMin => "GET_MIN",
            RequestCode::GetMax => "GET_MAX",
            RequestCode::GetRes => "GET_RES",
            RequestCode::GetLen => "GET_LEN",
            RequestCode::GetInfo => "GET_INFO",
            RequestCode::GetDef => "GET_DEF",
        })
    }
}

impl RequestCode {
    /// Whether data flows from the host to the device.
    #[must_use]
    pub const fn is_out(self) -> bool {
        matches!(self, RequestCode::SetCur)
    }
}

/// One UVC control transfer on the default pipe. UVC unit requests are
/// always class requests to an interface, so only the code, value, index
/// and length vary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// The UVC request (`bRequest`), which also fixes the direction.
    pub code: RequestCode,
    /// `wValue`: control selector in the high byte, zero in the low byte.
    pub value: u16,
    /// `wIndex`: unit id in the high byte, interface number in the low byte.
    pub index: u16,
    /// `wLength`: bytes to read or write, the control's wire size for
    /// everything but `GET_INFO` (one byte).
    pub length: u16,
}

impl Request {
    /// A request for `code` against the control at `address`.
    #[must_use]
    pub fn new(code: RequestCode, address: ControlAddress, length: u16) -> Request {
        Request {
            code,
            value: u16::from(address.selector) << 8,
            index: (u16::from(address.unit_id) << 8) | u16::from(address.interface),
            length,
        }
    }

    /// The `bmRequestType` byte: class, interface recipient, and the
    /// direction implied by the code.
    #[must_use]
    pub const fn request_type(&self) -> u8 {
        if self.code.is_out() { 0x21 } else { 0xa1 }
    }
}

/// Why a control transfer failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TransportError {
    /// The device stalled the request: usually unsupported, or not
    /// allowed in the current mode (manual focus while auto focus is on).
    #[error("request stalled by the device")]
    Stall,
    /// The device did not complete the transfer in time. Worth retrying
    /// once; a camera that keeps timing out is usually wedged.
    #[error("request timed out")]
    Timeout,
    /// The device went away (unplugged, reset, or claimed elsewhere). The
    /// transport is dead and must be reopened.
    #[error("device disconnected")]
    Disconnected,
    /// Any other host-side failure, carrying the underlying USB stack
    /// error.
    #[error(transparent)]
    Other(Box<dyn std::error::Error + Send + Sync>),
}

/// Carries control transfers to one device. Implementations do the I/O;
/// everything above them is pure.
///
/// Shared references and boxes forward to the transport they hold, so a
/// [`Camera`](crate::Camera) can borrow a transport its caller keeps (a test
/// inspecting its fake afterwards, say) or own a `Box<dyn Transport>`.
pub trait Transport {
    /// Device-to-host transfer of up to `req.length` bytes.
    fn control_in(&self, req: &Request) -> Result<Vec<u8>, TransportError>;
    /// Host-to-device transfer of `data`, which is `req.length` bytes.
    fn control_out(&self, req: &Request, data: &[u8]) -> Result<(), TransportError>;
}

impl<T: Transport + ?Sized> Transport for &T {
    fn control_in(&self, req: &Request) -> Result<Vec<u8>, TransportError> {
        (**self).control_in(req)
    }

    fn control_out(&self, req: &Request, data: &[u8]) -> Result<(), TransportError> {
        (**self).control_out(req, data)
    }
}

impl<T: Transport + ?Sized> Transport for Box<T> {
    fn control_in(&self, req: &Request) -> Result<Vec<u8>, TransportError> {
        (**self).control_in(req)
    }

    fn control_out(&self, req: &Request, data: &[u8]) -> Result<(), TransportError> {
        (**self).control_out(req, data)
    }
}
