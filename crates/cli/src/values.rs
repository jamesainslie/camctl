//! Parse control values from the command line and format them for display.
//!
//! A thin wrapper over [`Value::parse`] and [`Value::display`], which own
//! the text forms; see [`camctl_uvc::accepted_forms`] for what each control
//! accepts.

use anyhow::Result;
use camctl_uvc::{Control, Value};

/// Parse `text` as a value for `control`.
pub fn parse(control: Control, text: &str) -> Result<Value> {
    Ok(Value::parse(control, text)?)
}

/// The canonical text form of `value` for `control`, which [`parse`] reads
/// back.
pub fn format(control: Control, value: &Value) -> String {
    value.display(control).to_string()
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
}
