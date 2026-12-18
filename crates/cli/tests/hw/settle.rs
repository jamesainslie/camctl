//! Waiting for the camera to stop moving. A reading counts as settled
//! when the same value comes back several reads in a row, the reads a
//! fixed pause apart; the motors refresh `GET_CUR` about every 70 ms, so
//! reads 100 ms apart see each new position. Each read runs camctl, which
//! takes its own time (minutes in all on a loaded machine), so a wait is
//! bounded both by a number of reads and by a time on its [`Clock`]. A
//! scripted sequence and a fake clock test them without a camera.

use std::fmt::Debug;
use std::thread;
use std::time::{Duration, Instant};

/// How to poll a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// The pause between reads.
    pub interval: Duration,
    /// How many reads in a row must agree for the reading to be settled.
    pub agree: usize,
    /// The most reads before giving up.
    pub max_reads: usize,
    /// The most time, on the wait's clock, before giving up: no read
    /// starts once this much has passed.
    pub timeout: Duration,
}

impl Policy {
    /// For the camera's position: reads 100 ms apart, four agreeing, for
    /// at most `timeout`.
    #[must_use]
    pub fn position(timeout: Duration) -> Policy {
        let interval = Duration::from_millis(100);
        let reads = timeout.as_millis() / interval.as_millis();
        Policy {
            interval,
            agree: 4,
            max_reads: usize::try_from(reads).unwrap_or(usize::MAX).max(4),
            timeout,
        }
    }
}

/// The time a wait has taken, and the pauses between its reads.
pub trait Clock {
    /// How long since the wait began.
    fn elapsed(&mut self) -> Duration;
    /// Pause for `pause`.
    fn pause(&mut self, pause: Duration);
}

/// The real clock, counting from a given moment.
#[derive(Debug, Clone, Copy)]
pub struct Wall(Instant);

impl Wall {
    /// A clock that starts now.
    #[must_use]
    pub fn start() -> Wall {
        Wall(Instant::now())
    }

    /// A clock that started at `start`, such as when camctl exited.
    #[must_use]
    pub fn since(start: Instant) -> Wall {
        Wall(start)
    }
}

impl Clock for Wall {
    fn elapsed(&mut self) -> Duration {
        self.0.elapsed()
    }

    fn pause(&mut self, pause: Duration) {
        thread::sleep(pause);
    }
}

/// Whether the wait may take another read: under both its read count and
/// its time. The first read is always taken.
fn another(n: usize, policy: &Policy, clock: &mut impl Clock) -> bool {
    n == 0 || (n < policy.max_reads && clock.elapsed() < policy.timeout)
}

/// The reading once `agree` reads in a row are `same` as each other.
/// Fails with the last readings when they never settle, or with the
/// first error `read` returns.
pub fn settle<T: Clone + Debug>(
    mut read: impl FnMut() -> Result<T, String>,
    same: impl Fn(&T, &T) -> bool,
    policy: &Policy,
    clock: &mut impl Clock,
) -> Result<T, String> {
    let mut run: Vec<T> = Vec::with_capacity(policy.agree);
    let mut seen: Vec<T> = Vec::new();
    let mut n = 0;
    while another(n, policy, clock) {
        if n > 0 {
            clock.pause(policy.interval);
        }
        n += 1;
        let reading = read()?;
        seen.push(reading.clone());
        if run.last().is_some_and(|last| !same(last, &reading)) {
            run.clear();
        }
        run.push(reading);
        if run.len() >= policy.agree {
            return Ok(run.swap_remove(0));
        }
    }
    let tail = seen.len().saturating_sub(8);
    Err(format!(
        "the reading did not settle in {n} reads ({} ms); the last were {:?}",
        clock.elapsed().as_millis(),
        &seen[tail..]
    ))
}

/// The first reading that `wanted` accepts. Fails with the last readings
/// when none does within the policy's reads and time, or with the first
/// error `read` returns.
pub fn until<T: Debug>(
    mut read: impl FnMut() -> Result<T, String>,
    wanted: impl Fn(&T) -> bool,
    policy: &Policy,
    clock: &mut impl Clock,
) -> Result<T, String> {
    let mut seen: Vec<T> = Vec::new();
    let mut n = 0;
    while another(n, policy, clock) {
        if n > 0 {
            clock.pause(policy.interval);
        }
        n += 1;
        let reading = read()?;
        if wanted(&reading) {
            return Ok(reading);
        }
        seen.push(reading);
    }
    let tail = seen.len().saturating_sub(8);
    Err(format!(
        "no reading was the one wanted in {n} reads ({} ms); the last were {:?}",
        clock.elapsed().as_millis(),
        &seen[tail..]
    ))
}

