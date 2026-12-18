//! The connected cameras, listed off the main thread. Listing asks
//! AVFoundation (an `AVCaptureDeviceDiscoverySession`), which can take a
//! while, so the shell, the menu and the preview never wait for it on
//! the main thread: they get the list back as plain data, once it is in.

use camctl_capture::Device;
use gpui_kit::{BackgroundExecutor, Task};

/// A connected camera, as plain data that can cross threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Camera {
    /// AVFoundation's unique ID.
    pub unique_id: String,
    /// The name macOS shows for the camera.
    pub name: String,
}

impl From<&Device> for Camera {
    fn from(device: &Device) -> Self {
        Camera {
            unique_id: device.unique_id.clone(),
            name: device.name.clone(),
        }
    }
}

/// Orders listings that run at once, so an older one that finishes late
/// never replaces a newer list.
#[derive(Debug, Default)]
pub struct Listings {
    /// The last listing started.
    started: u64,
    /// The newest listing whose result was taken.
    taken: u64,
}

impl Listings {
    /// A listing starts: the number to finish it with.
    pub fn start(&mut self) -> u64 {
        self.started += 1;
        self.started
    }

    /// The listing `started` finished. Returns whether its result is the
    /// newest yet, to keep; `false` when a later listing already finished.
    pub fn finish(&mut self, started: u64) -> bool {
        if started <= self.taken {
            return false;
        }
        self.taken = started;
        true
    }
}

/// Orders camera choices made from the menu. Each choice waits for its
/// own listing, and listings can finish in any order, so only the last
/// choice made is applied: an earlier one that finishes late (or early)
/// does nothing.
#[derive(Debug, Default)]
pub struct Choices {
    /// The last choice made.
    last: u64,
}

impl Choices {
    /// A camera was chosen: the number to check it with once its listing
    /// is in.
    pub fn start(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    /// Whether `choice` is still the last one made, to apply.
    pub fn is_latest(&self, choice: u64) -> bool {
        choice == self.last
    }
}

/// List the connected cameras on `executor`, in AVFoundation's order.
pub fn list(executor: &BackgroundExecutor) -> Task<Vec<Camera>> {
    executor.spawn(async { list_now() })
}

/// List the connected cameras, blocking until AVFoundation answers. The
/// devices themselves stay on the thread that listed them.
fn list_now() -> Vec<Camera> {
    camctl_capture::devices().iter().map(Camera::from).collect()
}

#[cfg(test)]
mod tests {
    use super::{Choices, Listings};

    #[test]
    fn a_listing_is_shown_when_nothing_newer_has_been() {
        let mut listings = Listings::default();
        let first = listings.start();
        let second = listings.start();
        assert!(listings.finish(first));
        assert!(listings.finish(second));
    }

    #[test]
    fn a_listing_that_finishes_after_a_newer_one_is_dropped() {
        // Two listings run at once, and the older one is slower: what it
        // found is older than what the menu already shows.
        let mut listings = Listings::default();
        let older = listings.start();
        let newer = listings.start();
        assert!(listings.finish(newer));
        assert!(!listings.finish(older));
    }

    #[test]
    fn a_lone_choice_is_applied() {
        let mut choices = Choices::default();
        let only = choices.start();
        assert!(choices.is_latest(only));
    }

    #[test]
    fn an_older_choice_that_finishes_late_is_dropped() {
        // Choose A, then B; B's listing finishes first and is applied.
        // A's finishing later must not take the choice back to A.
        let mut choices = Choices::default();
        let a = choices.start();
        let b = choices.start();
        assert!(choices.is_latest(b));
        assert!(!choices.is_latest(a));
    }

    #[test]
    fn an_older_choice_that_finishes_first_is_dropped_too() {
        // B replaced A before A's listing came back, so A is not opened
        // only to be switched away from.
        let mut choices = Choices::default();
        let a = choices.start();
        let b = choices.start();
        assert!(!choices.is_latest(a));
        assert!(choices.is_latest(b));
    }
}
