//! Which camera the suite drives, and the `-c` selectors that pick it.

use super::json::Listed;

/// The OBSBOT Tiny 2 Lite's USB vendor and product IDs.
pub const TINY_2_LITE: (u16, u16) = (0x3564, 0xfef9);

/// The environment variable that names another camera, as `-c` takes it.
pub const CAMERA_VAR: &str = "CAMCTL_HW_CAMERA";

/// The selector to pass to every camctl run, and the camera it picks:
/// `chosen` (from [`CAMERA_VAR`]) as given, or else the location of the
/// first Tiny 2 Lite, which no other camera shares.
pub fn choose(cameras: &[Listed], chosen: Option<&str>) -> Result<(String, Listed), String> {
    if let Some(selector) = chosen.map(str::trim).filter(|s| !s.is_empty()) {
        let camera =
            resolve(selector, cameras).map_err(|e| format!("{CAMERA_VAR}={selector:?}: {e}"))?;
        return Ok((selector.to_owned(), camera.clone()));
    }
    if cameras.is_empty() {
        return Err(format!(
            "no UVC camera is connected: connect an OBSBOT Tiny 2 Lite ({:04x}:{:04x})",
            TINY_2_LITE.0, TINY_2_LITE.1
        ));
    }
    cameras
        .iter()
        .find(|c| (c.vendor_id, c.product_id) == TINY_2_LITE)
        .map(|c| (c.location_text(), c.clone()))
        .ok_or_else(|| {
            format!(
                "no OBSBOT Tiny 2 Lite ({:04x}:{:04x}) is connected; the cameras are {}. Connect one, or name another camera with {CAMERA_VAR}",
                TINY_2_LITE.0,
                TINY_2_LITE.1,
                names(cameras)
            )
        })
}

fn names(cameras: &[Listed]) -> String {
    cameras
        .iter()
        .map(|c| format!("{} ({}, {})", c.name, c.ids(), c.location_text()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The camera `selector` picks, by the rules `camctl --help` documents:
/// all digits an index, `VID:PID` in hex, `0x` and a location, or else
/// part of the name in any case, a whole name winning over longer names.
/// Several matches, or none, is an error, as it is for camctl.
pub fn resolve<'a>(selector: &str, cameras: &'a [Listed]) -> Result<&'a Listed, String> {
    let text = selector.trim();
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return text
            .parse::<usize>()
            .ok()
            .and_then(|i| cameras.get(i))
            .ok_or_else(|| format!("no camera {text}"));
    }
    let ids = text
        .split_once(':')
        .and_then(|(v, p)| Some((hex4(v)?, hex4(p)?)));
    let location = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .filter(|hex| (1..=8).contains(&hex.len()))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok());
    let lower = text.to_lowercase();
    let mut found: Vec<&Listed> = cameras
        .iter()
        .filter(|c| match (ids, location) {
            (Some(ids), _) => (c.vendor_id, c.product_id) == ids,
            (None, Some(location)) => c.location == location,
            (None, None) => c.name.to_lowercase().contains(&lower),
        })
        .collect();
    if ids.is_none() && location.is_none() {
        let whole: Vec<&Listed> = found
            .iter()
            .copied()
            .filter(|c| c.name.to_lowercase() == lower)
            .collect();
        if !whole.is_empty() {
            found = whole;
        }
    }
    match found.as_slice() {
        [one] => Ok(one),
        [] => Err(format!("no camera matches {text}")),
        several => Err(format!("{text} matches {} cameras", several.len())),
    }
}

/// `selector` as camctl repeats it in a suggested command: the form it
/// read, printed back (an index without leading zeros, IDs in lower case,
/// a location as `0x` and eight digits, a name trimmed).
pub fn shown(selector: &str) -> String {
    let text = selector.trim();
    if !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
        && let Ok(index) = text.parse::<usize>()
    {
        return index.to_string();
    }
    if let Some((v, p)) = text.split_once(':')
        && let (Some(v), Some(p)) = (hex4(v), hex4(p))
    {
        return format!("{v:04x}:{p:04x}");
    }
    if let Some(location) = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .filter(|hex| (1..=8).contains(&hex.len()))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
    {
        return format!("{location:#010x}");
    }
    text.to_owned()
}

