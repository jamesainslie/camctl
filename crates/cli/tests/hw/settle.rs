//! Waiting for the camera to stop moving. A reading counts as settled
//! when the same value comes back several reads in a row, the reads a
//! fixed pause apart; the motors refresh `GET_CUR` about every 70 ms, so
//! reads 100 ms apart see each new position. Waits are bounded by a number
//! of reads, so a scripted sequence tests them without a clock.

use std::fmt::Debug;
use std::time::Duration;

/// How to poll a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// The pause between reads.
    pub interval: Duration,
    /// How many reads in a row must agree for the reading to be settled.
    pub agree: usize,
    /// The most reads before giving up.
    pub max_reads: usize,
}

impl Policy {
    /// For the camera's position: reads 100 ms apart, four agreeing, for
    /// at most about `timeout` (each read also takes camctl's own time).
    #[must_use]
    pub fn position(timeout: Duration) -> Policy {
        let interval = Duration::from_millis(100);
        let reads = timeout.as_millis() / interval.as_millis();
        Policy {
            interval,
            agree: 4,
            max_reads: usize::try_from(reads).unwrap_or(usize::MAX).max(4),
        }
    }
}

/// The reading once `agree` reads in a row are `same` as each other.
/// Fails with the last readings when they never settle, or with the
/// first error `read` returns.
pub fn settle<T: Clone + Debug>(
    mut read: impl FnMut() -> Result<T, String>,
    same: impl Fn(&T, &T) -> bool,
    policy: &Policy,
    mut pause: impl FnMut(Duration),
) -> Result<T, String> {
    let mut run: Vec<T> = Vec::with_capacity(policy.agree);
    let mut seen: Vec<T> = Vec::new();
    for n in 0..policy.max_reads {
        if n > 0 {
            pause(policy.interval);
        }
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
        "the reading did not settle in {} reads; the last were {:?}",
        policy.max_reads,
        &seen[tail..]
    ))
}

/// The first reading that `wanted` accepts. Fails with the last readings
/// when none does in `policy.max_reads` reads, or with the first error
/// `read` returns.
pub fn until<T: Debug>(
    mut read: impl FnMut() -> Result<T, String>,
    wanted: impl Fn(&T) -> bool,
    policy: &Policy,
    mut pause: impl FnMut(Duration),
) -> Result<T, String> {
    let mut seen: Vec<T> = Vec::new();
    for n in 0..policy.max_reads {
        if n > 0 {
            pause(policy.interval);
        }
        let reading = read()?;
        if wanted(&reading) {
            return Ok(reading);
        }
        seen.push(reading);
    }
    let tail = seen.len().saturating_sub(8);
    Err(format!(
        "no reading was the one wanted in {} reads; the last were {:?}",
        policy.max_reads,
        &seen[tail..]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that returns `values` in turn, counting the reads.
    fn script<T: Clone>(values: &[T]) -> impl FnMut() -> Result<T, String> + '_ {
        let mut next = 0;
        move || {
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
        }
    }

    #[test]
    fn a_reading_settles_once_enough_reads_agree() {
        let mut pauses = Vec::new();
        let got = settle(
            script(&[1, 2, 3, 3, 3, 3, 9]),
            |a, b| a == b,
            &policy(4, 10),
            |d| pauses.push(d),
        );
        assert_eq!(got, Ok(3));
        // Six reads, a pause between each.
        assert_eq!(pauses, vec![Duration::from_millis(100); 5]);
    }

    #[test]
    fn a_change_starts_the_count_again() {
        let got = settle(
            script(&[5, 5, 5, 6, 6, 6, 6]),
            |a, b| a == b,
            &policy(4, 10),
            |_| {},
        );
        assert_eq!(got, Ok(6));
    }

    #[test]
    fn readings_within_tolerance_agree() {
        let got = settle(
            script(&[10.0, 10.2, 9.9, 10.1]),
            |a: &f64, b: &f64| (a - b).abs() <= 0.5,
            &policy(4, 4),
            |_| {},
        );
        assert_eq!(got, Ok(10.0));
    }

    #[test]
    fn a_reading_that_keeps_moving_times_out_with_the_last_readings() {
        let err = settle(
            script(&[1, 2, 3, 4, 5, 6]),
            |a, b| a == b,
            &policy(3, 6),
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("did not settle in 6 reads"), "{err}");
        assert!(err.contains("[1, 2, 3, 4, 5, 6]"), "{err}");
    }

    #[test]
    fn a_failed_read_ends_the_wait() {
        let mut reads = 0;
        let err = settle(
            || {
                reads += 1;
                Err::<i32, _>("camctl exited 5".to_owned())
            },
            |a, b| a == b,
            &policy(3, 6),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "camctl exited 5");
        assert_eq!(reads, 1);
    }

    #[test]
    fn until_returns_the_first_wanted_reading() {
        assert_eq!(
            until(script(&[0, 2, 5, 9]), |v| *v >= 5, &policy(1, 10), |_| {}),
            Ok(5)
        );
        let err = until(script(&[0, 1, 2]), |v| *v >= 5, &policy(1, 3), |_| {}).unwrap_err();
        assert!(err.contains("in 3 reads"), "{err}");
    }

    #[test]
    fn the_position_policy_reads_every_100ms() {
        let p = Policy::position(Duration::from_secs(10));
        assert_eq!(p.interval, Duration::from_millis(100));
        assert_eq!(p.agree, 4);
        assert_eq!(p.max_reads, 100);
        // Never fewer reads than must agree.
        assert_eq!(Policy::position(Duration::ZERO).max_reads, 4);
    }
}
