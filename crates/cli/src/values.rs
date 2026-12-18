//! Control values on the command line: parsing and printing them, relative
//! changes, and checking them against what the camera reports.
//!
//! Parsing and printing are thin wrappers over [`Value::parse`] and
//! [`Value::display`], which own the text forms (see
//! [`camctl_uvc::accepted_forms`]); what `get` prints, `set` reads back.

use anyhow::Result;
use camctl_uvc::{Control, ControlRange, Shape, Value};

use crate::exit;

/// Parse `text` as a value for `control`.
pub fn parse(control: Control, text: &str) -> Result<Value> {
    Ok(Value::parse(control, text)?)
}

/// The canonical text form of `value` for `control`, which [`parse`] reads
/// back.
pub fn format(control: Control, value: &Value) -> String {
    value.display(control).to_string()
}

/// Parse `text` as an absolute value for `control`. A leading `+` reads
/// as a relative change, which `set` takes only with `--by`, so it is
/// refused with that hint rather than quietly set.
pub fn parse_absolute(control: Control, text: &str) -> Result<Value> {
    let key = control.key();
    if let Some(rest) = text.trim().strip_prefix('+') {
        return Err(exit::usage(match control.spec().shape {
            Shape::Scalar { .. } => format!(
                "{key}: +{rest} is not an absolute value; to change {key} by {rest}, run `camctl set {key} --by {rest}`"
            ),
            Shape::PanTilt => format!(
                "{key}: +{rest} is not an absolute value; to turn by an amount, run `camctl point --by RIGHT UP`"
            ),
            _ => format!("{key}: values take no leading +"),
        }));
    }
    parse(control, text)
}

/// Parse `text` as a change to `control` for `set --by`: a signed integer.
/// Only numeric controls change by an amount.
pub fn parse_delta(control: Control, text: &str) -> Result<i64> {
    let key = control.key();
    match control.spec().shape {
        Shape::Scalar { .. } => text.trim().parse().map_err(|_| {
            exit::usage(format!(
                "{key}: --by takes a whole number such as 10 or -5, not {text:?}"
            ))
        }),
        Shape::PanTilt => Err(exit::usage(format!(
            "{key} does not change by an amount; to turn by an amount, run `camctl point --by RIGHT UP`"
        ))),
        _ => Err(exit::usage(format!(
            "{key} is not a number, so --by does not apply; set it to a value instead"
        ))),
    }
}

/// `current` changed by `delta`, held inside the range the camera reports.
#[must_use]
pub fn add_delta(current: i64, delta: i64, range: &ControlRange) -> i64 {
    let mut v = current.saturating_add(delta);
    if let (Some(Value::Int(a)), Some(Value::Int(b))) = (range.min, range.max) {
        v = v.clamp(a.min(b), a.max(b));
    }
    v
}

