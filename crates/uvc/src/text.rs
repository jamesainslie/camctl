//! Control values as text: what a person types and what camctl prints.
//!
//! [`Value::parse`] reads a value for a control and [`Value::display`]
//! prints one. The printed form is the canonical text form: for every
//! value [`Value::decode`] can produce for a control, parsing its printed
//! form gives back the same value. Parsing checks only that the text fits
//! the control's wire field; rules about what a camera accepts for writing
//! (a switch is 0 or 1, one exposure mode at a time) stay with
//! [`Value::encode`].
//!
//! | Shape | Text form |
//! |---|---|
//! | scalar | an integer: `40`, `-5` |
//! | switch | `on` or `off` (also `true`/`false`, `1`/`0`, any case) |
//! | anti-flicker | `off`, `50Hz`, `60Hz` or `auto` (`50` and `60` too) |
//! | other enums | an integer: `1` |
//! | exposure mode | names joined by `+`: `manual`, `manual+aperture` |
//! | pan-tilt | `PAN,TILT` in degrees: `9,-84`, `-20,5.5` |
//! | pan-tilt move | `PAN,PAN_SPEED,TILT,TILT_SPEED`: `1,5,-1,3` |
//! | zoom move | `DIRECTION,SPEED`, or `DIRECTION,SPEED,digital` |
//! | focus or roll move | `DIRECTION,SPEED`: `-1,2` |
//! | white balance component | `BLUE,RED`: `1024,1251` |

use std::fmt;

use crate::control::{Control, Shape, Width};
use crate::modes::{AeMode, PowerLineFrequency};
use crate::value::Value;

/// Text that is not a value for a control. Every message names the
/// control's key and the forms it accepts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ParseValueError {
    /// Text in none of the forms the control accepts.
    #[error("{key}: {text:?} is not a valid value; {key} takes {form}")]
    Invalid {
        /// The control's key, as [`Control::key`] gives it.
        key: &'static str,
        /// The offending text, or the part of it that is wrong.
        text: String,
        /// The forms the control accepts, as [`accepted_forms`] gives them.
        form: &'static str,
    },
    /// The wrong number of comma-separated fields.
    #[error("{key}: got {got} comma-separated values; {key} takes {form}")]
    WrongCount {
        /// The control's key, as [`Control::key`] gives it.
        key: &'static str,
        /// How many fields the text had.
        got: usize,
        /// The forms the control accepts, as [`accepted_forms`] gives them.
        form: &'static str,
    },
    /// A number outside what the control's wire field can carry.
    #[error("{key}: {text} is outside the range {min} to {max}; {key} takes {form}")]
    OutOfRange {
        /// The control's key, as [`Control::key`] gives it.
        key: &'static str,
        /// The number as typed.
        text: String,
        /// The smallest number the field carries.
        min: i64,
        /// The largest number the field carries.
        max: i64,
        /// The forms the control accepts, as [`accepted_forms`] gives them.
        form: &'static str,
    },
}

/// The text forms `control` accepts, for help text and error messages:
/// for example `on or off (also true/false or 1/0, in any case)`.
#[must_use]
pub fn accepted_forms(control: Control) -> &'static str {
    match control.spec().shape {
        Shape::Scalar { width, signed } => match (width, signed) {
            (Width::One, false) => "an integer from 0 to 255",
            (Width::One, true) => "an integer from -128 to 127",
            (Width::Two, false) => "an integer from 0 to 65535",
            (Width::Two, true) => "an integer from -32768 to 32767",
            (Width::Four, false) => "an integer from 0 to 4294967295",
            (Width::Four, true) => "an integer from -2147483648 to 2147483647",
        },
        Shape::Bool => "on or off (also true/false or 1/0, in any case)",
        Shape::Enum if control == Control::PowerLineFrequency => {
            "off, 50, 60 or auto (also 50Hz or 60Hz, or a raw code such as 0x03)"
        }
        Shape::Enum => "an integer from 0 to 255",
        Shape::Bitmap => {
            "manual, auto, shutter or aperture, joined with + for several (or a bitmap such as 0x0a)"
        }
        Shape::PanTilt => "PAN,TILT in degrees, such as -20,5.5",
        Shape::PanTiltRelative => {
            "PAN,PAN_SPEED,TILT,TILT_SPEED: directions -1, 0 or 1, speeds 0 to 255"
        }
        Shape::ZoomRelative => {
            "DIRECTION,SPEED or DIRECTION,SPEED,digital: direction -1, 0 or 1, speed 0 to 255"
        }
        Shape::DirectionSpeed => "DIRECTION,SPEED: direction -1, 0 or 1, speed 0 to 255",
        Shape::WhiteBalanceComponent => "BLUE,RED, each from 0 to 65535",
    }
}

impl Value {
    /// Parse `text` as a value for `control`, in any form
    /// [`accepted_forms`] lists. Surrounding whitespace, and whitespace
    /// around commas, is ignored.
    pub fn parse(control: Control, text: &str) -> Result<Value, ParseValueError> {
        Parser::new(control).value(text.trim())
    }

