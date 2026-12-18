//! When the preview follows the cameras. Connects and disconnects come in
//! bursts (a camera re-enumerating posts both within a second or so), so
//! the preview follows once they have been still for a while, rather than
//! dropping a camera and finding it again.
//!
//! This is the timing rule alone, with no timers of its own: the app
//! starts a timer when [`DeviceFollower::on_event`] asks for one and calls
//! [`DeviceFollower::on_timer`] when it fires.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// What to do when a settle timer fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    /// The cameras have been still long enough: follow them now.
    Follow,
    /// A later event pushed the wait out: start another timer for then.
    WaitUntil(Instant),
}

/// Tracks camera events until the cameras settle.
#[derive(Debug, Default)]
pub struct DeviceFollower {
    /// When the cameras will have been still long enough to follow, while
    /// a timer is running.
    settle_until: Option<Instant>,
    /// Cameras that connected since the preview last followed, by unique
    /// ID: the shown one among them came back with dead handles.
    connected: BTreeSet<String>,
}

impl DeviceFollower {
    /// A camera connected, changed or went away at `now`; the cameras must
    /// then stay still for `settle` before the preview follows them. A
    /// later event can push the wait out but never cut it short, so the
    /// shown camera keeps its longer grace when a wake or another camera's
    /// event follows its disconnect.
    ///
    /// Returns when to start a timer, or `None` when one is already running
    /// (it will find the new deadline when it fires).
    pub fn on_event(&mut self, now: Instant, settle: Duration) -> Option<Instant> {
        let until = now + settle;
        if let Some(pending) = self.settle_until {
            self.settle_until = Some(pending.max(until));
            None
        } else {
            self.settle_until = Some(until);
            Some(until)
        }
    }

    /// The timer started for the last wait fired at `now`.
    pub fn on_timer(&mut self, now: Instant) -> Tick {
        match self.settle_until {
            Some(until) if now < until => Tick::WaitUntil(until),
            _ => {
                self.settle_until = None;
                Tick::Follow
            }
        }
    }

    /// Whether a settle timer is running: the cameras changed since the
    /// last follow began, so a listing taken for that follow may be stale.
    pub fn is_waiting(&self) -> bool {
        self.settle_until.is_some()
    }

    /// The camera with this unique ID connected.
    pub fn connected(&mut self, unique_id: String) {
        self.connected.insert(unique_id);
    }

    /// The cameras that connected since this was last called.
    pub fn take_connected(&mut self) -> BTreeSet<String> {
        std::mem::take(&mut self.connected)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{DeviceFollower, Tick};

    const SHORT: Duration = Duration::from_secs(1);
    const LONG: Duration = Duration::from_secs(4);

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn the_first_event_starts_a_timer_for_its_settle() {
        let t0 = Instant::now();
        let mut follower = DeviceFollower::default();
        assert_eq!(follower.on_event(t0, SHORT), Some(t0 + SHORT));
        assert_eq!(follower.on_timer(t0 + SHORT), Tick::Follow);
    }

    #[test]
    fn a_later_event_pushes_the_wait_out() {
        let t0 = Instant::now();
        let mut follower = DeviceFollower::default();
        assert_eq!(follower.on_event(t0, SHORT), Some(t0 + SHORT));
        assert_eq!(
            follower.on_event(t0 + Duration::from_millis(500), SHORT),
            None,
            "the running timer covers it"
        );
        assert_eq!(
            follower.on_timer(t0 + SHORT),
            Tick::WaitUntil(t0 + Duration::from_millis(1500))
        );
        assert_eq!(
            follower.on_timer(t0 + Duration::from_millis(1500)),
            Tick::Follow
        );
    }

    #[test]
    fn a_later_shorter_event_never_cuts_the_wait_short() {
        let t0 = Instant::now();
        let mut follower = DeviceFollower::default();
        // The shown camera disconnects: it gets the long grace.
        assert_eq!(follower.on_event(t0, LONG), Some(t0 + LONG));
        // The Mac wakes a second later, with the short settle.
        assert_eq!(follower.on_event(t0 + secs(1), SHORT), None);
        assert_eq!(follower.on_timer(t0 + secs(2)), Tick::WaitUntil(t0 + LONG));
        assert_eq!(follower.on_timer(t0 + LONG), Tick::Follow);
    }

    #[test]
    fn a_timer_that_fires_early_waits_again() {
        let t0 = Instant::now();
        let mut follower = DeviceFollower::default();
        follower.on_event(t0, SHORT);
        assert_eq!(
            follower.on_timer(t0 + Duration::from_millis(999)),
            Tick::WaitUntil(t0 + SHORT)
        );
    }

    #[test]
    fn after_following_the_next_event_starts_a_new_timer() {
        let t0 = Instant::now();
        let mut follower = DeviceFollower::default();
        follower.on_event(t0, SHORT);
        assert_eq!(follower.on_timer(t0 + SHORT), Tick::Follow);
        assert_eq!(
            follower.on_event(t0 + secs(5), SHORT),
            Some(t0 + secs(5) + SHORT)
        );
    }

    #[test]
    fn an_event_while_following_leaves_a_wait_for_the_next_follow() {
        let t0 = Instant::now();
        let mut follower = DeviceFollower::default();
        assert!(!follower.is_waiting());
        follower.on_event(t0, SHORT);
        assert!(follower.is_waiting());
        assert_eq!(follower.on_timer(t0 + SHORT), Tick::Follow);
        assert!(!follower.is_waiting(), "following now");
        // The cameras change again while they are being listed: that
        // listing is stale, and the follow it was for is left to the
        // timer now running.
        assert!(follower.on_event(t0 + SHORT, SHORT).is_some());
        assert!(follower.is_waiting());
    }

    #[test]
    fn connected_cameras_are_handed_over_once() {
        let mut follower = DeviceFollower::default();
        follower.connected("a".to_owned());
        follower.connected("b".to_owned());
        follower.connected("a".to_owned());
        assert_eq!(
            follower.take_connected().into_iter().collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(follower.take_connected().is_empty());
    }
}
