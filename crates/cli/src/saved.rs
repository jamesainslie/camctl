//! The pose camctl.app remembers for each camera, read from its user
//! defaults (domain `us.ainslies.camctl`, key `pose.<AVFoundation unique
//! ID>`, text as [`Pose::encode`] writes it), so `camctl wake` can send a
//! camera back to where the app last saw it point.

use std::process::Command;

use camctl_core::identity::UsbIdentity;
use camctl_core::pose::Pose;

/// The app's user defaults domain.
const DOMAIN: &str = "us.ainslies.camctl";

/// The app's user defaults, as `defaults read` prints them. `None` when
/// the app has saved nothing or `defaults` fails.
#[must_use]
pub fn read_defaults() -> Option<String> {
    let out = Command::new("/usr/bin/defaults")
        .args(["read", DOMAIN])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The pose saved for the camera at `identity`, from `defaults read`
/// output: lines such as `"pose.0x1224003564fef9" = "pan 11 tilt -11
/// zoom 0";`. The unique ID is matched by the identity it encodes.
#[must_use]
pub fn pose_for(defaults: &str, identity: UsbIdentity) -> Option<Pose> {
    defaults.lines().find_map(|line| {
        let (key, value) = line.trim().strip_suffix(';')?.split_once(" = ")?;
        let unique_id = unquote(key).strip_prefix("pose.")?;
        (UsbIdentity::from_unique_id(unique_id) == Some(identity))
            .then(|| Pose::decode(unquote(value)))
            .flatten()
    })
}

fn unquote(text: &str) -> &str {
    let text = text.trim();
    text.strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY: UsbIdentity = UsbIdentity {
        location: 0x0012_2400,
        vendor_id: 0x3564,
        product_id: 0xfef9,
    };

    const DEFAULTS: &str = r#"{
    NSAutoFillHeuristicControllerEnabled = 0;
    camera = 0x1224003564fef9;
    "pose.0x1124003564fef9" = "pan 1 tilt 2 zoom 3";
    "pose.0x1224003564fef9" = "pan 11 tilt -11.5 zoom 20";
}
"#;

    #[test]
    fn the_pose_for_this_camera_is_found() {
        assert_eq!(
            pose_for(DEFAULTS, TINY),
            Some(Pose {
                pan: 11.0,
                tilt: -11.5,
                zoom: 20.0
            })
        );
    }

    #[test]
    fn another_camera_has_none() {
        let other = UsbIdentity {
            location: 0x0099_0000,
            ..TINY
        };
        assert_eq!(pose_for(DEFAULTS, other), None);
        assert_eq!(pose_for("", TINY), None);
    }

    #[test]
    fn an_unquoted_key_and_a_damaged_pose_are_handled() {
        let unquoted = "    pose.0x1224003564fef9 = \"pan 1 tilt 2 zoom 3\";";
        assert_eq!(
            pose_for(unquoted, TINY),
            Some(Pose {
                pan: 1.0,
                tilt: 2.0,
                zoom: 3.0
            })
        );
        let damaged = "    \"pose.0x1224003564fef9\" = \"pan x tilt 2 zoom 3\";";
        assert_eq!(pose_for(damaged, TINY), None);
    }
}