    /// The canonical text form of this value for `control`, which
    /// [`Value::parse`] reads back to the same value. A value whose shape
    /// does not match the control's still prints, in its own shape's form.
    #[must_use]
    pub fn display(&self, control: Control) -> ValueDisplay {
        ValueDisplay {
            control,
            value: *self,
        }
    }
}

/// A value printed for one control; see [`Value::display`].
#[derive(Debug, Clone, Copy)]
pub struct ValueDisplay {
    control: Control,
    value: Value,
}

impl fmt::Display for ValueDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.value {
            Value::Int(v) => match self.control.spec().shape {
                Shape::Bool => match v {
                    0 => f.write_str("off"),
                    1 => f.write_str("on"),
                    other => write!(f, "{other}"),
                },
                Shape::Enum if self.control == Control::PowerLineFrequency => {
                    match PowerLineFrequency::try_from(v) {
                        Ok(setting) => write!(f, "{setting}"),
                        // Not a spec code: hex, so it cannot be read back
                        // as 50 or 60 hertz.
                        Err(_) if (0..=255).contains(&v) => write!(f, "{v:#04x}"),
                        Err(_) => write!(f, "{v}"),
                    }
                }
                Shape::Bitmap => match AeMode::try_from(v) {
                    Ok(modes) => write!(f, "{modes}"),
                    Err(_) => write!(f, "{v}"),
                },
                _ => write!(f, "{v}"),
            },
            Value::PanTilt { pan, tilt } => {
                write!(f, "{},{}", degrees(pan), degrees(tilt))
            }
            Value::PanTiltSpeed {
                pan,
                pan_speed,
                tilt,
                tilt_speed,
            } => write!(f, "{pan},{pan_speed},{tilt},{tilt_speed}"),
            Value::ZoomSpeed {
                direction,
                digital,
                speed,
            } => {
                write!(f, "{direction},{speed}")?;
                if digital {
                    f.write_str(",digital")?;
                }
                Ok(())
            }
            Value::DirectionSpeed { direction, speed } => write!(f, "{direction},{speed}"),
            Value::WhiteBalance { blue, red } => write!(f, "{blue},{red}"),
        }
    }
}

