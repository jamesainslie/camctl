//! Notification observers that turn named notifications into events on a
//! channel, shared by the away and system watchers.
//!
//! Distributed notifications are held back while an app is inactive unless
//! the observer asks for immediate delivery, and a menu bar app is almost
//! always inactive. So this registers small observer objects (with
//! `DeliverImmediately` where it matters) rather than using the block API,
//! which coalesces.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use futures::channel::mpsc::UnboundedSender;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol};
use objc2::{AllocAnyThread, DefinedClass, Message as _, define_class, msg_send, sel};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationCenter,
    NSNotificationSuspensionBehavior, NSString,
};

/// Called with each notification a relay observes.
type Handler = Box<dyn Fn(&NSNotification) + Send + Sync>;

struct RelayIvars {
    handler: Handler,
}

impl std::fmt::Debug for RelayIvars {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayIvars").finish_non_exhaustive()
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the only ivar is a
    // Send + Sync closure, so notifications may arrive on any thread.
    #[unsafe(super(NSObject))]
    #[name = "CamctlNotificationRelay"]
    #[ivars = RelayIvars]
    #[derive(Debug)]
    struct Relay;

    // SAFETY: NSObjectProtocol has no requirements beyond being an NSObject.
    unsafe impl NSObjectProtocol for Relay {}

    impl Relay {
        // SAFETY: a notification observer method, `void (NSNotification *)`,
        // matching the selector `NotificationObserver` registers.
        #[unsafe(method(notified:))]
        fn notified(&self, note: &NSNotification) {
            // A panic must not unwind into the Objective-C code delivering
            // the notification: AppKit catches it there and aborts camctl.
            // The event is dropped and the relay keeps working.
            let handler = &self.ivars().handler;
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| handler(note))) {
                // Recording the drop could panic in turn, and so could a
                // payload's Drop; neither may unwind into AppKit, so the
                // payloads are leaked rather than dropped.
                let noted = catch_unwind(AssertUnwindSafe(|| {
                    dropped(&panic_text(payload.as_ref()));
                }));
                std::mem::forget(payload);
                if let Err(second) = noted {
                    std::mem::forget(second);
                }
            }
        }
    }
);

/// What a panic said, from its payload.
fn panic_text(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no message".to_owned())
}

/// Note in the app's log that a notification was dropped because its
/// handler panicked. Tests leave the user's log alone.
fn dropped(why: &str) {
    if cfg!(not(test)) {
        crate::events::record(&format!("a notification was dropped: {why}"));
    }
}

impl Relay {
    fn new(handler: Handler) -> Retained<Self> {
        let this = Self::alloc().set_ivars(RelayIvars { handler });
        // SAFETY: NSObject's designated initializer on a fresh allocation.
        unsafe { msg_send![super(this), init] }
    }
}

/// Sends an event of type `E` on a channel for each notification it
/// observes, until dropped, which stops every observation.
#[derive(Debug)]
pub struct NotificationObserver<E> {
    tx: UnboundedSender<E>,
    /// Each relay with the center it is registered with.
    registrations: Vec<(Retained<NSNotificationCenter>, Retained<Relay>)>,
}

impl<E: Send + 'static> NotificationObserver<E> {
    /// An observer that observes nothing yet; events go to `tx`.
    pub fn new(tx: UnboundedSender<E>) -> Self {
        Self {
            tx,
            registrations: Vec::new(),
        }
    }

    /// Send `event(note)` for each `name` notification posted to `center`.
    pub fn observe(
        &mut self,
        center: &NSNotificationCenter,
        name: &NSString,
        event: impl Fn(&NSNotification) -> E + Send + Sync + 'static,
    ) {
        let relay = self.relay(event);
        // SAFETY: `notified:` is Relay's `void (NSNotification *)` method;
        // the relay stays registered (and retained, in `registrations`)
        // until this observer drops, which removes it.
        unsafe {
            center.addObserver_selector_name_object(&relay, sel!(notified:), Some(name), None);
        }
        self.registrations.push((center.retain(), relay));
    }

    /// Send `event(note)` for each `name` notification posted to the
    /// distributed `center`, delivered at once even while camctl is
    /// inactive.
    pub fn observe_now(
        &mut self,
        center: &NSDistributedNotificationCenter,
        name: &NSString,
        event: impl Fn(&NSNotification) -> E + Send + Sync + 'static,
    ) {
        let relay = self.relay(event);
        // SAFETY: as in `observe`.
        unsafe {
            center.addObserver_selector_name_object_suspensionBehavior(
                &relay,
                sel!(notified:),
                Some(name),
                None,
                NSNotificationSuspensionBehavior::DeliverImmediately,
            );
        }
        self.registrations
            .push((Retained::into_super(center.retain()), relay));
    }

    fn relay(
        &self,
        event: impl Fn(&NSNotification) -> E + Send + Sync + 'static,
    ) -> Retained<Relay> {
        let tx = self.tx.clone();
        Relay::new(Box::new(move |note| {
            // A closed channel means the app is quitting.
            let _ = tx.unbounded_send(event(note));
        }))
    }
}

impl<E> Drop for NotificationObserver<E> {
    fn drop(&mut self) {
        for (center, relay) in &self.registrations {
            // SAFETY: the relay was registered with this center when it was
            // added to `registrations`.
            unsafe { center.removeObserver(relay) };
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::channel::mpsc;
    use objc2_foundation::{NSNotificationCenter, NSString};

    use super::NotificationObserver;

    fn post(center: &NSNotificationCenter, name: &str) {
        // SAFETY: a nil object is allowed.
        unsafe { center.postNotificationName_object(&NSString::from_str(name), None) };
    }

    #[test]
    fn each_name_sends_its_own_event() {
        let center = NSNotificationCenter::new();
        let (tx, mut rx) = mpsc::unbounded();
        let mut observer = NotificationObserver::new(tx);
        observer.observe(&center, &NSString::from_str("camctl.test.a"), |_| 'a');
        observer.observe(&center, &NSString::from_str("camctl.test.b"), |_| 'b');
        post(&center, "camctl.test.b");
        post(&center, "camctl.test.a");
        post(&center, "camctl.test.other");
        assert_eq!(rx.try_recv().ok(), Some('b'));
        assert_eq!(rx.try_recv().ok(), Some('a'));
        assert!(rx.try_recv().is_err(), "unobserved names send nothing");
    }

    #[test]
    fn a_handler_that_panics_drops_its_event_and_unwinds_no_further() {
        // A panic may not unwind into the Objective-C code that delivered
        // the notification: AppKit catches it there and aborts camctl.
        let center = NSNotificationCenter::new();
        let (tx, mut rx) = mpsc::unbounded();
        let mut observer = NotificationObserver::new(tx);
        observer.observe(
            &center,
            &NSString::from_str("camctl.test.bad"),
            |_| -> char { panic!("a handler failed") },
        );
        observer.observe(&center, &NSString::from_str("camctl.test.good"), |_| 'g');
        post(&center, "camctl.test.bad");
        post(&center, "camctl.test.good");
        assert_eq!(rx.try_recv().ok(), Some('g'), "the relay still works");
        assert!(rx.try_recv().is_err(), "the failed event is dropped");
    }

    #[test]
    fn dropping_the_observer_stops_the_events() {
        let center = NSNotificationCenter::new();
        let (tx, mut rx) = mpsc::unbounded();
        let mut observer = NotificationObserver::new(tx);
        observer.observe(&center, &NSString::from_str("camctl.test.c"), |_| ());
        drop(observer);
        post(&center, "camctl.test.c");
        assert!(rx.try_recv().is_err());
    }
}