/// Exactly four hex digits, in any case.
fn hex4(text: &str) -> Option<u16> {
    (text.len() == 4 && text.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u16::from_str_radix(text, 16).ok())
        .flatten()
}

/// One way to name a camera with `-c`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// Its index in `camctl list`.
    Index,
    /// Part of its name.
    Name,
    /// Its `VID:PID`.
    Ids,
    /// Its USB location.
    Location,
}

impl Form {
    /// Every form, in the order camctl tries them.
    pub const ALL: [Form; 4] = [Form::Index, Form::Ids, Form::Location, Form::Name];
}

/// The selector of `form` that picks `camera` alone among `cameras`, or
/// why there is none. For a name, the first word of the camera's name
/// that no other camera's name contains, in lower case so the match
/// ignores case, or else the whole name when no other camera has it.
pub fn selector(form: Form, camera: &Listed, cameras: &[Listed]) -> Result<String, String> {
    let text = match form {
        Form::Index => camera.index.to_string(),
        Form::Ids => camera.ids(),
        Form::Location => camera.location_text(),
        Form::Name => camera
            .name
            .split_whitespace()
            .map(str::to_lowercase)
            .find(|word| picks_only(word, camera, cameras))
            .unwrap_or_else(|| camera.name.clone()),
    };
    match resolve(&text, cameras) {
        Ok(picked) if picked == camera => Ok(text),
        Ok(other) => Err(format!("{text} picks {} instead", other.name)),
        Err(e) => Err(e),
    }
}

/// Whether `word` names `camera` and no other camera.
fn picks_only(word: &str, camera: &Listed, cameras: &[Listed]) -> bool {
    // A word that reads as an index, IDs or a location is not a name.
    let plain =
        !word.bytes().all(|b| b.is_ascii_digit()) && !word.contains(':') && !word.starts_with("0x");
    plain
        && cameras
            .iter()
            .filter(|c| c.name.to_lowercase().contains(word))
            .all(|c| c == camera)
}

/// Two cameras where one's whole name is part of the other's, the shorter
/// first, if any are connected: `-c` with the shorter name must pick it.
pub fn overlapping_names(cameras: &[Listed]) -> Option<(&Listed, &Listed)> {
    cameras.iter().find_map(|short| {
        let lower = short.name.to_lowercase();
        cameras
            .iter()
            .find(|long| {
                long != &short
                    && long.name.to_lowercase().contains(&lower)
                    && long.name.len() > short.name.len()
            })
            .map(|long| (short, long))
    })
}

