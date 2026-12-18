//! camctl's output, parsed and checked against the shapes `camctl --help`
//! documents. Every parser fails with a message that quotes what it got.

use camctl_core::identity::UsbIdentity;
use serde_json::{Map, Value};

/// One camera from `camctl --json list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// Its index, counting from 0.
    pub index: usize,
    /// Its product name.
    pub name: String,
    /// USB vendor ID.
    pub vendor_id: u16,
    /// USB product ID.
    pub product_id: u16,
    /// USB location.
    pub location: u32,
}

impl Listed {
    /// Its USB identity, as camctl matches saved poses by it.
    pub fn identity(&self) -> UsbIdentity {
        UsbIdentity {
            location: self.location,
            vendor_id: self.vendor_id,
            product_id: self.product_id,
        }
    }

    /// `VID:PID` as `-c` takes it.
    pub fn ids(&self) -> String {
        format!("{:04x}:{:04x}", self.vendor_id, self.product_id)
    }

    /// The location as `camctl list` prints it and `-c` takes it.
    pub fn location_text(&self) -> String {
        format!("{:#010x}", self.location)
    }
}

/// One control from `camctl --json controls`, `get` or `set`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRow {
    /// Its key, as `get` and `set` take it.
    pub key: String,
    /// Its display name.
    pub name: String,
    /// Its value in the form `set` takes, when it could be read.
    pub value: Option<String>,
    /// The reported minimum.
    pub min: Option<String>,
    /// The reported maximum.
    pub max: Option<String>,
    /// The reported step.
    pub step: Option<String>,
    /// The reported default.
    pub default: Option<String>,
    /// Why the value could not be read.
    pub error: Option<String>,
}

/// One frame size from `camctl --json formats`.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameSize {
    /// `MJPEG`, or the FourCC.
    pub format: String,
    /// Width in pixels.
    pub width: u64,
    /// Height in pixels.
    pub height: u64,
    /// Frame rates.
    pub fps: Vec<f64>,
}

/// Where the camera points, from `camctl point`: degrees right and up,
/// and the zoom, each `None` when the camera lacks it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aim {
    /// Degrees right of centre.
    pub right: Option<f64>,
    /// Degrees up from centre.
    pub up: Option<f64>,
    /// Zoom in the camera's units.
    pub zoom: Option<f64>,
}

const LIST_KEYS: [&str; 5] = ["index", "name", "vendor_id", "product_id", "location"];
const CONTROL_KEYS: [&str; 8] = [
    "key", "name", "value", "min", "max", "step", "default", "error",
];
const FORMAT_KEYS: [&str; 4] = ["format", "width", "height", "fps"];
const AIM_KEYS: [&str; 3] = ["right", "up", "zoom"];

fn parse(text: &str) -> Result<Value, String> {
    serde_json::from_str(text.trim()).map_err(|e| format!("not JSON ({e}): {text:?}"))
}

fn array<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("{what}: {value} is not an array"))
}

/// `value` as an object with exactly `keys`.
fn object<'a>(
    value: &'a Value,
    keys: &[&str],
    what: &str,
) -> Result<&'a Map<String, Value>, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| format!("{what}: {value} is not an object"))?;
    let mut got: Vec<&str> = obj.keys().map(String::as_str).collect();
    got.sort_unstable();
    let mut want = keys.to_vec();
    want.sort_unstable();
    if got != want {
        return Err(format!(
            "{what}: keys {got:?}, expected {want:?} in {value}"
        ));
    }
    Ok(obj)
}

fn string(obj: &Map<String, Value>, key: &str) -> Result<String, String> {
    obj[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{key}: {} is not a string", obj[key]))
}

fn optional_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match &obj[key] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        other => Err(format!("{key}: {other} is neither a string nor null")),
    }
}

fn optional_number(obj: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    match &obj[key] {
        Value::Null => Ok(None),
        Value::Number(n) => n
            .as_f64()
            .map(Some)
            .ok_or_else(|| format!("{key}: {n} is not a finite number")),
        other => Err(format!("{key}: {other} is neither a number nor null")),
    }
}

fn whole(obj: &Map<String, Value>, key: &str) -> Result<u64, String> {
    obj[key]
        .as_u64()
        .ok_or_else(|| format!("{key}: {} is not a whole number", obj[key]))
}

