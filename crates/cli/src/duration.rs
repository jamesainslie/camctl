//! Durations on the command line: `300ms`, `2s`, `1.5s`, `1m`.

use std::time::Duration;

/// The longest duration [`parse`] takes. A camera crosses its whole range
/// in seconds, so anything longer is almost certainly a typo. This is a
/// product limit: the wait itself copes with any duration.
const LONGEST: Duration = Duration::from_hours(1);

/// Parse a positive duration of at most an hour: a number followed by
/// `ms`, `s` or `m`.
pub fn parse(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let scale = match unit {
        "ms" => 0.001,
        "s" => 1.0,
        "m" => 60.0,
        "" => return Err(format!("{text:?} needs a unit, such as 300ms or 2s")),
        _ => return Err(format!("{text:?} is not a duration such as 300ms or 2s")),
    };
    let value: f64 = number
        .parse()
        .map_err(|_| format!("{text:?} is not a duration such as 300ms or 2s"))?;
    if value <= 0.0 {
        return Err(format!("{text:?} is not a positive duration"));
    }
    match Duration::try_from_secs_f64(value * scale) {
        Ok(duration) if duration <= LONGEST => Ok(duration),
        _ => Err(format!("{text:?} is longer than an hour")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units() {
        assert_eq!(parse("300ms").unwrap(), Duration::from_millis(300));
        assert_eq!(parse("2s").unwrap(), Duration::from_secs(2));
        assert_eq!(parse("1.5s").unwrap(), Duration::from_millis(1500));
        assert_eq!(parse("1m").unwrap(), Duration::from_secs(60));
        assert_eq!(parse(" 250ms ").unwrap(), Duration::from_millis(250));
    }

    #[test]
    fn a_bare_number_needs_a_unit() {
        let err = parse("300").unwrap_err();
        assert!(err.contains("needs a unit"), "{err}");
    }

    #[test]
    fn nonsense_is_refused() {
        for bad in ["", "ms", "-1s", "0s", "1h", "1.2.3s", "fast", "1e400s"] {
            assert!(parse(bad).is_err(), "{bad} parsed");
        }
    }

    #[test]
    fn an_hour_is_the_longest() {
        assert_eq!(parse("60m").unwrap(), Duration::from_secs(3600));
        assert_eq!(parse("3600s").unwrap(), Duration::from_secs(3600));
        for long in ["61m", "3601s", "3600001ms", "9300000000000000000s"] {
            let err = parse(long).unwrap_err();
            assert!(err.contains("longer than an hour"), "{long}: {err}");
        }
    }
}
