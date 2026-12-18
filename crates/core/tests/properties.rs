//! Properties of the pure core types, checked over generated inputs.

use camctl_core::motion::Limits;
use camctl_core::pose::Pose;
use proptest::prelude::*;

/// Any finite `f64`, of either sign, including zero and subnormals.
fn finite() -> impl Strategy<Value = f64> {
    prop::num::f64::POSITIVE
        | prop::num::f64::NEGATIVE
        | prop::num::f64::NORMAL
        | prop::num::f64::SUBNORMAL
        | prop::num::f64::ZERO
}

/// NaN or either infinity.
fn not_finite() -> impl Strategy<Value = f64> {
    prop_oneof![Just(f64::NAN), Just(f64::INFINITY), Just(f64::NEG_INFINITY)]
}

/// Any `f64`, with the values that are not finite drawn often.
fn any_f64() -> impl Strategy<Value = f64> {
    prop_oneof![3 => finite(), 1 => not_finite()]
}

proptest! {
    #[test]
    fn a_finite_pose_survives_its_text_form(pan in finite(), tilt in finite(), zoom in finite()) {
        let pose = Pose { pan, tilt, zoom };
        prop_assert_eq!(Pose::decode(&pose.encode()), Some(pose));
    }

    #[test]
    fn a_pose_that_is_not_finite_is_never_kept(
        bad in not_finite(),
        axis in 0..3_usize,
        pan in any_f64(),
        tilt in any_f64(),
        zoom in any_f64(),
    ) {
        let mut pose = Pose { pan, tilt, zoom };
        match axis {
            0 => pose.pan = bad,
            1 => pose.tilt = bad,
            _ => pose.zoom = bad,
        }
        prop_assert_eq!(Pose::decode(&pose.encode()), None);
    }

    #[test]
    fn decoding_any_text_never_panics(text in ".*") {
        if let Some(pose) = Pose::decode(&text) {
            prop_assert!(pose.is_finite());
        }
    }

    #[test]
    fn clamp_stays_within_a_device_range(a in finite(), b in finite(), v in finite()) {
        let limits = Limits::from_range(a, b).expect("both ends are finite");
        let c = limits.clamp(v);
        prop_assert!(limits.min() <= c && c <= limits.max(), "{c} outside {limits:?}");
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "an in-range value must come back unchanged, exactly")]
    fn clamp_keeps_a_value_already_in_range(a in finite(), b in finite(), v in finite()) {
        let limits = Limits::from_range(a, b).expect("both ends are finite");
        prop_assume!(limits.min() <= v && v <= limits.max());
        prop_assert_eq!(limits.clamp(v), v);
    }

    #[test]
    fn clamp_holds_even_a_value_that_is_not_finite(a in finite(), b in finite(), v in any_f64()) {
        let limits = Limits::from_range(a, b).expect("both ends are finite");
        let c = limits.clamp(v);
        prop_assert!(limits.min() <= c && c <= limits.max(), "{c} outside {limits:?}");
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "an inverted range must return its max, exactly")]
    fn an_inverted_constant_range_clamps_to_its_max(
        min in finite(),
        max in finite(),
        v in any_f64(),
    ) {
        // `Limits::new` trusts its caller, so the range may be inverted;
        // as its rustdoc says, every value, NaN included, then becomes `max`.
        prop_assume!(min > max);
        prop_assert_eq!(Limits::new(min, max).clamp(v), max);
    }
}
