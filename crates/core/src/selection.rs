//! Which camera to preview, and when to switch.
//!
//! Cameras are given by their AVFoundation unique IDs, in the order the
//! system lists them; whether one is a USB camera is read from its ID (see
//! [`UsbIdentity::from_unique_id`]). Nothing here touches AVFoundation.

use crate::identity::UsbIdentity;

/// Which of the cameras, given by unique ID in system order, to preview:
/// `preferred` if it is connected, otherwise the first USB camera,
/// otherwise the first camera of any kind. `None` with no cameras.
#[must_use]
pub fn pick_camera(unique_ids: &[&str], preferred: Option<&str>) -> Option<usize> {
    preferred
        .and_then(|want| unique_ids.iter().position(|id| *id == want))
        .or_else(|| {
            unique_ids
                .iter()
                .position(|id| UsbIdentity::from_unique_id(id).is_some())
        })
        .or_else(|| (!unique_ids.is_empty()).then_some(0))
}

/// What a preview is showing, for [`follow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Showing<'a> {
    /// The unique ID of the camera it was opened for, if any.
    pub target: Option<&'a str>,
    /// Whether it has a capture session for that camera.
    pub healthy: bool,
    /// Whether that camera just disconnected and came back (it
    /// re-enumerated), which leaves every handle to it dead.
    pub reconnected: bool,
}

/// What a preview should do now that the connected cameras changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Follow {
    /// Keep the preview as it is.
    Stay,
    /// Open a fresh preview, which picks the camera with [`pick_camera`].
    Reopen,
}

/// Whether a preview showing `showing` should reopen, given the cameras
/// connected now (unique IDs in system order) and the user's choice.
#[must_use]
pub fn follow(unique_ids: &[&str], preferred: Option<&str>, showing: Showing<'_>) -> Follow {
    let want = pick_camera(unique_ids, preferred).and_then(|i| unique_ids.get(i).copied());
    let reopen = match (want, showing.target) {
        (None, None) => false,
        (Some(want), Some(target)) if want == target => !showing.healthy || showing.reconnected,
        _ => true,
    };
    if reopen { Follow::Reopen } else { Follow::Stay }
}
