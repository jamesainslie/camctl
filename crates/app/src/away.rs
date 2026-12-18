//! The screen saver and the lock screen: the user is away, so the camera
//! should be off. macOS does not count the screen saver as covering other
//! windows, so window visibility alone would leave the camera streaming
//! (and its light on) under it.
//!
//! These are distributed notifications, observed with immediate delivery
//! (see [`crate::notify`]) because a menu bar app is almost never active.

use futures::channel::mpsc::UnboundedSender;
use objc2_foundation::{NSDistributedNotificationCenter, NSString};

use crate::notify::NotificationObserver;

/// A change in why the user may be away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwayEvent {
    ScreenSaver(bool),
    Locked(bool),
}

/// Observes the system notifications until dropped.
pub type AwayWatch = NotificationObserver<AwayEvent>;

/// Each distributed notification watched, with the event it sends.
const NOTIFICATIONS: [(&str, AwayEvent); 4] = [
    (
        "com.apple.screensaver.didstart",
        AwayEvent::ScreenSaver(true),
    ),
    (
        "com.apple.screensaver.didstop",
        AwayEvent::ScreenSaver(false),
    ),
    ("com.apple.screenIsLocked", AwayEvent::Locked(true)),
    ("com.apple.screenIsUnlocked", AwayEvent::Locked(false)),
];

/// Start watching; events arrive on `tx` as they happen, whether or not
/// camctl is the active app.
pub fn watch(tx: UnboundedSender<AwayEvent>) -> AwayWatch {
    let center = NSDistributedNotificationCenter::defaultCenter();
    let mut watch = NotificationObserver::new(tx);
    for (name, event) in NOTIFICATIONS {
        watch.observe_now(&center, &NSString::from_str(name), move |_| event);
    }
    watch
}
