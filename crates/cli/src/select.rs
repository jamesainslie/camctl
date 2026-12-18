//! Which camera `--camera` means.
//!
//! The argument is read as, in order: an index from `camctl list` (all
//! digits), a USB vendor and product ID pair in hex (`3564:fef9`), a USB
//! location in hex (`0x00122400`), or else part of the camera's name, in
//! any case. A name matched whole wins over longer names containing it.

use std::fmt;
use std::str::FromStr;

use anyhow::Result;
use camctl_core::identity::UsbIdentity;

use crate::exit;

/// What `--camera` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// The camera at this index in `camctl list`.
    Index(usize),
    /// The camera with these USB IDs.
    Ids {
        /// USB vendor ID.
        vendor_id: u16,
        /// USB product ID.
        product_id: u16,
    },
    /// The camera at this USB location.
    Location(u32),
    /// The camera whose name contains this text, in any case.
    Name(String),
}

impl FromStr for Selector {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        if text.is_empty() {
            return Err("give an index, part of a name, VID:PID or a location".to_owned());
        }
        if text.bytes().all(|b| b.is_ascii_digit()) {
            return text
                .parse()
                .map(Selector::Index)
                .map_err(|_| format!("{text} is too large for an index"));
        }
        if let Some((vendor, product)) = text.split_once(':')
            && let (Some(vendor_id), Some(product_id)) = (hex4(vendor), hex4(product))
        {
            return Ok(Selector::Ids {
                vendor_id,
                product_id,
            });
        }
        if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))
            && (1..=8).contains(&hex.len())
            && let Ok(location) = u32::from_str_radix(hex, 16)
        {
            return Ok(Selector::Location(location));
        }
        Ok(Selector::Name(text.to_owned()))
    }
}

/// Exactly four hex digits.
fn hex4(text: &str) -> Option<u16> {
    (text.len() == 4 && text.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u16::from_str_radix(text, 16).ok())
        .flatten()
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Selector::Index(i) => write!(f, "{i}"),
            Selector::Ids {
                vendor_id,
                product_id,
            } => write!(f, "{vendor_id:04x}:{product_id:04x}"),
            Selector::Location(l) => write!(f, "{l:#010x}"),
            Selector::Name(n) => f.write_str(n),
        }
    }
}

/// One connected camera, as selection sees it.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    /// Its product name.
    pub name: &'a str,
    /// Its USB IDs and location.
    pub identity: UsbIdentity,
}

impl Candidate<'_> {
    fn matches(&self, selector: &Selector) -> bool {
        let id = self.identity;
        match selector {
            Selector::Index(_) => false,
            Selector::Ids {
                vendor_id,
                product_id,
            } => id.vendor_id == *vendor_id && id.product_id == *product_id,
            Selector::Location(l) => id.location == *l,
            Selector::Name(n) => self.name.to_lowercase().contains(&n.to_lowercase()),
        }
    }
}

/// One line of `camctl list` for the camera at `index`.
#[must_use]
pub fn describe(index: usize, camera: &Candidate<'_>) -> String {
    let id = camera.identity;
    format!(
        "{index}: {} ({:04x}:{:04x}, location {:#010x})",
        camera.name, id.vendor_id, id.product_id, id.location
    )
}

