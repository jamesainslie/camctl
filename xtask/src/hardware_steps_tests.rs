use std::collections::BTreeSet;

use super::*;
use crate::hardware::Probe;

/// Every app item of the hardware check list, by section and number.
/// `docs 1` is a CLI check (tier 1), so it is not here. `cli 5` (sleep
/// then wake) is the one CLI item here: a Tiny 2 Lite in its own sleep
/// ignores camctl until an app opens its video, which needs a tester.
const APP_ITEMS: &[(&str, usize)] = &[
    ("app-preview", 8),
    ("ux", 7),
    ("shell-fixes", 6),
    ("capture-fixes", 3),
    ("preview-fixes", 7),
    ("app-final", 5),
    ("capture-final", 1),
];

#[test]
fn every_app_item_of_the_check_list_is_covered() {
    let mut want: BTreeSet<String> = APP_ITEMS
        .iter()
        .flat_map(|&(section, n)| (1..=n).map(move |i| format!("{section} {i}")))
        .collect();
    want.extend(["docs 2", "docs 3", "cli 5"].map(str::to_owned));
    let got: BTreeSet<String> = STEPS
        .iter()
        .flat_map(|s| s.covers.iter().map(|&c| c.to_owned()))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn step_and_group_ids_are_unique() {
    let steps: BTreeSet<&str> = STEPS.iter().map(|s| s.id).collect();
    assert_eq!(steps.len(), STEPS.len());
    let groups: BTreeSet<&str> = GROUPS.iter().map(|g| g.id).collect();
    assert_eq!(groups.len(), GROUPS.len());
}

#[test]
fn every_step_is_in_a_group_and_every_group_has_steps() {
    for step in STEPS {
        assert!(
            GROUPS.iter().any(|g| g.id == step.group),
            "{} is in no group",
            step.id
        );
    }
    for group in GROUPS {
        assert!(
            STEPS.iter().any(|s| s.group == group.id),
            "{} has no steps",
            group.id
        );
    }
}

#[test]
fn the_table_lists_steps_in_the_order_they_run() {
    let order: Vec<usize> = STEPS
        .iter()
        .map(|s| GROUPS.iter().position(|g| g.id == s.group).unwrap())
        .collect();
    assert!(order.is_sorted(), "{order:?}");
}

#[test]
fn camera_permission_is_reset_last() {
    assert_eq!(GROUPS.last().unwrap().id, "permission");
}

#[test]
fn physical_setups_each_have_their_own_group() {
    for (word, group) in [
        ("nplug", "unplug"),
        ("VoiceOver", "voiceover"),
        ("tccutil", "permission"),
        ("Privacy & Security", "permission"),
    ] {
        for step in STEPS {
            let text = format!("{} {}", step.setup.unwrap_or_default(), step.action);
            if text.contains(word) {
                assert_eq!(step.group, group, "{} mentions {word}", step.id);
            }
        }
    }
}

#[test]
fn every_step_says_what_to_do_and_expect() {
    for step in STEPS {
        assert!(!step.title.is_empty(), "{}", step.id);
        assert!(!step.action.is_empty(), "{}", step.id);
        assert!(!step.expect.is_empty(), "{}", step.id);
        assert!(!step.covers.is_empty(), "{}", step.id);
    }
}

#[test]
fn the_text_has_no_em_dashes() {
    let texts = STEPS
        .iter()
        .flat_map(|s| [s.title, s.action, s.expect, s.setup.unwrap_or_default()])
        .chain(GROUPS.iter().flat_map(|g| [g.title, g.needs]));
    for text in texts {
        assert!(!text.contains('\u{2014}'), "{text}");
    }
}

/// Every `.rs` file under `dir`, read.
fn sources(dir: &std::path::Path, into: &mut String) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push_str(&std::fs::read_to_string(&path).unwrap());
        }
    }
}

#[test]
fn log_patterns_are_lines_the_app_writes() {
    let mut app = String::new();
    sources(&crate::root().join("crates/app/src"), &mut app);
    let patterns = STEPS.iter().flat_map(|s| s.probes).flat_map(|p| match *p {
        Probe::Log(p) | Probe::NoLog(p) => vec![p],
        Probe::LogGap { from, to, .. } => vec![from, to],
        _ => vec![],
    });
    for pattern in patterns {
        for alternative in pattern.split('|') {
            for literal in alternative.split('*').filter(|l| !l.is_empty()) {
                assert!(
                    app.contains(literal),
                    "`{literal}` (from `{pattern}`) is not in crates/app/src"
                );
            }
        }
    }
}

#[test]
fn the_app_logs_where_the_runner_reads() {
    let events = std::fs::read_to_string(crate::root().join("crates/app/src/events.rs")).unwrap();
    assert!(events.contains("Library/Logs/camctl"));
    assert!(events.contains("\"camctl.log\""));
    assert!(events.contains(r#"format!("{} {message}\n", now())"#));
}

fn at(right: f64, up: f64, zoom: f64) -> Pose {
    Pose {
        right: Some(right),
        up: Some(up),
        zoom: Some(zoom),
    }
}

#[test]
fn home_is_centre_and_zoomed_out() {
    assert!(at_home(&at(0.0, 1.0, 0.0)));
    assert!(at_home(&at(-2.0, 2.0, 2.0)));
    assert!(!at_home(&at(10.0, 0.0, 0.0)));
    assert!(!at_home(&at(0.0, 0.0, 30.0)));
    assert!(!at_home(&Pose {
        zoom: None,
        ..at(0.0, 0.0, 0.0)
    }));
}

#[test]
fn the_floor_pose_is_far_down() {
    assert!(above_floor(&at(0.0, 5.0, 0.0)));
    assert!(above_floor(&at(0.0, -30.0, 0.0)));
    assert!(!above_floor(&at(0.0, -84.0, 0.0)));
    assert!(!above_floor(&Pose {
        up: None,
        ..at(0.0, 0.0, 0.0)
    }));
}