/// Exactly four lowercase hex digits.
fn hex4(text: &str) -> Option<u16> {
    (text.len() == 4 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| u16::from_str_radix(text, 16).ok())
        .flatten()
}

/// `0x` and exactly eight lowercase hex digits.
fn location(text: &str) -> Option<u32> {
    let hex = text.strip_prefix("0x")?;
    (hex.len() == 8 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| u32::from_str_radix(hex, 16).ok())
        .flatten()
}

/// `camctl --json list`: `[{"index", "name", "vendor_id", "product_id",
/// "location"}]`, IDs as 4 hex digits, location as `0x` and 8 hex digits,
/// indices counting from 0 in order.
pub fn parse_list(text: &str) -> Result<Vec<Listed>, String> {
    let value = parse(text)?;
    let mut cameras = Vec::new();
    for (position, row) in array(&value, "list")?.iter().enumerate() {
        let obj = object(row, &LIST_KEYS, "list")?;
        let index = whole(obj, "index")?;
        if usize::try_from(index) != Ok(position) {
            return Err(format!("list: index {index} at position {position}"));
        }
        let field = |key: &str, read: fn(&str) -> Option<u32>| {
            let text = string(obj, key)?;
            read(&text).ok_or_else(|| format!("list: {key} {text:?} is not in the documented form"))
        };
        let id = |text: &str| hex4(text).map(u32::from);
        let (vendor_id, product_id) = (field("vendor_id", id)?, field("product_id", id)?);
        cameras.push(Listed {
            index: position,
            name: string(obj, "name")?,
            vendor_id: u16::try_from(vendor_id).map_err(|e| e.to_string())?,
            product_id: u16::try_from(product_id).map_err(|e| e.to_string())?,
            location: field("location", location)?,
        });
    }
    Ok(cameras)
}

fn control_row(value: &Value) -> Result<ControlRow, String> {
    let obj = object(value, &CONTROL_KEYS, "control")?;
    Ok(ControlRow {
        key: string(obj, "key")?,
        name: string(obj, "name")?,
        value: optional_string(obj, "value")?,
        min: optional_string(obj, "min")?,
        max: optional_string(obj, "max")?,
        step: optional_string(obj, "step")?,
        default: optional_string(obj, "default")?,
        error: optional_string(obj, "error")?,
    })
}

/// `camctl --json get` or `set`: `{"key", "name", "value", "min", "max",
/// "step", "default", "error"}`, strings or null.
pub fn parse_control(text: &str) -> Result<ControlRow, String> {
    control_row(&parse(text)?)
}

/// `camctl --json controls`: an array of [`parse_control`]'s objects.
pub fn parse_controls(text: &str) -> Result<Vec<ControlRow>, String> {
    array(&parse(text)?, "controls")?
        .iter()
        .map(control_row)
        .collect()
}

/// `camctl --json formats`: `[{"format", "width", "height", "fps"}]`, the
/// rates an array of numbers.
pub fn parse_formats(text: &str) -> Result<Vec<FrameSize>, String> {
    let value = parse(text)?;
    let mut formats = Vec::new();
    for row in array(&value, "formats")? {
        let obj = object(row, &FORMAT_KEYS, "formats")?;
        let fps = array(&obj["fps"], "fps")?
            .iter()
            .map(|v| {
                v.as_f64()
                    .ok_or_else(|| format!("fps: {v} is not a number"))
            })
            .collect::<Result<_, _>>()?;
        formats.push(FrameSize {
            format: string(obj, "format")?,
            width: whole(obj, "width")?,
            height: whole(obj, "height")?,
            fps,
        });
    }
    Ok(formats)
}

/// `camctl --json point`: `{"right", "up", "zoom"}`, numbers or null.
pub fn parse_aim_json(text: &str) -> Result<Aim, String> {
    let value = parse(text)?;
    let obj = object(&value, &AIM_KEYS, "point")?;
    Ok(Aim {
        right: optional_number(obj, "right")?,
        up: optional_number(obj, "up")?,
        zoom: optional_number(obj, "zoom")?,
    })
}

