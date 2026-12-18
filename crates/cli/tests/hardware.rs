//! Tier 1 of the hardware checks: the camctl binary against a real OBSBOT
//! Tiny 2 Lite, checking what a shell can observe through camctl and USB.
//!
//! Every camera test is ignored by default. Run them with `cargo xtask
//! hardware`, or directly with
//!
//! ```sh
//! cargo test -p camctl-cli --test hardware -- --ignored --test-threads=1
//! ```
//!
//! with camctl.app's preview open, because a sleeping Tiny 2 Lite ignores
//! pan and tilt until an app opens its video. `CAMCTL_HW_CAMERA` names
//! another camera, as `-c` takes it; by default the suite drives the first
//! camera whose USB IDs are 3564:fef9. Each test puts the camera back as it
//! found it, even when it fails, and fails if the camera does not end up
//! pointing and zoomed as it was. Lines starting `hw-note:` and `hw-skip:`
//! in a test's output say what it saw and what did not apply (run with
//! `--show-output` to see them for passing tests).
//!
//! The tests share one camera, so they must run one at a time. Before a
//! test changes anything it writes the camera's starting state to
//! `CAMCTL_HW_SNAPSHOT` (by default `hardware-snapshot.json` in Cargo's
//! `target/tmp`), and deletes it once the camera is back. A run killed
//! before then (Ctrl-C skips every `Drop`) leaves the snapshot: the next
//! test replays it first, and `restore_from_snapshot` replays it alone,
//! as `cargo xtask hardware` does after an interrupted run.
//!
//! The ordinary tests here check the helpers, which need no camera, and
//! the two behaviours that need none either: `list` with no camera, and
//! `dump-descriptor` refusing a terminal.

mod hw;

use std::time::Duration;

use camctl_uvc::Control;

use hw::explain;
use hw::json::{self, Aim};
use hw::pick::{self, Form, TINY_2_LITE};
use hw::restore;
use hw::rig::{self, NEAR, Rig, fail, note, skip};

/// The Tiny 2 Lite's configuration descriptor, as camctl's parser tests
/// read it.
const FIXTURE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../uvc/tests/fixtures/obsbot-tiny-2-lite-config.bin"
));

fn is_tiny(rig: &Rig) -> bool {
    (rig.camera.vendor_id, rig.camera.product_id) == TINY_2_LITE
}

fn aim(right: f64, up: f64) -> Aim {
    Aim {
        right: Some(right),
        up: Some(up),
        zoom: None,
    }
}

/// A number as camctl takes it on the command line.
fn arg(v: f64) -> String {
    format!("{v}")
}

// ---------------------------------------------------------------------
// No camera needed.
// ---------------------------------------------------------------------

#[test]
fn list_prints_one_line_per_camera_and_exits_0_even_with_none() {
    let json = rig::run(&["--json", "list"]);
    json.expect_code(0);
    let cameras = json::parse_list(&json.text()).unwrap();
    let text = rig::run(&["list"]);
    text.expect_code(0);
    assert_eq!(
        text.text().lines().count(),
        cameras.len(),
        "{}",
        text.describe()
    );
    if cameras.is_empty() {
        assert_eq!(text.text(), "", "{}", text.describe());
        text.expect_stderr("no UVC cameras found");
    }
}

#[test]
fn dump_descriptor_to_a_terminal_exits_2_before_looking_for_a_camera() {
    let run = rig::run_on_terminal(&["dump-descriptor"]);
    run.expect_code(2)
        .expect_stderr("redirect it to a file")
        .expect_no_stdout();
}

// ---------------------------------------------------------------------
// Listing and choosing the camera.
// ---------------------------------------------------------------------

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn list_prints_the_documented_json_and_text_for_the_camera() {
    // Rig::new has parsed `--json list` against the documented shape.
    let rig = Rig::new();
    let c = &rig.camera;
    let text = rig::run(&["list"]);
    text.expect_code(0);
    let line = format!(
        "{}: {} ({}, location {})",
        c.index,
        c.name,
        c.ids(),
        c.location_text()
    );
    assert!(
        text.text().lines().any(|l| l == line),
        "{line:?} is not in {}",
        text.describe()
    );
    assert_eq!(text.text().lines().count(), rig.cameras.len());
}

