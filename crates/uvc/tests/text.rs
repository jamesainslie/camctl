//! Text parsing and formatting of control values, and the typed UVC modes.

use camctl_uvc::{AeMode, Control, ParseValueError, PowerLineFrequency, Value, accepted_forms};

fn parse(c: Control, text: &str) -> Result<Value, ParseValueError> {
    Value::parse(c, text)
}

fn show(c: Control, v: Value) -> String {
    v.display(c).to_string()
}

#[test]
fn power_line_frequency_codes_follow_the_spec() {
    let all = [
        (0, PowerLineFrequency::Off, "off"),
        (1, PowerLineFrequency::Hz50, "50Hz"),
        (2, PowerLineFrequency::Hz60, "60Hz"),
        (3, PowerLineFrequency::Auto, "auto"),
    ];
    for (code, mode, text) in all {
        assert_eq!(PowerLineFrequency::try_from(code), Ok(mode));
        assert_eq!(i64::from(mode), code);
        assert_eq!(mode.to_string(), text);
    }
    assert!(PowerLineFrequency::try_from(4).is_err());
    assert!(PowerLineFrequency::try_from(-1).is_err());
}

#[test]
fn ae_mode_is_a_bit_set_of_the_four_spec_modes() {
    assert_eq!(i64::from(AeMode::MANUAL), 1);
    assert_eq!(i64::from(AeMode::AUTO), 2);
    assert_eq!(i64::from(AeMode::SHUTTER_PRIORITY), 4);
    assert_eq!(i64::from(AeMode::APERTURE_PRIORITY), 8);
    let modes = AeMode::try_from(0b1011).unwrap();
    assert!(modes.contains(AeMode::MANUAL));
    assert!(modes.contains(AeMode::AUTO));
    assert!(!modes.contains(AeMode::SHUTTER_PRIORITY));
    assert!(modes.contains(AeMode::APERTURE_PRIORITY));
    assert!(!modes.is_single());
    assert!(AeMode::AUTO.is_single());
    assert_eq!(AeMode::MANUAL | AeMode::AUTO, AeMode::from_bits(3));
    assert_eq!(modes.to_string(), "manual+auto+aperture");
    assert_eq!(AeMode::EMPTY.to_string(), "none");
    assert_eq!(AeMode::from_bits(0x11).to_string(), "manual+0x10");
    assert!(AeMode::try_from(256).is_err());
    assert!(AeMode::try_from(-1).is_err());
}

#[test]
fn integers_for_scalars() {
    assert_eq!(parse(Control::ZoomAbsolute, "40").unwrap(), Value::Int(40));
    assert_eq!(parse(Control::Brightness, " -5 ").unwrap(), Value::Int(-5));
    assert!(parse(Control::ZoomAbsolute, "forty").is_err());
    assert_eq!(show(Control::ZoomAbsolute, Value::Int(40)), "40");
}

#[test]
fn scalars_are_checked_against_their_wire_width() {
    assert!(parse(Control::ZoomAbsolute, "65535").is_ok());
    assert!(parse(Control::ZoomAbsolute, "65536").is_err());
    assert!(parse(Control::ZoomAbsolute, "-1").is_err());
    assert!(parse(Control::Brightness, "-32768").is_ok());
    assert!(parse(Control::Brightness, "-32769").is_err());
    assert!(parse(Control::ExposureTimeAbsolute, "4294967295").is_ok());
}

#[test]
fn switches_parse_in_any_case() {
    for on in ["on", "ON", "On", "true", "TRUE", "True", "1"] {
        assert_eq!(
            parse(Control::FocusAuto, on).unwrap(),
            Value::Int(1),
            "{on}"
        );
    }
    for off in ["off", "OFF", "Off", "false", "FALSE", "0"] {
        assert_eq!(
            parse(Control::FocusAuto, off).unwrap(),
            Value::Int(0),
            "{off}"
        );
    }
    assert!(parse(Control::FocusAuto, "maybe").is_err());
    assert_eq!(show(Control::FocusAuto, Value::Int(1)), "on");
    assert_eq!(show(Control::FocusAuto, Value::Int(0)), "off");
}

#[test]
fn anti_flicker_by_name_in_any_case() {
    let c = Control::PowerLineFrequency;
    assert_eq!(parse(c, "off").unwrap(), Value::Int(0));
    assert_eq!(parse(c, "50").unwrap(), Value::Int(1));
    assert_eq!(parse(c, "50Hz").unwrap(), Value::Int(1));
    assert_eq!(parse(c, "60 hz").unwrap(), Value::Int(2));
    assert_eq!(parse(c, "60").unwrap(), Value::Int(2));
    assert_eq!(parse(c, "AUTO").unwrap(), Value::Int(3));
    assert!(parse(c, "70").is_err());
    assert_eq!(show(c, Value::Int(2)), "60Hz");
    // A code outside the spec still prints in a form that reads back.
    assert_eq!(show(c, Value::Int(9)), "0x09");
    assert_eq!(parse(c, "0x09").unwrap(), Value::Int(9));
}