/// Arc-seconds as degrees with at most four decimals, trailing zeros
/// dropped. Four decimals (0.18 arc-seconds) always round back to the same
/// whole arc-second.
fn degrees(arc_seconds: i32) -> String {
    let text = format!(
        "{:.4}",
        f64::from(arc_seconds) / crate::value::ARC_SECONDS_PER_DEGREE
    );
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Parses text for one control, carrying what its errors need.
struct Parser {
    control: Control,
    key: &'static str,
    form: &'static str,
}

impl Parser {
    fn new(control: Control) -> Parser {
        Parser {
            control,
            key: control.key(),
            form: accepted_forms(control),
        }
    }

    fn invalid(&self, text: &str) -> ParseValueError {
        ParseValueError::Invalid {
            key: self.key,
            text: text.to_owned(),
            form: self.form,
        }
    }

    /// An integer in `min..=max`, decimal or `0x` hex.
    fn int(&self, text: &str, min: i64, max: i64) -> Result<i64, ParseValueError> {
        let v = parse_int(text).ok_or_else(|| self.invalid(text))?;
        if (min..=max).contains(&v) {
            Ok(v)
        } else {
            Err(ParseValueError::OutOfRange {
                key: self.key,
                text: text.to_owned(),
                min,
                max,
                form: self.form,
            })
        }
    }

    fn i8(&self, text: &str) -> Result<i8, ParseValueError> {
        let v = self.int(text, i64::from(i8::MIN), i64::from(i8::MAX))?;
        i8::try_from(v).map_err(|_| self.invalid(text))
    }

    fn u8(&self, text: &str) -> Result<u8, ParseValueError> {
        let v = self.int(text, 0, i64::from(u8::MAX))?;
        u8::try_from(v).map_err(|_| self.invalid(text))
    }

    fn u16(&self, text: &str) -> Result<u16, ParseValueError> {
        let v = self.int(text, 0, i64::from(u16::MAX))?;
        u16::try_from(v).map_err(|_| self.invalid(text))
    }

    fn degrees(&self, text: &str) -> Result<f64, ParseValueError> {
        text.parse().map_err(|_| self.invalid(text))
    }

    /// Exactly `N` comma-separated fields.
    fn fields<'t, const N: usize>(&self, text: &'t str) -> Result<[&'t str; N], ParseValueError> {
        let parts: Vec<&str> = text.split(',').map(str::trim).collect();
        let got = parts.len();
        parts.try_into().map_err(|_| ParseValueError::WrongCount {
            key: self.key,
            got,
            form: self.form,
        })
    }

    fn value(&self, text: &str) -> Result<Value, ParseValueError> {
        let lower = text.to_ascii_lowercase();
        Ok(match self.control.spec().shape {
            Shape::Scalar { width, signed } => {
                let (min, max) = bounds(width, signed);
                Value::Int(self.int(text, min, max)?)
            }
            Shape::Bool => Value::Int(match lower.as_str() {
                "on" | "true" => 1,
                "off" | "false" => 0,
                // 0, 1, and any other byte a camera may report.
                _ => self.int(text, 0, 255)?,
            }),
            Shape::Enum if self.control == Control::PowerLineFrequency => {
                Value::Int(self.power_line_frequency(text)?)
            }
            Shape::Enum => Value::Int(self.int(text, 0, 255)?),
            Shape::Bitmap => Value::Int(self.ae_modes(text)?),
            Shape::PanTilt => {
                let [pan, tilt] = self.fields(text)?;
                Value::pan_tilt_from_degrees(self.degrees(pan)?, self.degrees(tilt)?)
                    .map_err(|_| self.invalid(text))?
            }
            Shape::PanTiltRelative => {
                let [pan, pan_speed, tilt, tilt_speed] = self.fields(text)?;
                Value::PanTiltSpeed {
                    pan: self.i8(pan)?,
                    pan_speed: self.u8(pan_speed)?,
                    tilt: self.i8(tilt)?,
                    tilt_speed: self.u8(tilt_speed)?,
                }
            }
            Shape::ZoomRelative => self.zoom_speed(text)?,
            Shape::DirectionSpeed => {
                let [direction, speed] = self.fields(text)?;
                Value::DirectionSpeed {
                    direction: self.i8(direction)?,
                    speed: self.u8(speed)?,
                }
            }
            Shape::WhiteBalanceComponent => {
                let [blue, red] = self.fields(text)?;
                Value::WhiteBalance {
                    blue: self.u16(blue)?,
                    red: self.u16(red)?,
                }
            }
        })
    }

    /// A setting name, or a raw code in hex. Decimal numbers other than 0
    /// are refused, because `50` and `60` mean hertz, not codes.
    fn power_line_frequency(&self, text: &str) -> Result<i64, ParseValueError> {
        let setting = match text.to_ascii_lowercase().as_str() {
            "off" | "0" => PowerLineFrequency::Off,
            "50" | "50hz" | "50 hz" => PowerLineFrequency::Hz50,
            "60" | "60hz" | "60 hz" => PowerLineFrequency::Hz60,
            "auto" => PowerLineFrequency::Auto,
            hex if hex.starts_with("0x") => return self.int(hex, 0, 255),
            _ => return Err(self.invalid(text)),
        };
        Ok(i64::from(setting))
    }

    /// Mode names and bitmaps joined by `+`, or `none`.
    fn ae_modes(&self, text: &str) -> Result<i64, ParseValueError> {
        if text.eq_ignore_ascii_case("none") {
            return Ok(0);
        }
        let mut modes = AeMode::EMPTY;
        for token in text.split('+').map(str::trim) {
            modes |= match AeMode::from_name(token) {
                Some(mode) => mode,
                None => AeMode::from_bits(self.u8(token)?),
            };
        }
        Ok(i64::from(modes))
    }

    /// `DIRECTION,SPEED`, optionally followed by `digital` or `optical`.
    fn zoom_speed(&self, text: &str) -> Result<Value, ParseValueError> {
        let parts: Vec<&str> = text.split(',').map(str::trim).collect();
        let (direction, speed, digital) = match parts.as_slice() {
            [direction, speed] => (*direction, *speed, false),
            [direction, speed, lens] => {
                let digital = match lens.to_ascii_lowercase().as_str() {
                    "digital" | "on" | "true" | "1" => true,
                    "optical" | "off" | "false" | "0" => false,
                    _ => return Err(self.invalid(lens)),
                };
                (*direction, *speed, digital)
            }
            _ => {
                return Err(ParseValueError::WrongCount {
                    key: self.key,
                    got: parts.len(),
                    form: self.form,
                });
            }
        };
        Ok(Value::ZoomSpeed {
            direction: self.i8(direction)?,
            digital,
            speed: self.u8(speed)?,
        })
    }
}

/// The smallest and largest integer a scalar field carries.
fn bounds(width: Width, signed: bool) -> (i64, i64) {
    match (width, signed) {
        (Width::One, false) => (0, i64::from(u8::MAX)),
        (Width::One, true) => (i64::from(i8::MIN), i64::from(i8::MAX)),
        (Width::Two, false) => (0, i64::from(u16::MAX)),
        (Width::Two, true) => (i64::from(i16::MIN), i64::from(i16::MAX)),
        (Width::Four, false) => (0, i64::from(u32::MAX)),
        (Width::Four, true) => (i64::from(i32::MIN), i64::from(i32::MAX)),
    }
}

/// A decimal integer with an optional sign, or unsigned `0x` hex.
fn parse_int(text: &str) -> Option<i64> {
    let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    match hex {
        Some(digits) if digits.starts_with(['+', '-']) => None,
        Some(digits) => i64::from_str_radix(digits, 16).ok(),
        None => text.parse().ok(),
    }
}