/// `camctl point` as text: `right R up U zoom Z`, leaving out what the
/// camera lacks.
pub fn parse_aim_text(text: &str) -> Result<Aim, String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut aim = Aim {
        right: None,
        up: None,
        zoom: None,
    };
    for pair in words.chunks(2) {
        let [name, number] = pair else {
            return Err(format!("point: {text:?} ends in a name with no number"));
        };
        let number: f64 = number
            .parse()
            .map_err(|_| format!("point: {number:?} in {text:?} is not a number"))?;
        let slot = match *name {
            "right" => &mut aim.right,
            "up" => &mut aim.up,
            "zoom" => &mut aim.zoom,
            other => return Err(format!("point: unknown word {other:?} in {text:?}")),
        };
        if slot.replace(number).is_some() {
            return Err(format!("point: {name} twice in {text:?}"));
        }
    }
    if aim.right.is_some() != aim.up.is_some() || words.is_empty() {
        return Err(format!("point: {text:?} is not `right R up U zoom Z`"));
    }
    Ok(aim)
}

/// `camctl get pan-tilt`: `PAN,TILT` in degrees.
pub fn parse_pan_tilt(text: &str) -> Result<(f64, f64), String> {
    let (pan, tilt) = text
        .trim()
        .split_once(',')
        .ok_or_else(|| format!("pan-tilt: {text:?} is not PAN,TILT"))?;
    let number = |t: &str| {
        t.trim()
            .parse::<f64>()
            .map_err(|_| format!("pan-tilt: {t:?} in {text:?} is not a number"))
    };
    Ok((number(pan)?, number(tilt)?))
}

