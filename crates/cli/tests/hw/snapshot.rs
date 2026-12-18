//! The camera's starting state on disk, so a run that is killed before a
//! test puts the camera back (Ctrl-C to the test binary skips every
//! `Drop`) can be put right by the next run, or by `cargo xtask
//! hardware` replaying it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::json::Aim;

/// The environment variable naming the snapshot file.
pub const SNAPSHOT_VAR: &str = "CAMCTL_HW_SNAPSHOT";

/// The snapshot's file name in its default directory.
pub const FILE_NAME: &str = "hardware-snapshot.json";

/// What a test found the camera set to: everything a restore puts back.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The `-c` selector that picks the camera.
    pub selector: String,
    /// Every absolute control's value, as `get` prints it.
    pub controls: Vec<(String, String)>,
    /// The `*-move` controls the camera has, to stop first.
    pub moves: Vec<String>,
    /// Where the camera pointed, settled.
    pub aim: Aim,
}

/// The snapshot's path: `var` (from [`SNAPSHOT_VAR`]) when set and not
/// empty, or else [`FILE_NAME`] in `dir`.
pub fn path(var: Option<OsString>, dir: &Path) -> PathBuf {
    match var {
        Some(file) if !file.is_empty() => PathBuf::from(file),
        _ => dir.join(FILE_NAME),
    }
}

impl Snapshot {
    /// The snapshot as JSON: `{"selector", "controls": [[KEY, VALUE]],
    /// "moves": [KEY], "aim": {"right", "up", "zoom"}}`.
    pub fn to_json(&self) -> String {
        json!({
            "selector": self.selector,
            "controls": self.controls.iter().map(|(k, v)| [k, v]).collect::<Vec<_>>(),
            "moves": self.moves,
            "aim": {
                "right": self.aim.right,
                "up": self.aim.up,
                "zoom": self.aim.zoom,
            },
        })
        .to_string()
    }

    /// A snapshot from [`Snapshot::to_json`]'s JSON.
    pub fn from_json(text: &str) -> Result<Snapshot, String> {
        let value: Value =
            serde_json::from_str(text).map_err(|e| format!("not JSON ({e}): {text:?}"))?;
        let obj = value
            .as_object()
            .ok_or_else(|| format!("{value} is not an object"))?;
        let field = |key: &str| {
            obj.get(key)
                .ok_or_else(|| format!("{key} is missing from {value}"))
        };
        let text = |v: &Value, what: &str| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{what}: {v} is not a string"))
        };
        let list = |key: &str| {
            field(key)?
                .as_array()
                .ok_or_else(|| format!("{key} is not a list"))
        };
        let controls = list("controls")?
            .iter()
            .map(|pair| match pair.as_array().map(Vec::as_slice) {
                Some([k, v]) => Ok((text(k, "controls")?, text(v, "controls")?)),
                _ => Err(format!("controls: {pair} is not [KEY, VALUE]")),
            })
            .collect::<Result<_, String>>()?;
        let moves = list("moves")?
            .iter()
            .map(|m| text(m, "moves"))
            .collect::<Result<_, String>>()?;
        let aim = field("aim")?;
        let axis = |key: &str| match aim.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_f64()
                .map(Some)
                .ok_or_else(|| format!("aim {key}: {v} is not a number")),
        };
        Ok(Snapshot {
            selector: text(field("selector")?, "selector")?,
            controls,
            moves,
            aim: Aim {
                right: axis("right")?,
                up: axis("up")?,
                zoom: axis("zoom")?,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Snapshot {
        Snapshot {
            selector: "0x00122400".to_owned(),
            controls: vec![
                ("focus-auto".to_owned(), "on".to_owned()),
                ("zoom".to_owned(), "40".to_owned()),
                ("pan-tilt".to_owned(), "9,-10".to_owned()),
            ],
            moves: vec!["pan-tilt-move".to_owned(), "zoom-move".to_owned()],
            aim: Aim {
                right: Some(-9.0),
                up: Some(-10.0),
                zoom: Some(40.0),
            },
        }
    }

    #[test]
    fn a_snapshot_survives_the_round_trip_through_json() {
        let snap = sample();
        assert_eq!(Snapshot::from_json(&snap.to_json()), Ok(snap));
        let bare = Snapshot {
            aim: Aim {
                right: None,
                up: None,
                zoom: None,
            },
            moves: Vec::new(),
            ..sample()
        };
        assert_eq!(Snapshot::from_json(&bare.to_json()), Ok(bare));
    }

    #[test]
    fn a_damaged_snapshot_is_refused_saying_what_is_wrong() {
        for (text, says) in [
            ("", "not JSON"),
            ("[]", "not an object"),
            (
                r#"{"controls":[],"moves":[],"aim":{"right":null,"up":null,"zoom":null}}"#,
                "selector",
            ),
            (
                r#"{"selector":"0","controls":[["zoom"]],"moves":[],"aim":{"right":null,"up":null,"zoom":null}}"#,
                "controls",
            ),
            (
                r#"{"selector":"0","controls":[],"moves":[1],"aim":{"right":null,"up":null,"zoom":null}}"#,
                "moves",
            ),
            (
                r#"{"selector":"0","controls":[],"moves":[],"aim":{"right":"x","up":null,"zoom":null}}"#,
                "right",
            ),
        ] {
            let err = Snapshot::from_json(text).unwrap_err();
            assert!(err.contains(says), "{text:?}: {err}");
        }
    }

    #[test]
    fn the_variable_names_the_file_and_otherwise_the_directory_holds_it() {
        let dir = Path::new("/work/target/tmp");
        assert_eq!(
            path(Some("/elsewhere/snap.json".into()), dir),
            PathBuf::from("/elsewhere/snap.json")
        );
        assert_eq!(
            path(None, dir),
            PathBuf::from("/work/target/tmp/hardware-snapshot.json")
        );
        assert_eq!(
            path(Some(OsString::new()), dir),
            PathBuf::from("/work/target/tmp/hardware-snapshot.json")
        );
    }
}