/// Read-only commands whose output tells one camera from another, in
/// the order they are tried: what a selector picked is checked by them.
const PROBES: [&[&str]; 2] = [&["--json", "formats"], &["dump-descriptor"]];

/// `camctl -c LOCATION PROBE`'s output, `None` when it fails.
fn probe_output(camera: &json::Listed, probe: &[&str]) -> Option<Vec<u8>> {
    let mut args = vec!["-c".to_owned(), camera.location_text()];
    args.extend(probe.iter().map(|a| (*a).to_owned()));
    let run = rig::run(&args);
    (run.code == Some(0)).then_some(run.stdout)
}

/// The first of [`PROBES`] whose output for `cameras[me]` no other camera
/// gives, if any: cameras of one model may give identical outputs to
/// all of them, and then no output shows which camera a selector picked.
fn telling_probe(cameras: &[json::Listed], me: usize) -> Option<&'static [&'static str]> {
    PROBES.into_iter().find(|probe| {
        let outputs: Vec<_> = cameras.iter().map(|c| probe_output(c, probe)).collect();
        outputs.get(me).is_some_and(Option::is_some) && pick::stands_out(&outputs, me)
    })
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn every_selector_form_picks_the_camera() {
    let rig = Rig::new();
    let me = rig.cameras.iter().position(|c| c == &rig.camera).unwrap();
    let probe = telling_probe(&rig.cameras, me).map(|p| (p, probe_output(&rig.camera, p)));
    if probe.is_none() {
        skip(&format!(
            "another connected camera gives the same {} as {}, so which camera -c picks cannot be told",
            PROBES.map(|p| p.join(" ")).join(" and "),
            rig.camera.name
        ));
    }
    for form in Form::ALL {
        let selector = match pick::selector(form, &rig.camera, &rig.cameras) {
            Ok(selector) => selector,
            Err(why) => {
                skip(&format!("-c by {form:?}: {why}"));
                continue;
            }
        };
        // Before the command and, as -c is global, after it.
        if let Some((probe, want)) = &probe {
            let mut args = vec!["-c", selector.as_str()];
            args.extend(probe.iter());
            let before = rig::run(&args);
            assert_eq!(
                &Some(before.expect_code(0).stdout.clone()),
                want,
                "-c {selector} picked another camera"
            );
        }
        rig::run(&["get", "zoom", "-c", &selector]).expect_code(0);
        rig::run(&["-c", &selector, "list"]).expect_code(0);
        note(&format!(
            "-c by {form:?}: -c {selector} picks {}",
            rig.camera.name
        ));
    }
    rig::run(&["-c", "no-such-camera-at-all", "get", "zoom"])
        .expect_code(3)
        .expect_stderr("no camera matches no-such-camera-at-all")
        .expect_stderr(&rig.camera.name);
    let past_the_end = rig.cameras.len().to_string();
    rig::run(&["-c", &past_the_end, "get", "zoom"]).expect_code(3);
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn a_name_that_is_part_of_another_picks_its_own_camera() {
    let rig = Rig::new();
    let Some((short, long)) = pick::overlapping_names(&rig.cameras) else {
        skip("no two connected cameras have overlapping names");
        return;
    };
    let Some(probe) = telling_probe(&[short.clone(), long.clone()], 0) else {
        skip(&format!(
            "{} and {} give the same {}, so which one -c picks cannot be told",
            short.name,
            long.name,
            PROBES.map(|p| p.join(" ")).join(" and ")
        ));
        return;
    };
    let by_location = probe_output(short, probe);
    let mut args = vec!["-c", short.name.as_str()];
    args.extend(probe);
    let by_name = rig::run(&args);
    assert_eq!(
        Some(by_name.expect_code(0).stdout.clone()),
        by_location,
        "-c {:?} did not pick {} over {}",
        short.name,
        short.name,
        long.name
    );
}

// ---------------------------------------------------------------------
// JSON shapes.
// ---------------------------------------------------------------------

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn controls_formats_get_and_point_print_the_documented_json() {
    let rig = Rig::new();
    let rows = json::parse_controls(&rig.ok(&["--json", "controls"])).unwrap();
    for key in ["zoom", "pan-tilt"] {
        assert!(rows.iter().any(|r| r.key == key), "controls lacks {key}");
    }
    let mut keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), rows.len(), "a control is listed twice");
    let text = rig.ok(&["controls"]);
    assert_eq!(text.lines().count(), rows.len(), "{text}");

    let formats = json::parse_formats(&rig.ok(&["--json", "formats"])).unwrap();
    assert!(!formats.is_empty(), "no formats");
    for f in &formats {
        assert!(f.width > 0 && f.height > 0 && !f.fps.is_empty(), "{f:?}");
    }
    assert_eq!(rig.ok(&["formats"]).lines().count(), formats.len());

    for key in ["zoom", "pan-tilt"] {
        let row = rig.get(key);
        assert_eq!(row.key, key);
        assert_eq!(row.error, None, "{row:?}");
        assert!(row.min.is_some() && row.max.is_some(), "{row:?}");
        let text = rig.ok(&["get", key]);
        assert_eq!(row.value.as_deref(), Some(text.trim()), "{row:?}");
    }

    let json = json::parse_aim_json(&rig.ok(&["--json", "point"])).unwrap();
    assert!(
        json.right.is_some() && json.up.is_some() && json.zoom.is_some(),
        "{json:?}"
    );
    let text = json::parse_aim_text(&rig.ok(&["point"])).unwrap();
    assert!(
        rig::same_aim(&json, &text, rig::STILL),
        "{json:?} then {text:?}"
    );
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn set_and_point_print_the_documented_json() {
    let rig = Rig::new();
    let (min, max) = rig.range("zoom");
    let zoom = 40.clamp(min, max);
    let row = json::parse_control(&rig.ok(&["--json", "set", "zoom", &zoom.to_string()])).unwrap();
    assert_eq!(row.key, "zoom");
    assert_eq!(row.error, None, "{row:?}");
    // The value read back is where the lens is, which may still be on its
    // way.
    let back: i64 = row.value.as_deref().unwrap().parse().unwrap();
    assert!((min..=max).contains(&back), "{row:?}");
    rig.zoom_at(zoom);

    let sent = json::parse_aim_json(&rig.ok(&["--json", "point", "10", "5"])).unwrap();
    assert_eq!((sent.right, sent.up), (Some(10.0), Some(5.0)), "{sent:?}");
    assert!(sent.zoom.is_some(), "{sent:?}");
    rig.aim_at(aim(10.0, 5.0));
}

// ---------------------------------------------------------------------
// Reading and writing controls.
// ---------------------------------------------------------------------

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn get_then_set_round_trips_every_readable_writable_control() {
    let rig = Rig::new();
    let before = rig.aim();
    let mut written = Vec::new();
    let shown = pick::shown(&rig.selector);
    let values = restore::readable(&rig.controls());
    for (key, _) in &values {
        let key = key.clone();
        let text = rig.ok(&["get", &key]).trim().to_owned();
        let run = rig.camctl(&["set", &key, &text]);
        match run.code {
            Some(0) => {
                let back = json::parse_set_text(&run.text(), &key).unwrap();
                if key == "pan-tilt" {
                    let (a, b) = (
                        json::parse_pan_tilt(&text).unwrap(),
                        json::parse_pan_tilt(&back).unwrap(),
                    );
                    assert!(
                        (a.0 - b.0).abs() <= NEAR && (a.1 - b.1).abs() <= NEAR,
                        "pan-tilt {text} read back as {back}"
                    );
                } else if restore::held(&key, &values) {
                    // Its automatic mode may have moved it since.
                    if back != text {
                        note(&format!(
                            "{key} {text} read back as {back} under its automatic mode"
                        ));
                    }
                } else {
                    assert_eq!(back, text, "{key} read back differently");
                }
                written.push(key);
            }
            Some(4) => {
                // Read-only, or held by an automatic mode: the camera
                // stalls the write, and camctl says so in one of its forms.
                let control = Control::from_key(&key).unwrap();
                let forms = [Some(true), Some(false), None]
                    .map(|bit| explain::refused_write(control, bit, Some(&shown)));
                assert!(
                    forms.iter().any(|f| run.stderr.contains(f.as_str())),
                    "{key} was refused without an explanation: {}",
                    run.describe()
                );
                note(&format!("{key} {text} refused: {}", run.stderr.trim()));
            }
            _ => fail(&format!("set {key} to its own value: {}", run.describe())),
        }
    }
    for key in ["zoom", "pan-tilt"] {
        assert!(written.iter().any(|k| k == key), "{key} was not written");
    }
    note(&format!("round-tripped {}", written.join(", ")));
    rig.assert_still(&before, "setting every control to its own value");
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn set_pan_tilt_takes_what_get_pan_tilt_prints_without_moving() {
    let rig = Rig::new();
    let before = rig.aim();
    // camctl set pan-tilt "$(camctl get pan-tilt)"
    let printed = rig.ok(&["get", "pan-tilt"]);
    rig.ok(&["set", "pan-tilt", printed.trim()]);
    rig.assert_still(&before, "set pan-tilt with what get pan-tilt printed");
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn an_out_of_range_value_is_refused_naming_the_range_with_exit_4() {
    let rig = Rig::new();
    let before = rig.aim();
    let zoom = rig.get("zoom");
    let (min, max) = (zoom.min.unwrap(), zoom.max.unwrap());
    rig.camctl(&["set", "zoom", "9999"])
        .expect_code(4)
        .expect_stderr(&format!(
            "zoom: 9999 is outside the camera's range {min}..{max}"
        ));
    rig.camctl(&["set", "pan-tilt", "999,0"])
        .expect_code(4)
        .expect_stderr("pan-tilt: pan 999 is outside the camera's range");
    rig.camctl(&["set", "pan-tilt", "0,999"])
        .expect_code(4)
        .expect_stderr("pan-tilt: tilt 999 is outside the camera's range");
    rig.camctl(&["point", "999", "0"])
        .expect_code(4)
        .expect_stderr("point: right 999 is outside the camera's range");
    rig.camctl(&["point", "0", "-999"])
        .expect_code(4)
        .expect_stderr("point: up -999 is outside the camera's range");
    rig.assert_still(&before, "an out-of-range value");
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn set_by_changes_zoom_both_ways_and_stops_at_the_ends() {
    let rig = Rig::new();
    let (min, max) = rig.range("zoom");
    assert!(
        max - min >= 20,
        "zoom range {min}..{max} is too small to test"
    );
    let start = min + 10;
    rig.ok(&["set", "zoom", &start.to_string()]);
    rig.zoom_at(start);
    for (by, want) in [("3", start + 3), ("-5", start - 2), ("+2", start)] {
        rig.ok(&["set", "zoom", "--by", by]);
        rig.zoom_at(want);
    }
    // At the ends, a change past them stops there.
    rig.ok(&["set", "zoom", &(max - 2).to_string()]);
    rig.zoom_at(max - 2);
    rig.ok(&["set", "zoom", "--by", "10"]);
    rig.zoom_at(max);
    rig.ok(&["set", "zoom", &(min + 2).to_string()]);
    rig.zoom_at(min + 2);
    rig.ok(&["set", "zoom", "--by", "-10"]);
    rig.zoom_at(min);
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn a_leading_plus_is_refused_with_the_by_hint() {
    let rig = Rig::new();
    let before = rig.aim();
    rig.camctl(&["set", "zoom", "+3"])
        .expect_code(2)
        .expect_stderr("run `camctl set zoom --by 3`");
    rig.camctl(&["set", "pan-tilt", "+5,0"])
        .expect_code(2)
        .expect_stderr("run `camctl point --by RIGHT UP`");
    rig.camctl(&["point", "+5", "0"])
        .expect_code(2)
        .expect_stderr("run `camctl point --by RIGHT UP`");
    rig.camctl(&["set", "pan-tilt", "--by", "5"])
        .expect_code(2)
        .expect_stderr("camctl point --by");
    rig.assert_still(&before, "a value with a leading +");
}

// ---------------------------------------------------------------------
// Pointing.
// ---------------------------------------------------------------------

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn point_given_what_point_printed_does_not_move_the_camera() {
    let rig = Rig::new();
    let before = rig.aim();
    let printed = json::parse_aim_text(&rig.ok(&["point"])).unwrap();
    let (right, up) = (printed.right.unwrap(), printed.up.unwrap());
    rig.ok(&["point", &arg(right), &arg(up)]);
    rig.assert_still(&before, &format!("point {right} {up}"));
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn point_20_0_turns_right_where_the_camera_counts_pan_left() {
    let rig = Rig::new();
    rig.ok(&["point", "20", "0"]);
    let at = rig.aim_at(aim(20.0, 0.0));
    let (pan, tilt, _) = rig.read_pose().unwrap();
    assert!(tilt.abs() <= NEAR, "tilt {tilt}");
    if is_tiny(&rig) {
        // The Tiny 2 Lite counts positive pan as left, so right 20 is its
        // own pan -20.
        assert!(
            (pan + 20.0).abs() <= NEAR,
            "point right 20 is pan {pan} ({at:?})"
        );
    } else {
        note(&format!("right 20 is this camera's own pan {pan}"));
    }
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn point_by_turns_from_where_the_camera_points() {
    let rig = Rig::new();
    rig.ok(&["point", "0", "0"]);
    // Each --by turns from where the camera settled, which may be a
    // degree off the aim it was sent, so each target is the settled
    // aim plus the turn.
    let mut at = rig.aim_at(aim(0.0, 0.0));
    for (by, (right, up)) in [(["5", "-3"], (5.0, -3.0)), (["-5", "+3"], (-5.0, 3.0))] {
        rig.ok(&["point", "--by", by[0], by[1]]);
        let (from_right, from_up) = (at.right.unwrap(), at.up.unwrap());
        at = rig.aim_at(aim(from_right + right, from_up + up));
    }
}

// ---------------------------------------------------------------------
// Relative moves and --for.
// ---------------------------------------------------------------------

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn pan_tilt_move_for_stops_by_itself() {
    let rig = Rig::new();
    let start = rig.base_pose();
    let from = rig.pose();
    let run = rig.camctl(&["set", "pan-tilt-move", "1,5,0,0", "--for", "500ms"]);
    run.expect_code(0);
    assert!(
        run.elapsed >= Duration::from_millis(500),
        "{}",
        run.describe()
    );
    let end = rig.assert_stopped("pan-tilt-move --for 500ms", &run, from);
    assert!(
        !rig::same_aim(&start, &end, rig::STILL),
        "the camera never moved: {end:?}"
    );
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn zoom_move_for_stops_by_itself() {
    let rig = Rig::new();
    let start = rig.base_pose();
    let from = rig.pose();
    let run = rig.camctl(&["set", "zoom-move", "1,3", "--for", "500ms"]);
    run.expect_code(0);
    assert!(
        run.elapsed >= Duration::from_millis(500),
        "{}",
        run.describe()
    );
    let end = rig.assert_stopped("zoom-move --for 500ms", &run, from);
    if rig::same_aim(&start, &end, rig::STILL) {
        note("zoom-move 1,3 for 500ms did not change the zoom by a whole unit");
    }
}

/// A relative move: its control, value and duration, the axis it should
/// change, and the sign of that change.
type Move = (
    &'static str,
    &'static str,
    &'static str,
    fn(&Aim) -> Option<f64>,
    f64,
);

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn relative_moves_follow_the_uvc_direction_conventions() {
    let rig = Rig::new();
    rig.base_pose();
    // UVC: pan 1 turns clockwise seen from above (right), tilt 1 points
    // up, zoom 1 goes toward telephoto.
    let moves: [Move; 6] = [
        ("pan-tilt-move", "1,5,0,0", "500ms", |a| a.right, 1.0),
        ("pan-tilt-move", "-1,5,0,0", "500ms", |a| a.right, -1.0),
        ("pan-tilt-move", "0,1,1,5", "600ms", |a| a.up, 1.0),
        ("pan-tilt-move", "0,1,-1,5", "600ms", |a| a.up, -1.0),
        ("zoom-move", "1,3", "1s", |a| a.zoom, 1.0),
        ("zoom-move", "-1,3", "1s", |a| a.zoom, -1.0),
    ];
    let mut wrong = Vec::new();
    for (key, value, time, axis, sign) in moves {
        let from = rig.aim();
        rig.camctl(&["set", key, value, "--for", time])
            .expect_code(0);
        let to = rig.aim();
        let change = axis(&to).unwrap() - axis(&from).unwrap();
        note(&format!("{key} {value} for {time}: changed by {change}"));
        if change * sign < 1.0 {
            wrong.push(format!(
                "{key} {value}: changed by {change}, expected {sign:+}"
            ));
        }
    }
    assert!(wrong.is_empty(), "against the UVC conventions: {wrong:#?}");
}

/// How long a started move may take to show: camctl's start-up and the
/// first reads, on a loaded machine.
const SEEN_TO_MOVE: Duration = Duration::from_secs(10);

/// Start a timed move, wait for it to show, send `signals`, and check
/// camctl stops the camera and exits `code` saying `words`.
fn signalled_move(
    args: &[&str],
    signals: &[libc::c_int],
    code: i32,
    words: &str,
    longest: Duration,
) {
    let rig = Rig::new();
    let start = rig.base_pose();
    let from = rig.pose();
    let mut running = rig.spawn(args, false);
    // Once the camera moves, camctl is catching signals and waiting. A
    // signal sent before then could find camctl without its handler,
    // killing it with the camera left moving, so none is sent.
    if !rig.moved_from(&start, SEEN_TO_MOVE) {
        fail(&format!(
            "{} showed no movement within {} s, so no signal was sent",
            args.join(" "),
            SEEN_TO_MOVE.as_secs()
        ));
    }
    // Back to back, as a quick double Ctrl-C sends them. A later one may
    // find camctl already gone.
    for (n, &signal) in signals.iter().enumerate() {
        if !running.signal(signal) {
            note(&format!(
                "signal {} of {}: camctl had already exited",
                n + 1,
                signals.len()
            ));
        }
    }
    let run = running
        .finish(Duration::from_secs(10))
        .unwrap_or_else(|e| fail(&e));
    run.expect_code(code).expect_stderr(words);
    assert!(
        run.elapsed < longest,
        "the move was not cut short: {}",
        run.describe()
    );
    rig.assert_stopped(&args.join(" "), &run, from);
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn sigint_during_a_timed_move_stops_it_and_exits_130() {
    signalled_move(
        &["set", "pan-tilt-move", "1,2,0,0", "--for", "5s"],
        &[libc::SIGINT],
        130,
        "interrupted; pan-tilt-move stopped",
        Duration::from_millis(4500),
    );
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn a_quick_double_sigint_still_stops_the_move_and_exits_130() {
    signalled_move(
        &["set", "pan-tilt-move", "-1,2,0,0", "--for", "5s"],
        &[libc::SIGINT, libc::SIGINT],
        130,
        "interrupted; pan-tilt-move stopped",
        Duration::from_millis(4500),
    );
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn sigterm_during_a_timed_move_stops_it_and_exits_143() {
    signalled_move(
        &["set", "zoom-move", "1,3", "--for", "10s"],
        &[libc::SIGTERM],
        143,
        "terminated; zoom-move stopped",
        Duration::from_secs(9),
    );
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn sighup_during_a_timed_move_stops_it_and_exits_129() {
    signalled_move(
        &["set", "pan-tilt-move", "0,1,1,2", "--for", "5s"],
        &[libc::SIGHUP],
        129,
        "hung up; pan-tilt-move stopped",
        Duration::from_millis(4500),
    );
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn an_ignored_sigint_lets_the_timed_move_run_to_its_end_and_stop() {
    let rig = Rig::new();
    let start = rig.base_pose();
    let from = rig.pose();
    // As after `trap '' INT` in the shell.
    let mut running = rig.spawn(&["set", "zoom-move", "1,3", "--for", "2s"], true);
    // Once the zoom moves, camctl has set up its signal handling, so the
    // SIGINT below tests whether it kept the ignored disposition.
    assert!(
        rig.moved_from(&start, SEEN_TO_MOVE),
        "zoom-move 1,3 --for 2s did not move the zoom"
    );
    assert!(
        running.signal(libc::SIGINT),
        "camctl exited before the SIGINT"
    );
    let run = running.finish(Duration::from_secs(10)).unwrap();
    run.expect_code(0);
    assert!(
        run.elapsed >= Duration::from_secs(2),
        "cut short: {}",
        run.describe()
    );
    rig.assert_stopped("zoom-move 1,3 --for 2s with SIGINT ignored", &run, from);
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn a_for_longer_than_an_hour_is_refused_with_exit_2_before_anything_moves() {
    let rig = Rig::new();
    let before = rig.aim();
    for time in ["61m", "3601s", "9300000000000000000s"] {
        rig.camctl(&["set", "pan-tilt-move", "1,5,0,0", "--for", time])
            .expect_code(2)
            .expect_stderr("longer than an hour");
    }
    rig.camctl(&["set", "zoom-move", "1,3", "--for", "2h"])
        .expect_code(2);
    rig.assert_still(&before, "a --for longer than an hour");
}

// ---------------------------------------------------------------------
// The stall hint.
// ---------------------------------------------------------------------

/// Which form of the refused-write message `stderr` holds, for `focus`
/// with camctl given `-c camera`.
fn refusal_form(stderr: &str, camera: &str) -> Option<&'static str> {
    [
        (Some(true), "the hint, from the disabled-by-auto bit"),
        (None, "the hint, without the bit"),
        (Some(false), "the plain refusal"),
    ]
    .into_iter()
    .find(|(bit, _)| {
        stderr.contains(&explain::refused_write(
            Control::FocusAbsolute,
            *bit,
            Some(camera),
        ))
    })
    .map(|(_, form)| form)
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn focus_held_by_focus_auto_is_refused_with_the_release_hint() {
    let rig = Rig::new();
    let rows = rig.controls();
    if !["focus", "focus-auto"]
        .iter()
        .all(|k| rows.iter().any(|r| r.key == *k))
    {
        skip("this camera lacks focus or focus-auto, so it has no stall hint to show");
        return;
    }
    rig.ok(&["set", "focus-auto", "on"]);
    let (min, max) = rig.range("focus");
    let focus = 100.clamp(min, max).to_string();
    let run = rig.camctl(&["set", "focus", &focus]);
    if run.code == Some(0) {
        fail(&format!(
            "the camera took focus {focus} with focus-auto on, so it never stalled: {}",
            run.describe()
        ));
    }
    run.expect_code(4);
    let Some(form) = refusal_form(&run.stderr, &pick::shown(&rig.selector)) else {
        fail(&format!(
            "the refusal is in no form camctl writes: {}",
            run.describe()
        ));
    };
    note(&format!("set focus {focus} with focus-auto on: {form}"));

    // A name with a space is quoted in the suggested command.
    let name = &rig.camera.name;
    if !name.contains(' ') || pick::resolve(name, &rig.cameras).ok() != Some(&rig.camera) {
        skip(
            "the camera's name has no space or picks another camera, so the quoted -c is not shown",
        );
        return;
    }
    let run = rig::run(&["-c", name.as_str(), "set", "focus", &focus]);
    run.expect_code(4);
    match refusal_form(&run.stderr, name) {
        None => fail(&format!(
            "the refusal is in no form camctl writes: {}",
            run.describe()
        )),
        Some(form) if form.starts_with("the hint") => {
            run.expect_stderr(&format!("-c '{name}' set focus-auto off"));
        }
        Some(_) => {
            skip("the camera gave the plain refusal, which suggests no command to quote -c in");
        }
    }
}

// ---------------------------------------------------------------------
// The descriptor.
// ---------------------------------------------------------------------

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn dump_descriptor_matches_the_tiny_2_lite_fixture() {
    let rig = Rig::new();
    let run = rig.camctl(&["dump-descriptor"]);
    run.expect_code(0);
    if !is_tiny(&rig) {
        skip("the fixture is a Tiny 2 Lite's; this camera is another");
        return;
    }
    if run.stdout != FIXTURE {
        let first = run
            .stdout
            .iter()
            .zip(FIXTURE)
            .position(|(a, b)| a != b)
            .unwrap_or(run.stdout.len().min(FIXTURE.len()));
        fail(&format!(
            "the descriptor ({} bytes) differs from crates/uvc/tests/fixtures/obsbot-tiny-2-lite-config.bin ({} bytes) from byte {first}; new firmware?",
            run.stdout.len(),
            FIXTURE.len()
        ));
    }
}

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn dump_descriptor_to_a_terminal_exits_2_with_the_camera_connected() {
    let rig = Rig::new();
    let run = rig::run_on_terminal(&rig.args(&["dump-descriptor"]));
    run.expect_code(2)
        .expect_stderr("redirect it to a file")
        .expect_no_stdout();
}

// ---------------------------------------------------------------------
// Sleep and wake.
// ---------------------------------------------------------------------

#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn sleep_then_wake_returns_to_the_pose_camctl_app_saved() {
    let rig = Rig::new();
    let identity = rig.camera.identity();
    let saved = || hw::saved::read_defaults().and_then(|d| hw::saved::pose_for(&d, identity));
    let Some(pose) = saved() else {
        skip("camctl.app has saved no pose for this camera; open it in camctl.app first");
        return;
    };
    rig.ok(&["sleep"]);
    rig.aim_until("the sleep tilt", |a| {
        a.up.is_some_and(|up| up <= rig::ASLEEP_BELOW)
    });
    let sent = saved();
    if sent != Some(pose) {
        note(&format!(
            "camctl.app saved {sent:?} while the camera slept, over {pose:?}"
        ));
    }
    rig.ok(&["wake"]);
    let back = hw::settle::until(
        || rig.read_pose(),
        |&(pan, tilt, zoom)| {
            (pan - pose.pan).abs() <= NEAR
                && (tilt - pose.tilt).abs() <= NEAR
                && (zoom - pose.zoom).abs() <= NEAR
        },
        &hw::settle::Policy::position(rig::SETTLE),
        &mut hw::settle::Wall::start(),
    );
    if let Err(e) = back {
        let now = rig.read_aim();
        let asleep = now
            .as_ref()
            .is_ok_and(|a| a.up.is_some_and(|up| up <= -82.0));
        fail(&format!(
            "wake did not return to the saved pose {pose:?} (wake read {sent:?}): {e}{}",
            if asleep {
                "; the camera is in its own sleep, so keep camctl.app's preview open"
            } else {
                ""
            }
        ));
    }
}

// ---------------------------------------------------------------------
// Crash recovery.
// ---------------------------------------------------------------------

/// Put the camera back from the snapshot a killed run left, if there is
/// one. `cargo xtask hardware` runs this alone after the suite is
/// interrupted, because a test binary killed by Ctrl-C runs no `Drop`.
#[test]
#[ignore = "needs an OBSBOT Tiny 2 Lite; run cargo xtask hardware"]
fn restore_from_snapshot() {
    let path = rig::snapshot_path();
    match rig::replay_snapshot() {
        Ok(true) => note(&format!(
            "put the camera back from the snapshot {}",
            path.display()
        )),
        Ok(false) => note(&format!(
            "there is no snapshot at {}, so there was nothing to put back",
            path.display()
        )),
        Err(e) => fail(&e),
    }
}