/// `camctl set KEY VALUE` as text: `KEY = VALUE`, the value read back.
pub fn parse_set_text(text: &str, key: &str) -> Result<String, String> {
    text.trim()
        .strip_prefix(key)
        .and_then(|rest| rest.strip_prefix(" = "))
        .map(str::to_owned)
        .ok_or_else(|| format!("set: {text:?} is not `{key} = VALUE`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"[{"index":0,"name":"OBSBOT Tiny 2 Lite","vendor_id":"3564","product_id":"fef9","location":"0x00122400"}]"#;

    #[test]
    fn a_list_in_the_documented_shape_parses() {
        let cameras = parse_list(LIST).unwrap();
        assert_eq!(
            cameras,
            vec![Listed {
                index: 0,
                name: "OBSBOT Tiny 2 Lite".to_owned(),
                vendor_id: 0x3564,
                product_id: 0xfef9,
                location: 0x0012_2400,
            }]
        );
        assert_eq!(cameras[0].ids(), "3564:fef9");
        assert_eq!(cameras[0].location_text(), "0x00122400");
        assert_eq!(parse_list("[]\n").unwrap(), vec![]);
    }

    #[test]
    fn a_list_off_the_documented_shape_is_refused() {
        for bad in [
            // An extra key.
            r#"[{"index":0,"name":"a","vendor_id":"3564","product_id":"fef9","location":"0x00122400","x":1}]"#,
            // Upper case or short IDs.
            r#"[{"index":0,"name":"a","vendor_id":"3564","product_id":"FEF9","location":"0x00122400"}]"#,
            r#"[{"index":0,"name":"a","vendor_id":"364","product_id":"fef9","location":"0x00122400"}]"#,
            // A location without its 0x or its eight digits.
            r#"[{"index":0,"name":"a","vendor_id":"3564","product_id":"fef9","location":"00122400"}]"#,
            r#"[{"index":0,"name":"a","vendor_id":"3564","product_id":"fef9","location":"0x122400"}]"#,
            // Indices out of order.
            r#"[{"index":1,"name":"a","vendor_id":"3564","product_id":"fef9","location":"0x00122400"}]"#,
            r#"{"index":0}"#,
            "no camera",
        ] {
            assert!(parse_list(bad).is_err(), "{bad} parsed");
        }
    }

    #[test]
    fn a_control_object_parses_with_nulls() {
        let row = parse_control(
            r#"{"key":"zoom","name":"Zoom","value":"40","min":"0","max":"100","step":"1","default":"0","error":null}"#,
        )
        .unwrap();
        assert_eq!(row.key, "zoom");
        assert_eq!(row.value.as_deref(), Some("40"));
        assert_eq!(row.max.as_deref(), Some("100"));
        assert_eq!(row.error, None);
        let unread = parse_control(
            r#"{"key":"zoom-move","name":"Zoom move","value":null,"min":null,"max":null,"step":null,"default":null,"error":"stalled"}"#,
        )
        .unwrap();
        assert_eq!(unread.value, None);
        assert_eq!(unread.error.as_deref(), Some("stalled"));
    }

    #[test]
    fn a_control_off_the_documented_shape_is_refused() {
        for bad in [
            r#"{"key":"zoom","name":"Zoom","value":40,"min":null,"max":null,"step":null,"default":null,"error":null}"#,
            r#"{"key":"zoom","name":"Zoom","value":"40","min":null,"max":null,"step":null,"default":null}"#,
            "[]",
        ] {
            assert!(parse_control(bad).is_err(), "{bad} parsed");
        }
        assert_eq!(parse_controls("[]").unwrap(), vec![]);
        assert!(parse_controls(r#"[{"key":"zoom"}]"#).is_err());
    }

    #[test]
    fn formats_parse_with_their_rates() {
        let formats =
            parse_formats(r#"[{"format":"MJPEG","width":1920,"height":1080,"fps":[30.0,25,5]}]"#)
                .unwrap();
        assert_eq!(
            formats,
            vec![FrameSize {
                format: "MJPEG".to_owned(),
                width: 1920,
                height: 1080,
                fps: vec![30.0, 25.0, 5.0],
            }]
        );
        assert!(
            parse_formats(r#"[{"format":"MJPEG","width":1920,"height":1080,"fps":30}]"#).is_err()
        );
        assert!(
            parse_formats(r#"[{"format":"MJPEG","width":-1,"height":1080,"fps":[]}]"#).is_err()
        );
    }

    #[test]
    fn an_aim_parses_from_json_and_text() {
        let want = Aim {
            right: Some(-10.0),
            up: Some(-5.5),
            zoom: Some(40.0),
        };
        assert_eq!(
            parse_aim_json(r#"{"right":-10,"up":-5.5,"zoom":40}"#).unwrap(),
            want
        );
        assert_eq!(parse_aim_text("right -10 up -5.5 zoom 40\n").unwrap(), want);
        let no_zoom = Aim { zoom: None, ..want };
        assert_eq!(
            parse_aim_json(r#"{"right":-10,"up":-5.5,"zoom":null}"#).unwrap(),
            no_zoom
        );
        assert_eq!(parse_aim_text("right -10 up -5.5").unwrap(), no_zoom);
        assert_eq!(
            parse_aim_text("zoom 3").unwrap(),
            Aim {
                right: None,
                up: None,
                zoom: Some(3.0)
            }
        );
    }

    #[test]
    fn an_aim_off_the_documented_shape_is_refused() {
        for bad in [
            r#"{"right":"1","up":2,"zoom":3}"#,
            r#"{"right":1,"up":2}"#,
            r#"{"right":1,"up":2,"zoom":3,"roll":0}"#,
        ] {
            assert!(parse_aim_json(bad).is_err(), "{bad} parsed");
        }
        for bad in [
            "",
            "right 1",
            "right 1 up",
            "left 1 up 2",
            "right x up 2",
            "zoom 1 zoom 2",
        ] {
            assert!(parse_aim_text(bad).is_err(), "{bad} parsed");
        }
    }

    #[test]
    fn pan_tilt_and_set_text_parse() {
        assert_eq!(parse_pan_tilt("9,-84\n").unwrap(), (9.0, -84.0));
        assert_eq!(parse_pan_tilt("-20.5, 5").unwrap(), (-20.5, 5.0));
        assert!(parse_pan_tilt("9").is_err());
        assert!(parse_pan_tilt("a,b").is_err());
        assert_eq!(parse_set_text("zoom = 40\n", "zoom").unwrap(), "40");
        assert_eq!(
            parse_set_text("pan-tilt = -20,5", "pan-tilt").unwrap(),
            "-20,5"
        );
        assert!(parse_set_text("zoom: 40", "zoom").is_err());
        assert!(parse_set_text("zoom = 40", "focus").is_err());
    }
}