/// Whether the output at `me` differs from every other in `outputs` (one
/// per connected camera), so a selector's pick can be checked by it.
/// Cameras of one model give identical outputs, and then it cannot.
pub fn stands_out<T: PartialEq>(outputs: &[T], me: usize) -> bool {
    outputs.get(me).is_some_and(|mine| {
        outputs
            .iter()
            .enumerate()
            .all(|(i, other)| i == me || other != mine)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(index: usize, name: &str, ids: (u16, u16), location: u32) -> Listed {
        Listed {
            index,
            name: name.to_owned(),
            vendor_id: ids.0,
            product_id: ids.1,
            location,
        }
    }

    fn two() -> Vec<Listed> {
        vec![
            camera(0, "Logitech BRIO", (0x046d, 0x085e), 0x0011_0000),
            camera(1, "OBSBOT Tiny 2 Lite", TINY_2_LITE, 0x0012_2400),
        ]
    }

    #[test]
    fn the_first_tiny_is_chosen_by_location() {
        let cameras = two();
        let (selector, camera) = choose(&cameras, None).unwrap();
        assert_eq!(selector, "0x00122400");
        assert_eq!(camera, cameras[1]);
        // An empty variable is no choice.
        assert_eq!(choose(&cameras, Some(" ")).unwrap().0, "0x00122400");
    }

    #[test]
    fn the_variable_names_another_camera_and_is_passed_as_given() {
        let cameras = two();
        let (selector, camera) = choose(&cameras, Some("brio")).unwrap();
        assert_eq!(selector, "brio");
        assert_eq!(camera, cameras[0]);
        let err = choose(&cameras, Some("kiyo")).unwrap_err();
        assert!(err.contains("CAMCTL_HW_CAMERA=\"kiyo\""), "{err}");
    }

    #[test]
    fn no_tiny_fails_fast_naming_the_cameras() {
        let err = choose(&two()[..1], None).unwrap_err();
        assert!(err.contains("no OBSBOT Tiny 2 Lite (3564:fef9)"), "{err}");
        assert!(err.contains("Logitech BRIO"), "{err}");
        let err = choose(&[], None).unwrap_err();
        assert!(err.contains("no UVC camera is connected"), "{err}");
    }

    #[test]
    fn selectors_resolve_by_camctls_rules() {
        let cameras = two();
        for (text, index) in [
            ("1", 1),
            ("0", 0),
            ("3564:fef9", 1),
            ("3564:FEF9", 1),
            ("0x00122400", 1),
            ("0x122400", 1),
            ("TINY", 1),
            ("brio", 0),
        ] {
            assert_eq!(resolve(text, &cameras).unwrap().index, index, "{text}");
        }
        for bad in ["2", "1234:5678", "0x1", "kiyo", "o"] {
            assert!(resolve(bad, &cameras).is_err(), "{bad} resolved");
        }
    }

    #[test]
    fn selectors_are_shown_as_camctl_repeats_them() {
        for (given, shown_as) in [
            ("007", "7"),
            ("3564:FEF9", "3564:fef9"),
            ("0x122400", "0x00122400"),
            ("0X00122400", "0x00122400"),
            (" OBSBOT Tiny 2 Lite ", "OBSBOT Tiny 2 Lite"),
        ] {
            assert_eq!(shown(given), shown_as, "{given}");
        }
    }

    #[test]
    fn a_whole_name_wins_over_longer_names() {
        let cameras = vec![camera(0, "Cam Pro", (1, 2), 1), camera(1, "Cam", (1, 3), 2)];
        assert_eq!(resolve("cam", &cameras).unwrap().index, 1);
        assert!(resolve("ca", &cameras).is_err());
        assert_eq!(
            overlapping_names(&cameras),
            Some((&cameras[1], &cameras[0]))
        );
        assert_eq!(overlapping_names(&two()), None);
    }

    #[test]
    fn every_form_derives_a_selector_that_picks_the_camera() {
        let cameras = two();
        let tiny = &cameras[1];
        let got: Vec<_> = Form::ALL
            .iter()
            .map(|&f| selector(f, tiny, &cameras).unwrap())
            .collect();
        assert_eq!(got, ["1", "3564:fef9", "0x00122400", "obsbot"]);
    }

    #[test]
    fn a_shared_name_word_is_skipped_and_shared_ids_are_refused() {
        let cameras = vec![
            camera(0, "OBSBOT Tiny 2 Lite", TINY_2_LITE, 0x0011_0000),
            camera(1, "OBSBOT Tiny 2 Lite", TINY_2_LITE, 0x0012_0000),
            camera(2, "OBSBOT Meet", (0x3564, 0x0001), 0x0013_0000),
        ];
        assert!(selector(Form::Ids, &cameras[0], &cameras).is_err());
        // Neither "obsbot" nor any word, nor the whole name, is unique.
        assert!(selector(Form::Name, &cameras[0], &cameras).is_err());
        assert_eq!(selector(Form::Name, &cameras[2], &cameras).unwrap(), "meet");
        assert_eq!(
            selector(Form::Location, &cameras[1], &cameras).unwrap(),
            "0x00120000"
        );
        // A digit word such as "2" would read as an index, so it is not
        // used as a name.
        let lone = vec![camera(0, "2 Cam", (1, 2), 1), camera(1, "Cam", (1, 3), 2)];
        assert_eq!(selector(Form::Name, &lone[0], &lone).unwrap(), "2 Cam");
    }

    #[test]
    fn an_output_stands_out_only_when_no_other_camera_gives_it() {
        assert!(stands_out(&["tiny"], 0));
        assert!(stands_out(&["brio", "tiny"], 1));
        assert!(!stands_out(&["tiny", "brio", "tiny"], 0));
        assert!(!stands_out(&["tiny", "brio", "tiny"], 2));
        assert!(stands_out(&["tiny", "brio", "tiny"], 1));
        // Out of range is never standing out.
        assert!(!stands_out(&["tiny"], 1));
    }
}
