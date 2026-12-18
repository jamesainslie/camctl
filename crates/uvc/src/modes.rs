//! Typed forms of the UVC controls whose integers carry named meanings.

use std::fmt;
use std::ops::{BitOr, BitOrAssign};

use crate::control::Width;
use crate::value::ValueError;

/// Anti-flicker setting: `PU_POWER_LINE_FREQUENCY_CONTROL` (UVC 1.1, 4.2.2.3.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PowerLineFrequency {
    /// Anti-flicker disabled (code 0).
    Off,
    /// Compensate for 50 Hz mains lighting (code 1).
    Hz50,
    /// Compensate for 60 Hz mains lighting (code 2).
    Hz60,
    /// The camera picks (code 3, added in UVC 1.5).
    Auto,
}

impl PowerLineFrequency {
    /// Every setting, in code order.
    pub const ALL: [PowerLineFrequency; 4] = [Self::Off, Self::Hz50, Self::Hz60, Self::Auto];

    /// The setting's wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Hz50 => 1,
            Self::Hz60 => 2,
            Self::Auto => 3,
        }
    }
}

impl TryFrom<i64> for PowerLineFrequency {
    type Error = ValueError;

    fn try_from(code: i64) -> Result<Self, ValueError> {
        Self::ALL
            .into_iter()
            .find(|f| i64::from(f.code()) == code)
            .ok_or(ValueError::NotAPowerLineFrequency(code))
    }
}

impl From<PowerLineFrequency> for i64 {
    fn from(f: PowerLineFrequency) -> i64 {
        i64::from(f.code())
    }
}

/// The canonical text form, which [`crate::Value::parse`] reads back:
/// `off`, `50Hz`, `60Hz` or `auto`.
impl fmt::Display for PowerLineFrequency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Hz50 => "50Hz",
            Self::Hz60 => "60Hz",
            Self::Auto => "auto",
        })
    }
}

/// Auto-exposure modes: the `bAutoExposureMode` bitmap of
/// `CT_AE_MODE_CONTROL` (UVC 1.1, 4.2.2.1.2).
///
/// A `GET_CUR` or `SET_CUR` value holds exactly one mode; `GET_RES` reports every
/// mode the camera supports as a set. Bits 4 to 7 are reserved by the spec
/// and kept as they are, so a value read from a camera survives a round
/// trip through this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct AeMode(u8);

/// Names of the four spec modes, in bit order, as [`AeMode`] prints them.
const AE_MODE_NAMES: [(AeMode, &str); 4] = [
    (AeMode::MANUAL, "manual"),
    (AeMode::AUTO, "auto"),
    (AeMode::SHUTTER_PRIORITY, "shutter"),
    (AeMode::APERTURE_PRIORITY, "aperture"),
];

impl AeMode {
    /// No mode at all.
    pub const EMPTY: AeMode = AeMode(0);
    /// Manual exposure time and iris (bit 0).
    pub const MANUAL: AeMode = AeMode(1);
    /// Automatic exposure time and iris (bit 1).
    pub const AUTO: AeMode = AeMode(2);
    /// Manual exposure time, automatic iris (bit 2).
    pub const SHUTTER_PRIORITY: AeMode = AeMode(4);
    /// Automatic exposure time, manual iris (bit 3).
    pub const APERTURE_PRIORITY: AeMode = AeMode(8);

    /// The set held in a raw bitmap, reserved bits included.
    #[must_use]
    pub const fn from_bits(bits: u8) -> AeMode {
        AeMode(bits)
    }

    /// The raw bitmap.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether every mode in `other` is in this set.
    #[must_use]
    pub const fn contains(self, other: AeMode) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether the set is empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether the set holds exactly one bit, as a value written to the
    /// camera must.
    #[must_use]
    pub const fn is_single(self) -> bool {
        self.0.is_power_of_two()
    }

    /// The mode named `name` (`manual`, `auto`, `shutter` or `aperture`,
    /// also `shutter-priority` and `aperture-priority`), in any case.
    #[must_use]
    pub fn from_name(name: &str) -> Option<AeMode> {
        let name = name.to_ascii_lowercase();
        let name = name.strip_suffix("-priority").unwrap_or(&name);
        AE_MODE_NAMES
            .into_iter()
            .find(|(_, n)| *n == name)
            .map(|(m, _)| m)
    }
}

impl TryFrom<i64> for AeMode {
    type Error = ValueError;

    fn try_from(bits: i64) -> Result<Self, ValueError> {
        u8::try_from(bits)
            .map(AeMode)
            .map_err(|_| ValueError::OutOfRange {
                value: bits,
                width: Width::One,
                signed: false,
            })
    }
}

impl From<AeMode> for i64 {
    fn from(m: AeMode) -> i64 {
        i64::from(m.0)
    }
}

impl BitOr for AeMode {
    type Output = AeMode;

    fn bitor(self, rhs: AeMode) -> AeMode {
        AeMode(self.0 | rhs.0)
    }
}

impl BitOrAssign for AeMode {
    fn bitor_assign(&mut self, rhs: AeMode) {
        self.0 |= rhs.0;
    }
}

/// The canonical text form, which [`crate::Value::parse`] reads back: the
/// mode names joined by `+` (`manual+aperture`), any reserved bits as one
/// trailing hex number (`manual+0x10`), and `none` for the empty set.
impl fmt::Display for AeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("none");
        }
        let mut first = true;
        let mut sep = |f: &mut fmt::Formatter<'_>| {
            let s = if first { "" } else { "+" };
            first = false;
            f.write_str(s)
        };
        let mut known = 0;
        for (mode, name) in AE_MODE_NAMES {
            known |= mode.0;
            if self.contains(mode) {
                sep(f)?;
                f.write_str(name)?;
            }
        }
        let reserved = self.0 & !known;
        if reserved != 0 {
            sep(f)?;
            write!(f, "{reserved:#04x}")?;
        }
        Ok(())
    }
}
