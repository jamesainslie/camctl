//! The standard UVC 1.1 camera terminal and processing unit controls.
//!
//! The analog-video processing unit controls (selectors 0x11, 0x12) and the
//! UVC 1.5 additions are left out on purpose: no webcam uses them.

/// Which kind of UVC unit a control belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnitKind {
    /// The camera terminal (an input terminal of type `ITT_CAMERA`): the
    /// optics and sensor, so exposure, focus, iris, zoom, pan, tilt and
    /// roll.
    CameraTerminal,
    /// The processing unit: image adjustments applied after capture, such
    /// as brightness, white balance and digital zoom.
    ProcessingUnit,
}

/// Width of a scalar control on the wire. UVC only uses these three.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Width {
    /// One byte (`b` fields in the UVC tables).
    One,
    /// Two bytes, little-endian (`w` fields).
    Two,
    /// Four bytes, little-endian (`dw` fields).
    Four,
}

impl Width {
    /// Number of bytes.
    #[must_use]
    pub const fn bytes(self) -> u16 {
        match self {
            Width::One => 1,
            Width::Two => 2,
            Width::Four => 4,
        }
    }
}

/// How a control's wire bytes are interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// One little-endian integer.
    Scalar {
        /// Bytes on the wire.
        width: Width,
        /// Whether the integer is two's complement signed.
        signed: bool,
    },
    /// On/off, one byte.
    Bool,
    /// One byte holding one of a fixed set of values.
    Enum,
    /// One byte bitmap (auto-exposure mode).
    Bitmap,
    /// Two signed 32-bit values, pan then tilt, in arc-seconds.
    PanTilt,
    /// Pan direction, pan speed, tilt direction, tilt speed (four bytes).
    PanTiltRelative,
    /// Zoom direction, digital zoom flag, speed (three bytes).
    ZoomRelative,
    /// Direction then speed, two bytes (focus and roll relative).
    DirectionSpeed,
    /// White balance blue then red, two unsigned 16-bit values.
    WhiteBalanceComponent,
}

impl Shape {
    /// Number of bytes on the wire.
    #[must_use]
    pub const fn size(self) -> u16 {
        match self {
            Shape::Scalar { width, .. } => width.bytes(),
            Shape::Bool | Shape::Enum | Shape::Bitmap => 1,
            Shape::PanTilt => 8,
            Shape::PanTiltRelative | Shape::WhiteBalanceComponent => 4,
            Shape::ZoomRelative => 3,
            Shape::DirectionSpeed => 2,
        }
    }
}

/// Static facts about a control from the UVC 1.1 specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlSpec {
    /// The unit that implements the control, which picks the unit id
    /// requests are sent to.
    pub unit: UnitKind,
    /// Control selector (high byte of wValue).
    pub selector: u8,
    /// Bit in the unit descriptor's bmControls that advertises it.
    pub bit: u8,
    /// Wire layout of the control's value, which also fixes `wLength`.
    pub shape: Shape,
    /// Short human-readable name, used for display (see the `Display`
    /// impl of [`Control`]). Not stable; use [`Control::key`] to persist.
    pub name: &'static str,
}

const fn ct(selector: u8, bit: u8, shape: Shape, name: &'static str) -> ControlSpec {
    ControlSpec {
        unit: UnitKind::CameraTerminal,
        selector,
        bit,
        shape,
        name,
    }
}

const fn pu(selector: u8, bit: u8, shape: Shape, name: &'static str) -> ControlSpec {
    ControlSpec {
        unit: UnitKind::ProcessingUnit,
        selector,
        bit,
        shape,
        name,
    }
}

const U16: Shape = Shape::Scalar {
    width: Width::Two,
    signed: false,
};
const I16: Shape = Shape::Scalar {
    width: Width::Two,
    signed: true,
};
const U32: Shape = Shape::Scalar {
    width: Width::Four,
    signed: false,
};
const I8: Shape = Shape::Scalar {
    width: Width::One,
    signed: true,
};

