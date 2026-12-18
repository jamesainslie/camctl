//! Why a camera refused a control, in words a person can act on.
//!
//! A UVC camera stalls a request it will not carry out. The usual reason
//! is an automatic mode: with auto focus on, focus is the camera's to set.
//! `GET_INFO` says when that is so (its "disabled by automatic mode" bit),
//! and UVC fixes which automatic control owns which manual one.

use camctl_uvc::Control;

/// The automatic control that, when on, holds `control`, and the value
/// that releases it: `focus` is held by `focus-auto` until it is `off`.
#[must_use]
pub fn auto_owner(control: Control) -> Option<(Control, &'static str)> {
    match control {
        Control::FocusAbsolute | Control::FocusRelative => Some((Control::FocusAuto, "off")),
        Control::WhiteBalanceTemperature => Some((Control::WhiteBalanceTemperatureAuto, "off")),
        Control::WhiteBalanceComponent => Some((Control::WhiteBalanceComponentAuto, "off")),
        Control::Hue => Some((Control::HueAuto, "off")),
        Control::ExposureTimeAbsolute
        | Control::ExposureTimeRelative
        | Control::IrisAbsolute
        | Control::IrisRelative => Some((Control::AeMode, "manual")),
        _ => None,
    }
}

/// What to tell the user when the camera stalled a write to `control`.
/// `disabled_by_auto` is the `GET_INFO` bit, `None` when that could not be
/// read; `camera` is the `--camera` argument to repeat, quoted for the
/// shell, in the suggested command.
#[must_use]
pub fn refused_write(
    control: Control,
    disabled_by_auto: Option<bool>,
    camera: Option<&str>,
) -> String {
    let key = control.key();
    let release = auto_owner(control).map(|(owner, value)| {
        let camera = camera
            .map(|c| format!(" -c {}", shell_word(c)))
            .unwrap_or_default();
        (
            owner.key(),
            format!("camctl{camera} set {} {value}", owner.key()),
        )
    });
    match (disabled_by_auto, release) {
        (Some(true), Some((_, command))) => {
            format!("{key} is under auto control; run `{command}` first")
        }
        (Some(true), None) => {
            format!("{key} is under the camera's automatic control; turn that off first")
        }
        (None, Some((owner, command))) => format!(
            "the camera refused to set {key}; if {owner} is on it holds {key}, so run `{command}` first"
        ),
        (Some(false) | None, _) => {
            format!("the camera refused to set {key} (it stalled the request)")
        }
    }
}

/// `text` as one word for a POSIX shell or fish: as it is when it holds
/// nothing a shell treats specially, otherwise in single quotes.
fn shell_word(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:,/+@".contains(&b));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_owner_is_an_auto_switch_or_the_exposure_mode() {
        for c in Control::ALL {
            if let Some((owner, value)) = auto_owner(c) {
                assert!(
                    owner.key().ends_with("-auto") || owner == Control::AeMode,
                    "{c:?} owned by {owner:?}"
                );
                assert!(
                    camctl_uvc::Value::parse(owner, value).is_ok(),
                    "{value} is not a value for {owner:?}"
                );
            }
        }
    }

    #[test]
    fn auto_focus_names_the_command_that_releases_it() {
        assert_eq!(
            refused_write(Control::FocusAbsolute, Some(true), None),
            "focus is under auto control; run `camctl set focus-auto off` first"
        );
        assert_eq!(
            refused_write(Control::ExposureTimeAbsolute, Some(true), Some("1")),
            "exposure is under auto control; run `camctl -c 1 set exposure-mode manual` first"
        );
    }

    #[test]
    fn the_suggested_command_quotes_the_camera_for_the_shell() {
        let suggest = |camera| refused_write(Control::FocusAbsolute, Some(true), Some(camera));
        assert!(
            suggest("tiny 2").contains("`camctl -c 'tiny 2' set focus-auto off`"),
            "{}",
            suggest("tiny 2")
        );
        assert!(
            suggest("bob's cam").contains(r"`camctl -c 'bob'\''s cam' set focus-auto off`"),
            "{}",
            suggest("bob's cam")
        );
        assert!(suggest("$(rm)&").contains("-c '$(rm)&' set"));
        // Plain words and every other selector form go as they are.
        for plain in ["1", "tiny", "3564:fef9", "0x00122400", "c920-pro_v2.1"] {
            assert!(
                suggest(plain).contains(&format!("`camctl -c {plain} set")),
                "{}",
                suggest(plain)
            );
        }
    }

    #[test]
    fn an_unreadable_info_still_suggests_the_owner() {
        let text = refused_write(Control::WhiteBalanceTemperature, None, None);
        assert!(
            text.contains("`camctl set white-balance-auto off`"),
            "{text}"
        );
    }

    #[test]
    fn a_plain_refusal_says_so() {
        assert_eq!(
            refused_write(Control::ZoomAbsolute, Some(false), None),
            "the camera refused to set zoom (it stalled the request)"
        );
        assert_eq!(
            refused_write(Control::FocusAbsolute, Some(false), None),
            "the camera refused to set focus (it stalled the request)"
        );
        assert!(refused_write(Control::Gain, Some(true), None).contains("automatic control"));
    }
}
