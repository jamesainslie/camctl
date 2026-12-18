//! What happens around camctl that it must follow: cameras connected and
//! disconnected (a camera re-enumerating after the Mac sleeps posts both),
//! the Mac waking, and a second launch asking this one to show itself.
//!
//! Without these, a camera unplugged and plugged back, or one that
//! re-enumerated during sleep, stayed lost until camctl was restarted: its
//! capture and USB handles were dead and nothing reopened them.

use futures::channel::mpsc::UnboundedSender;
use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSString, ns_string,
};

use crate::notify::NotificationObserver;

/// Posted by a second launch, observed by the running camctl.
fn show_request() -> &'static NSString {
    ns_string!("us.ainslies.camctl.show")
}

/// Something camctl should react to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SystemEvent {
    /// A camera appeared, by unique ID when AVFoundation says which.
    CameraConnected(Option<String>),
    CameraDisconnected(Option<String>),
    /// The Mac woke from sleep.
    Woke,
    /// Another launch of camctl asked this one to show its preview.
    ShowRequested,
}

fn camera_of(note: &NSNotification) -> Option<String> {
    camctl_capture::unique_id_of(&*note.object()?)
}

/// Observes until dropped.
pub type SystemWatch = NotificationObserver<SystemEvent>;

/// Start watching; events arrive on `tx`.
pub fn watch(tx: UnboundedSender<SystemEvent>) -> SystemWatch {
    let local = NSNotificationCenter::defaultCenter();
    let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
    let distributed = NSDistributedNotificationCenter::defaultCenter();
    let (connected, disconnected) = camctl_capture::device_notifications();
    // SAFETY: AppKit's constant, always present on macOS.
    let did_wake = unsafe { NSWorkspaceDidWakeNotification };
    let mut watch = NotificationObserver::new(tx);
    watch.observe(&local, connected, |note| {
        SystemEvent::CameraConnected(camera_of(note))
    });
    watch.observe(&local, disconnected, |note| {
        SystemEvent::CameraDisconnected(camera_of(note))
    });
    watch.observe(&workspace, did_wake, |_| SystemEvent::Woke);
    // Delivered at once: a menu bar app is almost never the active app,
    // and distributed notifications to inactive apps wait otherwise.
    watch.observe_now(&distributed, show_request(), |_| SystemEvent::ShowRequested);
    watch
}

/// Ask the camctl already running to show its preview.
pub fn ask_running_instance_to_show() {
    // SAFETY: a nil object and user info are allowed.
    unsafe {
        NSDistributedNotificationCenter::defaultCenter()
            .postNotificationName_object_userInfo_deliverImmediately(
                show_request(),
                None,
                None,
                true,
            );
    }
}