/// Defines [`Control`] and its catalogue from one row per control.
///
/// Each row is the variant's rustdoc, then
/// `Variant = unit(selector, bit, shape), key "kebab-key", name "Display name";`
/// where `unit` is `ct` (camera terminal) or `pu` (processing unit),
/// `selector` is the UVC control selector, `bit` its `bmControls` bit, and
/// `shape` its wire layout. Rows are listed in selector order, camera
/// terminal first, and that order is the order of [`Control::ALL`] and of
/// the derived `Ord`. The macro generates the enum, `ALL` (its length
/// counted from the rows), [`Control::spec`], [`Control::key`] and
/// [`Control::from_key`].
macro_rules! controls {
    (
        $(
            $(#[$doc:meta])*
            $variant:ident = $unit:ident($selector:literal, $bit:literal, $shape:expr),
                key $key:literal, name $name:literal;
        )*
    ) => {
        /// A standard UVC 1.1 camera terminal or processing unit control.
        ///
        /// Variants are ordered as in [`Control::ALL`]: camera terminal
        /// controls first, each unit's controls by selector.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Control {
            $(
                $(#[$doc])*
                $variant,
            )*
        }

        impl Control {
            /// Every control, camera terminal first, in declaration order.
            pub const ALL: [Control; [$(Control::$variant),*].len()] = [$(Control::$variant),*];

            /// Selector, capability bit, wire shape and display name.
            #[must_use]
            pub const fn spec(self) -> ControlSpec {
                match self {
                    $(Control::$variant => $unit($selector, $bit, $shape, $name),)*
                }
            }

            /// Stable kebab-case name, used by the CLI and in saved profiles.
            #[must_use]
            pub const fn key(self) -> &'static str {
                match self {
                    $(Control::$variant => $key,)*
                }
            }

            /// The control named `key` (see [`Control::key`]), or `None`
            /// for an unknown name.
            #[must_use]
            pub fn from_key(key: &str) -> Option<Control> {
                match key {
                    $($key => Some(Control::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

controls! {
    // Camera terminal (UVC 1.1 section 4.2.2.1, selectors from table A-12).

    /// `CT_SCANNING_MODE_CONTROL`: 0 for interlaced, 1 for progressive
    /// scanning.
    ScanningMode = ct(0x01, 0, Shape::Enum), key "scanning-mode", name "Scanning mode";
    /// `CT_AE_MODE_CONTROL`: the auto-exposure mode, one bit set. D0 manual
    /// (manual exposure time and iris), D1 auto, D2 shutter priority (manual
    /// exposure time, auto iris), D3 aperture priority (auto exposure time,
    /// manual iris). `GET_RES` reports the supported modes as a bitmap.
    AeMode = ct(0x02, 1, Shape::Bitmap), key "exposure-mode", name "Auto exposure mode";
    /// `CT_AE_PRIORITY_CONTROL`: 0 holds the frame rate constant, 1 lets
    /// auto exposure lower it to get a longer exposure in low light.
    AePriority = ct(0x03, 2, Shape::Enum), key "exposure-priority", name "Auto exposure priority";
    /// `CT_EXPOSURE_TIME_ABSOLUTE_CONTROL`: exposure time in units of
    /// 100 microseconds (0.0001 s). Only writable while the auto-exposure mode is manual or
    /// shutter priority.
    ExposureTimeAbsolute = ct(0x04, 3, U32), key "exposure", name "Exposure time";
    /// `CT_EXPOSURE_TIME_RELATIVE_CONTROL`: one step longer (1), shorter
    /// (-1), or back to the default (0).
    ExposureTimeRelative = ct(0x05, 4, I8), key "exposure-step", name "Exposure time step";
    /// `CT_FOCUS_ABSOLUTE_CONTROL`: distance to the focused target in
    /// millimetres, as the device maps it. Only writable with auto focus off.
    FocusAbsolute = ct(0x06, 5, U16), key "focus", name "Focus";
    /// `CT_FOCUS_RELATIVE_CONTROL`: move focus toward near (1) or infinity
    /// (-1) at a speed, or stop (0).
    FocusRelative = ct(0x07, 6, Shape::DirectionSpeed), key "focus-move", name "Focus move";
    /// `CT_FOCUS_AUTO_CONTROL`: continuous auto focus on (1) or off (0).
    FocusAuto = ct(0x08, 17, Shape::Bool), key "focus-auto", name "Auto focus";
    /// `CT_IRIS_ABSOLUTE_CONTROL`: aperture as f-stop times 100.
    IrisAbsolute = ct(0x09, 7, U16), key "iris", name "Iris";
    /// `CT_IRIS_RELATIVE_CONTROL`: open one step (1), close one step (-1),
    /// or back to the default (0).
    IrisRelative = ct(0x0a, 8, I8), key "iris-step", name "Iris step";
    /// `CT_ZOOM_ABSOLUTE_CONTROL`: objective focal length, in device units
    /// between the `GET_MIN` (widest) and `GET_MAX` (tightest) answers.
    ZoomAbsolute = ct(0x0b, 9, U16), key "zoom", name "Zoom";
    /// `CT_ZOOM_RELATIVE_CONTROL`: zoom toward telephoto (1) or wide (-1)
    /// at a speed, optionally into digital zoom, or stop (0).
    ZoomRelative = ct(0x0c, 10, Shape::ZoomRelative), key "zoom-move", name "Zoom move";
    /// `CT_PANTILT_ABSOLUTE_CONTROL`: pan then tilt, signed arc-seconds
    /// (see [`ARC_SECONDS_PER_DEGREE`](crate::ARC_SECONDS_PER_DEGREE)).
    /// Positive pan turns right as seen from above, positive tilt points up.
    PanTiltAbsolute = ct(0x0d, 11, Shape::PanTilt), key "pan-tilt", name "Pan and tilt";
    /// `CT_PANTILT_RELATIVE_CONTROL`: for each axis a direction (1, -1, or
    /// 0 to stop) and a speed. Keeps moving until told to stop.
    PanTiltRelative = ct(0x0e, 12, Shape::PanTiltRelative), key "pan-tilt-move", name "Pan and tilt move";
    /// `CT_ROLL_ABSOLUTE_CONTROL`: rotation about the optical axis, signed
    /// degrees.
    RollAbsolute = ct(0x0f, 13, I16), key "roll", name "Roll";
    /// `CT_ROLL_RELATIVE_CONTROL`: roll clockwise (1) or counter-clockwise
    /// (-1) at a speed, or stop (0).
    RollRelative = ct(0x10, 14, Shape::DirectionSpeed), key "roll-move", name "Roll move";
    /// `CT_PRIVACY_CONTROL`: privacy shutter closed (1) or open (0).
    Privacy = ct(0x11, 18, Shape::Bool), key "privacy", name "Privacy shutter";

    // Processing unit (UVC 1.1 section 4.2.2.3, selectors from table A-13).

    /// `PU_BACKLIGHT_COMPENSATION_CONTROL`: 0 is off; higher values
    /// compensate more for a bright background, in device-defined steps.
    BacklightCompensation = pu(0x01, 8, U16), key "backlight", name "Backlight compensation";
    /// `PU_BRIGHTNESS_CONTROL`: signed brightness offset, device units.
    Brightness = pu(0x02, 0, I16), key "brightness", name "Brightness";
    /// `PU_CONTRAST_CONTROL`: contrast, device units.
    Contrast = pu(0x03, 1, U16), key "contrast", name "Contrast";
    /// `PU_GAIN_CONTROL`: sensor gain (amplification), device units.
    Gain = pu(0x04, 9, U16), key "gain", name "Gain";
    /// `PU_POWER_LINE_FREQUENCY_CONTROL`: anti-flicker for mains lighting.
    /// 0 disabled, 1 for 50 Hz, 2 for 60 Hz.
    PowerLineFrequency = pu(0x05, 10, Shape::Enum), key "anti-flicker", name "Anti-flicker";
    /// `PU_HUE_CONTROL`: signed hue rotation in hundredths of a degree.
    /// Only writable with auto hue off.
    Hue = pu(0x06, 2, I16), key "hue", name "Hue";
    /// `PU_SATURATION_CONTROL`: colour saturation, device units.
    Saturation = pu(0x07, 3, U16), key "saturation", name "Saturation";
    /// `PU_SHARPNESS_CONTROL`: edge sharpening, device units.
    Sharpness = pu(0x08, 4, U16), key "sharpness", name "Sharpness";
    /// `PU_GAMMA_CONTROL`: gamma times 100.
    Gamma = pu(0x09, 5, U16), key "gamma", name "Gamma";
    /// `PU_WHITE_BALANCE_TEMPERATURE_CONTROL`: white balance as a colour
    /// temperature in kelvin. Only writable with auto white balance off.
    WhiteBalanceTemperature = pu(0x0a, 6, U16), key "white-balance", name "White balance";
    /// `PU_WHITE_BALANCE_TEMPERATURE_AUTO_CONTROL`: automatic colour
    /// temperature on (1) or off (0).
    WhiteBalanceTemperatureAuto = pu(0x0b, 12, Shape::Bool), key "white-balance-auto", name "Auto white balance";
    /// `PU_WHITE_BALANCE_COMPONENT_CONTROL`: white balance as separate
    /// blue and red gains, an alternative to the colour temperature.
    WhiteBalanceComponent = pu(0x0c, 7, Shape::WhiteBalanceComponent), key "white-balance-component", name "White balance (blue, red)";
    /// `PU_WHITE_BALANCE_COMPONENT_AUTO_CONTROL`: automatic blue and red
    /// gains on (1) or off (0).
    WhiteBalanceComponentAuto = pu(0x0d, 13, Shape::Bool), key "white-balance-component-auto", name "Auto white balance (component)";
    /// `PU_DIGITAL_MULTIPLIER_CONTROL`: how much digital zoom to apply,
    /// between the `GET_MIN` and `GET_MAX` answers. The processing unit's
    /// `wMaxMultiplier` ([`ProcessingUnit::max_multiplier`](crate::ProcessingUnit::max_multiplier))
    /// is the largest zoom factor times 100.
    DigitalMultiplier = pu(0x0e, 14, U16), key "digital-zoom", name "Digital zoom";
    /// `PU_DIGITAL_MULTIPLIER_LIMIT_CONTROL`: the ceiling the digital zoom
    /// factor may reach, in the same units as [`Control::DigitalMultiplier`].
    DigitalMultiplierLimit = pu(0x0f, 15, U16), key "digital-zoom-limit", name "Digital zoom limit";
    /// `PU_HUE_AUTO_CONTROL`: automatic hue on (1) or off (0).
    HueAuto = pu(0x10, 11, Shape::Bool), key "hue-auto", name "Auto hue";
}

/// Where to send requests for one control on one device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlAddress {
    /// `bUnitID` (or `bTerminalID`) of the unit implementing the control;
    /// the high byte of `wIndex`.
    pub unit_id: u8,
    /// `bInterfaceNumber` of the video control interface; the low byte of
    /// `wIndex`.
    pub interface: u8,
    /// Control selector; the high byte of `wValue`.
    pub selector: u8,
}

impl std::fmt::Display for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.spec().name)
    }
}