#[test]
fn exposure_modes_by_name() {
    let c = Control::AeMode;
    assert_eq!(parse(c, "manual").unwrap(), Value::Int(1));
    assert_eq!(parse(c, "Aperture").unwrap(), Value::Int(8));
    assert_eq!(parse(c, "shutter-priority").unwrap(), Value::Int(4));
    assert_eq!(parse(c, "manual+auto").unwrap(), Value::Int(3));
    assert_eq!(parse(c, "2").unwrap(), Value::Int(2));
    assert_eq!(parse(c, "none").unwrap(), Value::Int(0));
    assert!(parse(c, "sometimes").is_err());
    assert_eq!(show(c, Value::Int(0b1011)), "manual+auto+aperture");
}

#[test]
fn pan_tilt_reads_and_prints_as_degrees() {
    let c = Control::PanTiltAbsolute;
    assert_eq!(
        parse(c, "-20, 5.5").unwrap(),
        Value::PanTilt {
            pan: -72_000,
            tilt: 19_800
        }
    );
    assert!(parse(c, "10").is_err());
    assert!(parse(c, "nan,0").is_err());
    let v = Value::PanTilt {
        pan: 32_400,
        tilt: -302_400,
    };
    assert_eq!(show(c, v), "9,-84");
    assert_eq!(parse(c, &show(c, v)).unwrap(), v);
    let odd = Value::PanTilt { pan: 1, tilt: -1 };
    assert_eq!(parse(c, &show(c, odd)).unwrap(), odd);
}

#[test]
fn relative_moves() {
    let v = Value::PanTiltSpeed {
        pan: 1,
        pan_speed: 5,
        tilt: -1,
        tilt_speed: 3,
    };
    assert_eq!(parse(Control::PanTiltRelative, "1,5,-1,3").unwrap(), v);
    assert_eq!(show(Control::PanTiltRelative, v), "1,5,-1,3");

    let zoom = Value::ZoomSpeed {
        direction: -1,
        digital: false,
        speed: 2,
    };
    assert_eq!(parse(Control::ZoomRelative, "-1,2").unwrap(), zoom);
    assert_eq!(show(Control::ZoomRelative, zoom), "-1,2");
    let digital = Value::ZoomSpeed {
        direction: 1,
        digital: true,
        speed: 4,
    };
    assert_eq!(show(Control::ZoomRelative, digital), "1,4,digital");
    assert_eq!(
        parse(Control::ZoomRelative, "1,4,Digital").unwrap(),
        digital
    );

    let focus = Value::DirectionSpeed {
        direction: -1,
        speed: 7,
    };
    assert_eq!(parse(Control::FocusRelative, "-1,7").unwrap(), focus);
    assert_eq!(show(Control::FocusRelative, focus), "-1,7");
    assert!(parse(Control::FocusRelative, "-1,300").is_err());
}

#[test]
fn white_balance_component_is_blue_then_red() {
    let c = Control::WhiteBalanceComponent;
    let v = Value::WhiteBalance {
        blue: 1024,
        red: 1251,
    };
    assert_eq!(parse(c, "1024,1251").unwrap(), v);
    assert_eq!(show(c, v), "1024,1251");
}

#[test]
fn errors_name_the_control_and_what_it_accepts() {
    let e = parse(Control::FocusAuto, "maybe").unwrap_err().to_string();
    assert!(e.contains("focus-auto"), "{e}");
    assert!(e.contains("on or off"), "{e}");

    let e = parse(Control::PanTiltAbsolute, "10")
        .unwrap_err()
        .to_string();
    assert!(e.contains("pan-tilt"), "{e}");
    assert!(e.contains("PAN,TILT"), "{e}");

    let e = parse(Control::ZoomAbsolute, "70000")
        .unwrap_err()
        .to_string();
    assert!(e.contains("zoom"), "{e}");
    assert!(e.contains("65535"), "{e}");
}

#[test]
fn every_control_describes_its_accepted_forms() {
    for c in Control::ALL {
        assert!(!accepted_forms(c).is_empty(), "{c:?}");
    }
}

#[test]
fn a_value_of_the_wrong_shape_still_formats_without_debug_output() {
    let shown = show(
        Control::ZoomAbsolute,
        Value::WhiteBalance { blue: 1, red: 2 },
    );
    assert_eq!(shown, "1,2");
}