/// Whether `value` is inside what the camera reports for `control`. A
/// part the camera does not report is not checked, nor are switches
/// (only on and off encode) or moves. The error names the camera's
/// actual range, in the form `set` takes.
pub fn check_range(control: Control, value: Value, range: &ControlRange) -> Result<()> {
    let key = control.key();
    let show = |v: i64| format(control, &Value::Int(v));
    match (control.spec().shape, value) {
        (Shape::Bitmap, Value::Int(v)) => {
            if let Some(Value::Int(modes)) = range.step
                && v & !modes != 0
            {
                return Err(exit::rejected(format!(
                    "{key}: this camera supports only {}",
                    show(modes)
                )));
            }
        }
        (Shape::Scalar { .. } | Shape::Enum, Value::Int(v)) => {
            if let Some((lo, hi)) = ends(range, Value::as_int)
                && !(lo..=hi).contains(&v)
            {
                return Err(exit::rejected(format!(
                    "{key}: {} is outside the camera's range {}..{}",
                    show(v),
                    show(lo),
                    show(hi)
                )));
            }
        }
        (Shape::PanTilt, Value::PanTilt { .. }) => {
            let (Some(want), Some((lo, hi))) = (
                value.pan_tilt_degrees(),
                ends(range, Value::pan_tilt_degrees),
            ) else {
                return Ok(());
            };
            for (axis, v, lo, hi) in [("pan", want.0, lo.0, hi.0), ("tilt", want.1, lo.1, hi.1)] {
                let (lo, hi) = (lo.min(hi), lo.max(hi));
                if !(lo..=hi).contains(&v) {
                    return Err(exit::rejected(format!(
                        "{key}: {axis} {} is outside the camera's range {}..{} degrees",
                        degrees(v),
                        degrees(lo),
                        degrees(hi)
                    )));
                }
            }
        }
        (Shape::WhiteBalanceComponent, Value::WhiteBalance { blue, red }) => {
            let part = |v: &Value| match *v {
                Value::WhiteBalance { blue, red } => Some((blue, red)),
                _ => None,
            };
            if let Some((lo, hi)) = ends(range, part) {
                for (name, v, lo, hi) in [("blue", blue, lo.0, hi.0), ("red", red, lo.1, hi.1)] {
                    let (lo, hi) = (lo.min(hi), lo.max(hi));
                    if !(lo..=hi).contains(&v) {
                        return Err(exit::rejected(format!(
                            "{key}: {name} {v} is outside the camera's range {lo}..{hi}"
                        )));
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// The reported minimum and maximum through `part`, smallest first for a
/// scalar; `None` unless both are reported.
fn ends<T: PartialOrd + Copy>(
    range: &ControlRange,
    part: impl Fn(&Value) -> Option<T>,
) -> Option<(T, T)> {
    let (a, b) = (part(&range.min?)?, part(&range.max?)?);
    Some(if a <= b { (a, b) } else { (b, a) })
}

/// Whether `control` is a relative move (`*-move`), which keeps moving
/// until it is sent a zero direction.
#[must_use]
pub fn is_move(control: Control) -> bool {
    matches!(
        control.spec().shape,
        Shape::PanTiltRelative | Shape::ZoomRelative | Shape::DirectionSpeed
    )
}

/// The value that stops the move `value` started: every direction zero,
/// speeds kept. Anything else is returned as it is.
#[must_use]
pub fn stopped(value: Value) -> Value {
    match value {
        Value::PanTiltSpeed {
            pan_speed,
            tilt_speed,
            ..
        } => Value::PanTiltSpeed {
            pan: 0,
            pan_speed,
            tilt: 0,
            tilt_speed,
        },
        Value::ZoomSpeed { digital, speed, .. } => Value::ZoomSpeed {
            direction: 0,
            digital,
            speed,
        },
        Value::DirectionSpeed { speed, .. } => Value::DirectionSpeed {
            direction: 0,
            speed,
        },
        other => other,
    }
}

/// Degrees as camctl prints them: at most four decimals, no trailing
/// zeros, and never `-0`.
#[must_use]
pub fn degrees(v: f64) -> String {
    let text = format!("{v:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_for_scalars() {
        assert_eq!(parse(Control::ZoomAbsolute, "40").unwrap(), Value::Int(40));
        assert_eq!(parse(Control::Brightness, "-5").unwrap(), Value::Int(-5));
        assert!(parse(Control::ZoomAbsolute, "forty").is_err());
    }

    #[test]
    fn switches_and_anti_flicker() {
        assert_eq!(parse(Control::FocusAuto, "on").unwrap(), Value::Int(1));
        assert_eq!(parse(Control::FocusAuto, "off").unwrap(), Value::Int(0));
        assert_eq!(parse(Control::FocusAuto, "ON").unwrap(), Value::Int(1));
        assert!(parse(Control::FocusAuto, "maybe").is_err());
        assert_eq!(
            parse(Control::PowerLineFrequency, "60").unwrap(),
            Value::Int(2)
        );
        assert_eq!(
            parse(Control::PowerLineFrequency, "auto").unwrap(),
            Value::Int(3)
        );
    }

    #[test]
    fn pan_tilt_in_degrees() {
        assert_eq!(
            parse(Control::PanTiltAbsolute, "-20, 5.5").unwrap(),
            Value::PanTilt {
                pan: -72_000,
                tilt: 19_800
            }
        );
        assert!(parse(Control::PanTiltAbsolute, "10").is_err());
    }

    #[test]
    fn relative_moves() {
        assert_eq!(
            parse(Control::PanTiltRelative, "1,5,-1,3").unwrap(),
            Value::PanTiltSpeed {
                pan: 1,
                pan_speed: 5,
                tilt: -1,
                tilt_speed: 3
            }
        );
        assert_eq!(
            parse(Control::ZoomRelative, "-1,2").unwrap(),
            Value::ZoomSpeed {
                direction: -1,
                digital: false,
                speed: 2
            }
        );
    }

    #[test]
    fn exposure_modes_by_name() {
        assert_eq!(parse(Control::AeMode, "manual").unwrap(), Value::Int(1));
        assert_eq!(parse(Control::AeMode, "aperture").unwrap(), Value::Int(8));
        assert_eq!(
            format(Control::AeMode, &Value::Int(0b1011)),
            "manual+auto+aperture"
        );
    }

    #[test]
    fn formatting() {
        assert_eq!(
            format(
                Control::PanTiltAbsolute,
                &Value::PanTilt {
                    pan: 32400,
                    tilt: -302_400
                }
            ),
            "9,-84"
        );
        assert_eq!(format(Control::FocusAuto, &Value::Int(1)), "on");
        assert_eq!(format(Control::PowerLineFrequency, &Value::Int(2)), "60Hz");
        assert_eq!(format(Control::ZoomAbsolute, &Value::Int(40)), "40");
        assert_eq!(
            format(
                Control::WhiteBalanceComponent,
                &Value::WhiteBalance { blue: 1, red: 2 }
            ),
            "1,2"
        );
    }

    use crate::exit::{Exit, exit_for};

    fn range(min: Value, max: Value) -> ControlRange {
        ControlRange {
            min: Some(min),
            max: Some(max),
            step: None,
            default: None,
        }
    }

    #[test]
    fn a_leading_plus_points_at_by() {
        let err = parse_absolute(Control::ZoomAbsolute, "+10").unwrap_err();
        assert_eq!(exit_for(&err), Exit::Usage);
        assert!(
            err.to_string().contains("`camctl set zoom --by 10`"),
            "{err}"
        );
        let err = parse_absolute(Control::PanTiltAbsolute, "+10,0").unwrap_err();
        assert!(err.to_string().contains("camctl point --by"), "{err}");
        assert_eq!(
            parse_absolute(Control::ZoomAbsolute, "10").unwrap(),
            Value::Int(10)
        );
        assert_eq!(
            parse_absolute(Control::Brightness, "-5").unwrap(),
            Value::Int(-5)
        );
    }

    #[test]
    fn deltas_are_signed_numbers_for_numeric_controls() {
        assert_eq!(parse_delta(Control::ZoomAbsolute, "10").unwrap(), 10);
        assert_eq!(parse_delta(Control::ZoomAbsolute, "+10").unwrap(), 10);
        assert_eq!(parse_delta(Control::ZoomAbsolute, "-5").unwrap(), -5);
        for (control, text) in [
            (Control::ZoomAbsolute, "ten"),
            (Control::FocusAuto, "1"),
            (Control::PanTiltAbsolute, "1"),
        ] {
            let err = parse_delta(control, text).unwrap_err();
            assert_eq!(exit_for(&err), Exit::Usage, "{err}");
        }
    }

    #[test]
    fn deltas_stop_at_the_ends_of_the_range() {
        let r = range(Value::Int(0), Value::Int(100));
        assert_eq!(add_delta(40, 10, &r), 50);
        assert_eq!(add_delta(95, 10, &r), 100);
        assert_eq!(add_delta(3, -5, &r), 0);
        assert_eq!(add_delta(3, -5, &ControlRange::default()), -2);
        assert_eq!(add_delta(i64::MAX, 1, &ControlRange::default()), i64::MAX);
    }

    #[test]
    fn out_of_range_names_the_range() {
        let r = range(Value::Int(0), Value::Int(100));
        assert!(check_range(Control::ZoomAbsolute, Value::Int(100), &r).is_ok());
        let err = check_range(Control::ZoomAbsolute, Value::Int(150), &r).unwrap_err();
        assert_eq!(exit_for(&err), Exit::Rejected);
        assert_eq!(
            err.to_string(),
            "zoom: 150 is outside the camera's range 0..100"
        );
        // Nothing reported, nothing checked.
        assert!(
            check_range(
                Control::ZoomAbsolute,
                Value::Int(150),
                &ControlRange::default()
            )
            .is_ok()
        );
    }

    #[test]
    fn out_of_range_speaks_each_controls_form() {
        let r = range(Value::Int(0), Value::Int(2));
        let err = check_range(Control::PowerLineFrequency, Value::Int(3), &r).unwrap_err();
        assert_eq!(
            err.to_string(),
            "anti-flicker: auto is outside the camera's range off..60Hz"
        );
        let r = range(
            Value::PanTilt {
                pan: -540_000,
                tilt: -324_000,
            },
            Value::PanTilt {
                pan: 540_000,
                tilt: 324_000,
            },
        );
        let at = |pan, tilt| Value::pan_tilt_from_degrees(pan, tilt).unwrap();
        assert!(check_range(Control::PanTiltAbsolute, at(150.0, -90.0), &r).is_ok());
        let err = check_range(Control::PanTiltAbsolute, at(10.0, -95.5), &r).unwrap_err();
        assert_eq!(
            err.to_string(),
            "pan-tilt: tilt -95.5 is outside the camera's range -90..90 degrees"
        );
    }

    #[test]
    fn exposure_modes_are_checked_against_the_supported_set() {
        let r = ControlRange {
            step: Some(Value::Int(0b1001)),
            ..ControlRange::default()
        };
        assert!(check_range(Control::AeMode, Value::Int(1), &r).is_ok());
        let err = check_range(Control::AeMode, Value::Int(2), &r).unwrap_err();
        assert_eq!(
            err.to_string(),
            "exposure-mode: this camera supports only manual+aperture"
        );
    }

    #[test]
    fn moves_and_their_stops() {
        let moves: Vec<_> = Control::ALL.into_iter().filter(|&c| is_move(c)).collect();
        assert_eq!(
            moves,
            [
                Control::FocusRelative,
                Control::ZoomRelative,
                Control::PanTiltRelative,
                Control::RollRelative
            ]
        );
        assert!(moves.iter().all(|c| c.key().ends_with("-move")));
        assert_eq!(
            stopped(parse(Control::PanTiltRelative, "1,5,-1,3").unwrap()),
            parse(Control::PanTiltRelative, "0,5,0,3").unwrap()
        );
        assert_eq!(
            stopped(parse(Control::ZoomRelative, "-1,2,digital").unwrap()),
            parse(Control::ZoomRelative, "0,2,digital").unwrap()
        );
        assert_eq!(
            stopped(parse(Control::FocusRelative, "1,9").unwrap()),
            parse(Control::FocusRelative, "0,9").unwrap()
        );
    }

    #[test]
    fn degrees_print_short() {
        assert_eq!(degrees(9.0), "9");
        assert_eq!(degrees(-11.5), "-11.5");
        assert_eq!(degrees(1.0 / 3.0), "0.3333");
        assert_eq!(degrees(-0.000_01), "0");
    }
}
