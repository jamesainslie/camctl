//! Notification observers that turn named notifications into events on a
//! channel, shared by the away and system watchers.
//!
//! Distributed notifications are held back while an app is inactive unless
//! the observer asks for immediate delivery, and a menu bar app is almost
//! always inactive. So this registers small observer objects (with
//! `DeliverImmediately` where it matters) rather than using the block API,
//! which coalesces.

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
            (self.ivars().handler)(note);
        }
    }
);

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