/// The index of the camera `selector` picks from `cameras` (the first when
/// there is no selector). A name matched whole, in any case, wins over
/// names that only contain it. Fails with [`exit::Exit::NoCamera`] when
/// none is connected, none matches, or several match equally well.
pub fn select(selector: Option<&Selector>, cameras: &[Candidate<'_>]) -> Result<usize> {
    if cameras.is_empty() {
        return Err(exit::no_camera("no UVC cameras found"));
    }
    let lines = |indices: &mut dyn Iterator<Item = usize>| {
        indices.fold(String::new(), |mut text, i| {
            text.push_str("\n  ");
            text.push_str(&describe(i, &cameras[i]));
            text
        })
    };
    let listing = || lines(&mut (0..cameras.len()));
    let Some(selector) = selector else {
        return Ok(0);
    };
    if let Selector::Index(i) = selector {
        return if *i < cameras.len() {
            Ok(*i)
        } else {
            Err(exit::no_camera(format!(
                "no camera {i} (digits pick a camera by index); the cameras are:{}",
                listing()
            )))
        };
    }
    let mut found: Vec<usize> = (0..cameras.len())
        .filter(|&i| cameras[i].matches(selector))
        .collect();
    // A whole name wins over the longer names that contain it.
    if let Selector::Name(name) = selector {
        let whole: Vec<usize> = found
            .iter()
            .copied()
            .filter(|&i| cameras[i].name.to_lowercase() == name.to_lowercase())
            .collect();
        if !whole.is_empty() {
            found = whole;
        }
    }
    match found.as_slice() {
        [one] => Ok(*one),
        [] => Err(exit::no_camera(format!(
            "no camera matches {selector}; the cameras are:{}",
            listing()
        ))),
        several => Err(exit::no_camera(format!(
            "{selector} matches {} cameras; pick one by index or location:{}",
            several.len(),
            lines(&mut several.iter().copied())
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{Exit, exit_for};

    fn parse(text: &str) -> Selector {
        text.parse().unwrap()
    }

    const TINY: Candidate<'static> = Candidate {
        name: "OBSBOT Tiny 2 Lite",
        identity: UsbIdentity {
            location: 0x0012_2400,
            vendor_id: 0x3564,
            product_id: 0xfef9,
        },
    };
    const LOGI: Candidate<'static> = Candidate {
        name: "Logitech BRIO",
        identity: UsbIdentity {
            location: 0x0011_0000,
            vendor_id: 0x046d,
            product_id: 0x085e,
        },
    };
    const TINY_TOO: Candidate<'static> = Candidate {
        name: "OBSBOT Tiny 2 Lite",
        identity: UsbIdentity {
            location: 0x0013_0000,
            vendor_id: 0x3564,
            product_id: 0xfef9,
        },
    };

    #[test]
    fn each_form_parses() {
        assert_eq!(parse("1"), Selector::Index(1));
        assert_eq!(
            parse("3564:FEF9"),
            Selector::Ids {
                vendor_id: 0x3564,
                product_id: 0xfef9
            }
        );
        assert_eq!(parse("0x00122400"), Selector::Location(0x0012_2400));
        assert_eq!(parse("0x122400"), Selector::Location(0x0012_2400));
        assert_eq!(parse("tiny"), Selector::Name("tiny".to_owned()));
        // Not quite IDs, so a name.
        assert_eq!(parse("35:fef9"), Selector::Name("35:fef9".to_owned()));
        assert!("".parse::<Selector>().is_err());
    }

    #[test]
    fn no_selector_takes_the_first() {
        assert_eq!(select(None, &[TINY, LOGI]).unwrap(), 0);
    }

    #[test]
    fn each_form_selects() {
        let cams = [LOGI, TINY];
        assert_eq!(select(Some(&parse("1")), &cams).unwrap(), 1);
        assert_eq!(select(Some(&parse("tiny 2")), &cams).unwrap(), 1);
        assert_eq!(select(Some(&parse("BRIO")), &cams).unwrap(), 0);
        assert_eq!(select(Some(&parse("3564:fef9")), &cams).unwrap(), 1);
        assert_eq!(select(Some(&parse("0x00110000")), &cams).unwrap(), 0);
    }

    #[test]
    fn nothing_connected_is_no_camera() {
        let err = select(None, &[]).unwrap_err();
        assert_eq!(exit_for(&err), Exit::NoCamera);
        assert_eq!(err.to_string(), "no UVC cameras found");
    }

    #[test]
    fn no_match_lists_the_cameras() {
        let err = select(Some(&parse("2")), &[TINY]).unwrap_err();
        assert_eq!(exit_for(&err), Exit::NoCamera);
        assert!(err.to_string().contains("0: OBSBOT Tiny 2 Lite"), "{err}");
        let err = select(Some(&parse("brio")), &[TINY]).unwrap_err();
        assert_eq!(exit_for(&err), Exit::NoCamera);
        assert!(
            err.to_string().starts_with("no camera matches brio"),
            "{err}"
        );
    }

    #[test]
    fn several_matches_ask_for_more() {
        let err = select(Some(&parse("3564:fef9")), &[TINY, TINY_TOO]).unwrap_err();
        assert_eq!(exit_for(&err), Exit::NoCamera);
        let text = err.to_string();
        assert!(text.contains("matches 2 cameras"), "{text}");
        assert!(text.contains("location 0x00130000"), "{text}");
        // The location tells them apart.
        assert_eq!(
            select(Some(&parse("0x130000")), &[TINY, TINY_TOO]).unwrap(),
            1
        );
    }

    const BRIO: Candidate<'static> = LOGI;
    const BRIO_4K: Candidate<'static> = Candidate {
        name: "Logitech BRIO 4K",
        identity: UsbIdentity {
            location: 0x0014_0000,
            vendor_id: 0x046d,
            product_id: 0x0946,
        },
    };

    #[test]
    fn a_whole_name_wins_over_a_longer_name_containing_it() {
        for cams in [[BRIO, BRIO_4K], [BRIO_4K, BRIO]] {
            let want = cams.iter().position(|c| c.name == "Logitech BRIO");
            assert_eq!(
                select(Some(&parse("logitech brio")), &cams).ok(),
                want,
                "{cams:?}"
            );
            assert_eq!(
                select(Some(&parse("Logitech BRIO 4K")), &cams).ok(),
                cams.iter().position(|c| c.name == "Logitech BRIO 4K")
            );
        }
        // Part of a name that both share still asks for more.
        let err = select(Some(&parse("brio")), &[BRIO, BRIO_4K]).unwrap_err();
        assert_eq!(exit_for(&err), Exit::NoCamera);
        let text = err.to_string();
        assert!(text.contains("brio matches 2 cameras"), "{text}");
        assert!(text.contains("0: Logitech BRIO ("), "{text}");
        assert!(text.contains("1: Logitech BRIO 4K ("), "{text}");
    }

    #[test]
    fn two_cameras_with_the_same_whole_name_are_ambiguous() {
        let err = select(Some(&parse("obsbot tiny 2 lite")), &[TINY, LOGI, TINY_TOO]).unwrap_err();
        assert_eq!(exit_for(&err), Exit::NoCamera);
        let text = err.to_string();
        assert!(text.contains("matches 2 cameras"), "{text}");
        assert!(text.contains("0: OBSBOT Tiny 2 Lite"), "{text}");
        assert!(text.contains("2: OBSBOT Tiny 2 Lite"), "{text}");
        assert!(!text.contains("Logitech"), "{text}");
    }

    #[test]
    fn a_missing_index_says_digits_are_an_index() {
        let err = select(Some(&parse("2")), &[TINY]).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("no camera 2 (digits pick a camera by index); the cameras are:"),
            "{err}"
        );
    }

    #[test]
    fn list_lines_show_every_selector_form() {
        assert_eq!(
            describe(0, &TINY),
            "0: OBSBOT Tiny 2 Lite (3564:fef9, location 0x00122400)"
        );
    }
}
