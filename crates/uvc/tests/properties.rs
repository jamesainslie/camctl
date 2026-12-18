//! Property tests: wire round trips, text round trips, and descriptor
//! parsing that never panics.

use camctl_uvc::{Control, Shape, Value, Width, parse_configuration};
use proptest::prelude::*;
use proptest::sample::select;

const TINY2_LITE: &[u8] = include_bytes!("fixtures/obsbot-tiny-2-lite-config.bin");

/// Every wire shape, including each scalar width and signedness.
fn shapes() -> Vec<Shape> {
    let mut all = Vec::new();
    for width in [Width::One, Width::Two, Width::Four] {
        for signed in [false, true] {
            all.push(Shape::Scalar { width, signed });
        }
    }
    all.extend([
        Shape::Bool,
        Shape::Enum,
        Shape::Bitmap,
        Shape::PanTilt,
        Shape::PanTiltRelative,
        Shape::ZoomRelative,
        Shape::DirectionSpeed,
        Shape::WhiteBalanceComponent,
    ]);
    all
}

fn int_in(range: std::ops::RangeInclusive<i64>) -> BoxedStrategy<Value> {
    range.prop_map(Value::Int).boxed()
}

/// Values a control of `shape` accepts for writing.
fn writable(shape: Shape) -> BoxedStrategy<Value> {
    match shape {
        Shape::Scalar { width, signed } => {
            let range = match (width, signed) {
                (Width::One, false) => 0..=i64::from(u8::MAX),
                (Width::One, true) => i64::from(i8::MIN)..=i64::from(i8::MAX),
                (Width::Two, false) => 0..=i64::from(u16::MAX),
                (Width::Two, true) => i64::from(i16::MIN)..=i64::from(i16::MAX),
                (Width::Four, false) => 0..=i64::from(u32::MAX),
                (Width::Four, true) => i64::from(i32::MIN)..=i64::from(i32::MAX),
            };
            int_in(range)
        }
        Shape::Bool => int_in(0..=1),
        Shape::Enum => int_in(0..=255),
        Shape::Bitmap => (0..8u32).prop_map(|bit| Value::Int(1 << bit)).boxed(),
        Shape::PanTilt => (any::<i32>(), any::<i32>())
            .prop_map(|(pan, tilt)| Value::PanTilt { pan, tilt })
            .boxed(),
        Shape::PanTiltRelative => (any::<i8>(), any::<u8>(), any::<i8>(), any::<u8>())
            .prop_map(|(pan, pan_speed, tilt, tilt_speed)| Value::PanTiltSpeed {
                pan,
                pan_speed,
                tilt,
                tilt_speed,
            })
            .boxed(),
        Shape::ZoomRelative => (any::<i8>(), any::<bool>(), any::<u8>())
            .prop_map(|(direction, digital, speed)| Value::ZoomSpeed {
                direction,
                digital,
                speed,
            })
            .boxed(),
        Shape::DirectionSpeed => (any::<i8>(), any::<u8>())
            .prop_map(|(direction, speed)| Value::DirectionSpeed { direction, speed })
            .boxed(),
        Shape::WhiteBalanceComponent => (any::<u16>(), any::<u16>())
            .prop_map(|(blue, red)| Value::WhiteBalance { blue, red })
            .boxed(),
    }
}

/// A shape and a writable value for it.
fn shape_and_value() -> impl Strategy<Value = (Shape, Value)> {
    select(shapes()).prop_flat_map(|shape| (Just(shape), writable(shape)))
}

/// A shape and exactly its wire size in arbitrary bytes.
fn shape_and_bytes() -> impl Strategy<Value = (Shape, Vec<u8>)> {
    select(shapes()).prop_flat_map(|shape| {
        let size = usize::from(shape.size());
        (
            Just(shape),
            proptest::collection::vec(any::<u8>(), size..=size),
        )
    })
}

/// A control and the bytes a camera might answer for it.
fn control_and_bytes() -> impl Strategy<Value = (Control, Vec<u8>)> {
    select(Control::ALL.to_vec()).prop_flat_map(|c| {
        let size = usize::from(c.spec().shape.size());
        (Just(c), proptest::collection::vec(any::<u8>(), size..=size))
    })
}

/// A control and a value it accepts for writing.
fn control_and_value() -> impl Strategy<Value = (Control, Value)> {
    select(Control::ALL.to_vec()).prop_flat_map(|c| (Just(c), writable(c.spec().shape)))
}

proptest! {
    #[test]
    fn writable_values_survive_encode_then_decode((shape, value) in shape_and_value()) {
        let bytes = value.encode(shape).unwrap();
        prop_assert_eq!(bytes.len(), usize::from(shape.size()));
        prop_assert_eq!(Value::decode(shape, &bytes).unwrap(), value);
    }

    #[test]
    fn decoded_values_re_encode_to_the_same_value((shape, bytes) in shape_and_bytes()) {
        let value = Value::decode(shape, &bytes).unwrap();
        // Switches and the exposure-mode bitmap refuse some decodable
        // values for writing; whatever encodes must decode unchanged.
        if let Ok(again) = value.encode(shape) {
            prop_assert_eq!(Value::decode(shape, &again).unwrap(), value);
        }
    }

    #[test]
    fn decoding_any_bytes_never_panics(
        shape in select(shapes()),
        bytes in proptest::collection::vec(any::<u8>(), 0..16),
    ) {
        let _ = Value::decode(shape, &bytes);
    }

    #[test]
    fn anything_a_camera_reports_prints_in_a_form_that_reads_back(
        (control, bytes) in control_and_bytes(),
    ) {
        let value = Value::decode(control.spec().shape, &bytes).unwrap();
        let text = value.display(control).to_string();
        let parsed = Value::parse(control, &text);
        prop_assert_eq!(parsed, Ok(value), "{} printed as {:?}", control.key(), text);
    }

    #[test]
    fn writable_values_print_in_a_form_that_reads_back(
        (control, value) in control_and_value(),
    ) {
        let text = value.display(control).to_string();
        prop_assert_eq!(Value::parse(control, &text), Ok(value));
    }

    #[test]
    fn parsing_any_text_never_panics(control in select(Control::ALL.to_vec()), text in ".{0,40}") {
        let _ = Value::parse(control, &text);
    }

    #[test]
    fn descriptor_parsing_never_panics_on_arbitrary_bytes(
        bytes in proptest::collection::vec(any::<u8>(), 0..1024),
    ) {
        let _ = parse_configuration(&bytes);
    }

    #[test]
    fn descriptor_parsing_never_panics_on_a_damaged_real_descriptor(
        edits in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..16),
        cut in any::<prop::sample::Index>(),
    ) {
        let mut bytes = TINY2_LITE.to_vec();
        for (at, byte) in edits {
            let i = at.index(bytes.len());
            bytes[i] = byte;
        }
        let _ = parse_configuration(&bytes);
        let end = cut.index(bytes.len() + 1);
        let _ = parse_configuration(&bytes[..end]);
    }
}