/// `attempt`'s first success in at most `attempts` tries, pausing
/// `pause` between them; the last error when every try fails.
pub fn retry<T>(
    attempts: usize,
    pause: Duration,
    mut attempt: impl FnMut() -> Result<T, String>,
    clock: &mut impl Clock,
) -> Result<T, String> {
    let mut last = String::from("no attempt was made");
    for n in 0..attempts {
        if n > 0 {
            clock.pause(pause);
        }
        match attempt() {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(format!("{last} (after {attempts} tries)"))
}

/// The names of the axes (`pan`, `tilt`, `zoom`) that went from `from` to
/// within `tolerance` of the end of their `ranges` they were heading for:
/// a move that ran to its end stop rather than being stopped. An axis
/// that did not change is never counted, even at an end.
pub fn ran_to_limit(
    from: (f64, f64, f64),
    to: (f64, f64, f64),
    ranges: [(f64, f64); 3],
    tolerance: f64,
) -> Vec<&'static str> {
    let axes = [
        ("pan", from.0, to.0),
        ("tilt", from.1, to.1),
        ("zoom", from.2, to.2),
    ];
    axes.into_iter()
        .zip(ranges)
        .filter(|((_, from, to), (min, max))| {
            let (min, max) = (min.min(*max), min.max(*max));
            (to > from && max - to <= tolerance) || (to < from && to - min <= tolerance)
        })
        .map(|((name, _, _), _)| name)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// A clock that only moves when told to: by each pause, and by
    /// whatever the shared `now` is advanced by elsewhere (a read's cost).
    struct Fake<'a> {
        now: &'a Cell<Duration>,
        pauses: Vec<Duration>,
    }

    impl<'a> Fake<'a> {
        fn new(now: &'a Cell<Duration>) -> Fake<'a> {
            Fake {
                now,
                pauses: Vec::new(),
            }
        }
    }

    impl Clock for Fake<'_> {
        fn elapsed(&mut self) -> Duration {
            self.now.get()
        }

        fn pause(&mut self, pause: Duration) {
            self.pauses.push(pause);
            self.now.set(self.now.get() + pause);
        }
    }

    /// A reader that returns `values` in turn, each read costing `cost`
    /// on `now`.
    fn script<'a, T: Clone>(
        values: &'a [T],
        now: &'a Cell<Duration>,
        cost: Duration,
    ) -> impl FnMut() -> Result<T, String> + 'a {
        let mut next = 0;
        move || {
            now.set(now.get() + cost);
            let v = values.get(next).cloned().ok_or("ran out of readings")?;
            next += 1;
            Ok(v)
        }
    }

    fn policy(agree: usize, max_reads: usize) -> Policy {
        Policy {
            interval: Duration::from_millis(100),
            agree,
            max_reads,
            timeout: Duration::from_secs(3600),
        }
    }

    #[test]
    fn a_reading_settles_once_enough_reads_agree() {
        let now = Cell::new(Duration::ZERO);
        let mut clock = Fake::new(&now);
        let got = settle(
            script(&[1, 2, 3, 3, 3, 3, 9], &now, Duration::ZERO),
            |a, b| a == b,
            &policy(4, 10),
            &mut clock,
        );
        assert_eq!(got, Ok(3));
        // Six reads, a pause between each.
        assert_eq!(clock.pauses, vec![Duration::from_millis(100); 5]);
    }

    #[test]
    fn a_change_starts_the_count_again() {
        let now = Cell::new(Duration::ZERO);
        let got = settle(
            script(&[5, 5, 5, 6, 6, 6, 6], &now, Duration::ZERO),
            |a, b| a == b,
            &policy(4, 10),
            &mut Fake::new(&now),
        );
        assert_eq!(got, Ok(6));
    }

    #[test]
    fn readings_within_tolerance_agree() {
        let now = Cell::new(Duration::ZERO);
        let got = settle(
            script(&[10.0, 10.2, 9.9, 10.1], &now, Duration::ZERO),
            |a: &f64, b: &f64| (a - b).abs() <= 0.5,
            &policy(4, 4),
            &mut Fake::new(&now),
        );
        assert_eq!(got, Ok(10.0));
    }

    #[test]
    fn a_reading_that_keeps_moving_times_out_with_the_last_readings() {
        let now = Cell::new(Duration::ZERO);
        let err = settle(
            script(&[1, 2, 3, 4, 5, 6], &now, Duration::ZERO),
            |a, b| a == b,
            &policy(3, 6),
            &mut Fake::new(&now),
        )
        .unwrap_err();
        assert!(err.contains("did not settle in 6 reads"), "{err}");
        assert!(err.contains("[1, 2, 3, 4, 5, 6]"), "{err}");
    }

    #[test]
    fn slow_reads_end_the_wait_at_its_time_not_its_read_count() {
        // Each read takes 2 s, as camctl may on a loaded machine; a 15 s
        // wait must not become 150 reads, about five minutes.
        let now = Cell::new(Duration::ZERO);
        let values: Vec<i32> = (0..200).collect();
        let err = settle(
            script(&values, &now, Duration::from_secs(2)),
            |a, b| a == b,
            &Policy::position(Duration::from_secs(15)),
            &mut Fake::new(&now),
        )
        .unwrap_err();
        assert!(err.contains("did not settle in 8 reads"), "{err}");
        assert!(now.get() < Duration::from_secs(18), "{:?}", now.get());

        let now = Cell::new(Duration::ZERO);
        let err = until(
            script(&values, &now, Duration::from_secs(2)),
            |v| *v > 1000,
            &Policy::position(Duration::from_secs(15)),
            &mut Fake::new(&now),
        )
        .unwrap_err();
        assert!(err.contains("in 8 reads"), "{err}");
    }

    #[test]
    fn a_first_read_is_taken_whatever_the_time() {
        let now = Cell::new(Duration::from_secs(60));
        assert_eq!(
            until(
                script(&[7], &now, Duration::ZERO),
                |v| *v == 7,
                &Policy::position(Duration::from_secs(1)),
                &mut Fake::new(&now),
            ),
            Ok(7)
        );
    }

    #[test]
    fn a_failed_read_ends_the_wait() {
        let now = Cell::new(Duration::ZERO);
        let mut reads = 0;
        let err = settle(
            || {
                reads += 1;
                Err::<i32, _>("camctl exited 5".to_owned())
            },
            |a, b| a == b,
            &policy(3, 6),
            &mut Fake::new(&now),
        )
        .unwrap_err();
        assert_eq!(err, "camctl exited 5");
        assert_eq!(reads, 1);
    }

    #[test]
    fn until_returns_the_first_wanted_reading() {
        let now = Cell::new(Duration::ZERO);
        assert_eq!(
            until(
                script(&[0, 2, 5, 9], &now, Duration::ZERO),
                |v| *v >= 5,
                &policy(1, 10),
                &mut Fake::new(&now)
            ),
            Ok(5)
        );
        let err = until(
            script(&[0, 1, 2], &now, Duration::ZERO),
            |v| *v >= 5,
            &policy(1, 3),
            &mut Fake::new(&now),
        )
        .unwrap_err();
        assert!(err.contains("in 3 reads"), "{err}");
    }

    #[test]
    fn the_position_policy_reads_every_100ms() {
        let p = Policy::position(Duration::from_secs(10));
        assert_eq!(p.interval, Duration::from_millis(100));
        assert_eq!(p.agree, 4);
        assert_eq!(p.max_reads, 100);
        assert_eq!(p.timeout, Duration::from_secs(10));
        // Never fewer reads than must agree.
        assert_eq!(Policy::position(Duration::ZERO).max_reads, 4);
    }

    #[test]
    fn retry_returns_the_first_success_or_the_last_error() {
        let now = Cell::new(Duration::ZERO);
        let mut clock = Fake::new(&now);
        let mut tries = 0;
        let got = retry(
            3,
            Duration::from_millis(250),
            || {
                tries += 1;
                if tries < 3 {
                    Err(format!("transient {tries}"))
                } else {
                    Ok(tries)
                }
            },
            &mut clock,
        );
        assert_eq!(got, Ok(3));
        assert_eq!(clock.pauses, vec![Duration::from_millis(250); 2]);

        let mut clock = Fake::new(&now);
        let err = retry(
            2,
            Duration::from_millis(250),
            || Err::<(), _>("still down".to_owned()),
            &mut clock,
        )
        .unwrap_err();
        assert_eq!(err, "still down (after 2 tries)");
    }

    #[test]
    fn only_an_axis_that_ran_to_the_end_it_headed_for_counts() {
        let ranges = [(-150.0, 150.0), (-90.0, 90.0), (0.0, 100.0)];
        // A zoom that ran from 0 to its end stop at 100.
        assert_eq!(
            ran_to_limit((0.0, 0.0, 0.0), (0.0, 0.0, 99.5), ranges, 1.0),
            ["zoom"]
        );
        // A zoom stopped partway, from the bottom of its range.
        assert!(ran_to_limit((0.0, 0.0, 0.0), (5.0, 0.0, 30.0), ranges, 1.0).is_empty());
        // Sitting at an end without moving there is not running to it.
        assert!(ran_to_limit((0.0, 0.0, 0.0), (0.0, 0.0, 0.0), ranges, 1.0).is_empty());
        // Pan and tilt each way, and a range given high end first.
        assert_eq!(
            ran_to_limit(
                (0.0, 0.0, 50.0),
                (-150.0, 89.0, 50.0),
                [(150.0, -150.0), (-90.0, 90.0), (0.0, 100.0)],
                1.0
            ),
            ["pan", "tilt"]
        );
    }
}
