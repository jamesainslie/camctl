//! Putting the camera back as a test found it: which controls to write,
//! and in what order, from `camctl --json controls` before and after.

use super::json::ControlRow;

/// The automatic controls, and the exposure mode, which decide whether
/// the camera takes the manual controls they hold. They go back first.
const AUTOMATIC: [&str; 5] = [
    "focus-auto",
    "white-balance-auto",
    "white-balance-component-auto",
    "hue-auto",
    "exposure-mode",
];

/// The controls that move the camera, put back last: zoom, then aim.
const POSE: [&str; 2] = ["zoom", "pan-tilt"];

/// The moves the restore stops before anything else, with their stops:
/// direction zero, a speed of one.
pub const STOPS: [(&str, &str); 4] = [
    ("pan-tilt-move", "0,1,0,1"),
    ("zoom-move", "0,1"),
    ("focus-move", "0,1"),
    ("roll-move", "0,1"),
];

/// Whether `key` is a relative control (`*-move`, `*-step`), which has no
/// value to put back.
pub fn relative(key: &str) -> bool {
    key.ends_with("-move") || key.ends_with("-step")
}

/// The controls worth a get then set round trip, and putting back: every
/// absolute control that read, with its value. Relative controls and any
/// that failed to read are left out.
pub fn readable(rows: &[ControlRow]) -> Vec<(String, String)> {
    rows.iter()
        .filter(|r| !relative(&r.key) && r.error.is_none())
        .filter_map(|r| Some((r.key.clone(), r.value.clone()?)))
        .collect()
}

/// Which stage of a restore a control belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// The automatic controls, so the manual ones after them are taken.
    Automatic,
    /// Everything else that does not move the camera.
    Manual,
    /// Zoom, then pan and tilt.
    Pose,
}

fn stage(key: &str) -> (Stage, usize) {
    if let Some(i) = AUTOMATIC.iter().position(|k| *k == key) {
        (Stage::Automatic, i)
    } else if let Some(i) = POSE.iter().position(|k| *k == key) {
        (Stage::Pose, i)
    } else {
        (Stage::Manual, 0)
    }
}

/// The writes that put `before` back over `now` for one `stage`: each
/// control of that stage whose value changed, in a fixed order. A control
/// that cannot be read now is written anyway; one its automatic mode now
/// holds (see [`held`]) is left to the camera, because writing it would
/// be refused, or on some cameras turn the automatic mode off.
pub fn plan(
    before: &[(String, String)],
    now: &[(String, String)],
    only: Stage,
) -> Vec<(String, String)> {
    let mut writes: Vec<(String, String)> = before
        .iter()
        .filter(|(key, _)| stage(key).0 == only)
        .filter(|(key, value)| !now.iter().any(|(k, v)| k == key && v == value))
        .filter(|(key, _)| !held(key, now))
        .cloned()
        .collect();
    writes.sort_by_key(|(key, _)| stage(key));
    writes
}

/// Whether `key` is held by an automatic mode that is on in `now`: focus
/// by auto focus, white balance by its auto switches, hue by auto hue,
/// exposure time by the auto and aperture-priority modes and iris by the
/// auto and shutter-priority modes.
pub fn held(key: &str, now: &[(String, String)]) -> bool {
    let value = |owner: &str| {
        now.iter()
            .find(|(k, _)| k == owner)
            .map(|(_, v)| v.as_str())
    };
    let on = |owner: &str| value(owner) == Some("on");
    let mode = |modes: &[&str]| value("exposure-mode").is_some_and(|m| modes.contains(&m));
    match key {
        "focus" => on("focus-auto"),
        "white-balance" => on("white-balance-auto"),
        "white-balance-component" => on("white-balance-component-auto"),
        "hue" => on("hue-auto"),
        "exposure" => mode(&["auto", "aperture"]),
        "iris" => mode(&["auto", "shutter"]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, value: Option<&str>, error: Option<&str>) -> ControlRow {
        ControlRow {
            key: key.to_owned(),
            name: key.to_owned(),
            value: value.map(str::to_owned),
            min: None,
            max: None,
            step: None,
            default: None,
            error: error.map(str::to_owned),
        }
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn only_absolute_controls_that_read_are_kept() {
        let rows = [
            row("zoom", Some("40"), None),
            row("zoom-move", None, Some("stalled")),
            row("exposure-step", Some("0"), None),
            row("focus", None, Some("timed out")),
            row("pan-tilt", Some("9,-10"), None),
        ];
        assert_eq!(
            readable(&rows),
            pairs(&[("zoom", "40"), ("pan-tilt", "9,-10")])
        );
        assert!(relative("focus-move"));
        assert!(relative("iris-step"));
        assert!(!relative("focus"));
    }

    #[test]
    fn only_changed_controls_are_written_stage_by_stage() {
        let before = pairs(&[
            ("pan-tilt", "9,-10"),
            ("brightness", "0"),
            ("exposure-mode", "auto"),
            ("zoom", "40"),
            ("focus-auto", "off"),
            ("contrast", "50"),
            ("focus", "30"),
        ]);
        let now = pairs(&[
            ("pan-tilt", "20,0"),
            ("brightness", "0"),
            ("exposure-mode", "auto"),
            ("zoom", "0"),
            ("focus-auto", "on"),
            ("contrast", "50"),
        ]);
        assert_eq!(
            plan(&before, &now, Stage::Automatic),
            pairs(&[("focus-auto", "off")])
        );
        // With auto focus put back off, focus could not be read, so it is
        // written anyway.
        let mut released = now.clone();
        released[4].1 = "off".to_owned();
        assert_eq!(
            plan(&before, &released, Stage::Manual),
            pairs(&[("focus", "30")])
        );
        // Zoom goes before the aim.
        assert_eq!(
            plan(&before, &now, Stage::Pose),
            pairs(&[("zoom", "40"), ("pan-tilt", "9,-10")])
        );
        assert_eq!(plan(&before, &before, Stage::Pose), vec![]);
    }

    #[test]
    fn a_control_its_automatic_mode_holds_is_left_alone() {
        let before = pairs(&[
            ("focus", "30"),
            ("exposure", "100"),
            ("iris", "200"),
            ("gain", "5"),
        ]);
        let now = pairs(&[
            ("focus-auto", "on"),
            ("exposure-mode", "aperture"),
            ("gain", "9"),
        ]);
        assert_eq!(
            plan(&before, &now, Stage::Manual),
            pairs(&[("iris", "200"), ("gain", "5")])
        );
        let now = pairs(&[("focus-auto", "off"), ("exposure-mode", "shutter")]);
        assert!(!held("focus", &now));
        assert!(!held("exposure", &now));
        assert!(held("iris", &now));
        assert!(!held("gain", &now));
        // An owner the camera lacks holds nothing.
        assert!(!held("hue", &[]));
    }

    #[test]
    fn automatic_controls_keep_their_order() {
        let before = pairs(&[
            ("exposure-mode", "manual"),
            ("hue-auto", "off"),
            ("focus-auto", "off"),
        ]);
        let got: Vec<String> = plan(&before, &[], Stage::Automatic)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(got, ["focus-auto", "hue-auto", "exposure-mode"]);
    }
}
