use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use camctl_core::pose::Pose;
use camctl_uvc::{Request, RequestCode, TransportError, Value, parse_configuration};
use clap::error::ErrorKind;

use super::*;
use crate::commands::Hold;
use crate::exit::{Exit, Signal, exit_for};

// ---- the command line ----------------------------------------------------

fn parse(args: &[&str]) -> Cli {
    let mut full = vec!["camctl"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full).unwrap_or_else(|e| panic!("{args:?}: {e}"))
}

fn parse_error(args: &[&str]) -> ErrorKind {
    let mut full = vec!["camctl"];
    full.extend_from_slice(args);
    match Cli::try_parse_from(full) {
        Ok(_) => panic!("{args:?} parsed"),
        Err(e) => e.kind(),
    }
}

#[test]
fn the_command_line_definition_is_valid() {
    Cli::command().debug_assert();
}

#[test]
fn negative_values_parse_as_values_not_flags() {
    parse(&["set", "pan-tilt", "-20,5"]);
    parse(&["set", "brightness", "-5"]);
    parse(&["point", "-20", "-5"]);
}

#[test]
fn sleep_and_wake_are_commands() {
    assert!(matches!(
        parse(&["sleep"]).command,
        Command::Camera(CameraCommand::Sleep)
    ));
    assert!(matches!(
        parse(&["-c", "1", "wake"]).command,
        Command::Camera(CameraCommand::Wake)
    ));
}

#[test]
fn the_camera_takes_every_selector_form() {
    assert_eq!(
        parse(&["-c", "1", "controls"]).camera,
        Some(Selector::Index(1))
    );
    assert_eq!(
        parse(&["--camera", "3564:fef9", "controls"]).camera,
        Some(Selector::Ids {
            vendor_id: 0x3564,
            product_id: 0xfef9
        })
    );
    assert_eq!(
        parse(&["controls", "-c", "0x00122400"]).camera,
        Some(Selector::Location(0x0012_2400))
    );
    assert_eq!(
        parse(&["-c", "tiny", "list"]).camera,
        Some(Selector::Name("tiny".to_owned()))
    );
    assert_eq!(parse(&["controls"]).camera, None);
}

#[test]
fn controls_are_parsed_by_key() {
    let Command::Camera(CameraCommand::Get { control }) = parse(&["get", "pan-tilt"]).command
    else {
        panic!("not get");
    };
    assert_eq!(control, Control::PanTiltAbsolute);
    assert_eq!(parse_error(&["get", "pan"]), ErrorKind::InvalidValue);
    assert_eq!(parse_error(&["set", "zooom", "1"]), ErrorKind::InvalidValue);
}

#[test]
fn help_lists_every_control_key() {
    let help = Cli::command()
        .find_subcommand_mut("set")
        .unwrap()
        .render_long_help()
        .to_string();
    for c in Control::ALL {
        assert!(help.contains(c.key()), "{} is not in:\n{help}", c.key());
    }
}

#[test]
fn set_by_takes_signed_changes() {
    for (args, want) in [
        (&["set", "zoom", "--by", "10"][..], "10"),
        (&["set", "zoom", "--by", "-5"], "-5"),
        (&["set", "zoom", "-5", "--by"], "-5"),
    ] {
        let Command::Camera(CameraCommand::Set { value, by, .. }) = parse(args).command else {
            panic!("not set");
        };
        assert!(by, "{args:?}");
        assert_eq!(value, want, "{args:?}");
    }
}

#[test]
fn set_for_takes_a_duration() {
    let Command::Camera(CameraCommand::Set { duration, .. }) =
        parse(&["set", "zoom-move", "1,3", "--for", "300ms"]).command
    else {
        panic!("not set");
    };
    assert_eq!(duration, Some(Duration::from_millis(300)));
    assert_eq!(
        parse_error(&["set", "zoom-move", "1,3", "--for", "300"]),
        ErrorKind::ValueValidation
    );
}

#[test]
fn a_huge_duration_is_refused_before_anything_is_sent() {
    let args = [
        "camctl",
        "set",
        "zoom-move",
        "1,3",
        "--for",
        "9300000000000000000s",
    ];
    let err = Cli::try_parse_from(args).err().expect("parsed");
    assert_eq!(err.kind(), ErrorKind::ValueValidation);
    assert!(err.to_string().contains("longer than an hour"), "{err}");
}

#[test]
fn point_takes_both_angles_or_none() {
    assert!(matches!(
        parse(&["point"]).command,
        Command::Camera(CameraCommand::Point {
            right: None,
            up: None,
            by: false
        })
    ));
    let Command::Camera(CameraCommand::Point { right, up, by }) =
        parse(&["point", "--by", "5", "-2"]).command
    else {
        panic!("not point");
    };
    assert_eq!(
        (right.as_deref(), up.as_deref(), by),
        (Some("5"), Some("-2"), true)
    );
    assert_eq!(
        parse_error(&["point", "5"]),
        ErrorKind::MissingRequiredArgument
    );
    assert_eq!(
        parse_error(&["point", "--by"]),
        ErrorKind::MissingRequiredArgument
    );
}

#[test]
fn json_is_global() {
    assert!(parse(&["--json", "list"]).json);
    assert!(parse(&["get", "zoom", "--json"]).json);
}

#[test]
fn json_is_taken_by_the_commands_that_print_it() {
    for args in [
        &["--json", "list"][..],
        &["--json", "controls"],
        &["--json", "formats"],
        &["--json", "get", "zoom"],
        &["--json", "set", "zoom", "40"],
        &["--json", "set", "zoom", "--by", "-5"],
        &["--json", "point"],
        &["--json", "point", "10", "5"],
        &["home"],
        &["set", "zoom-move", "1,3", "--for", "1s"],
    ] {
        check_json(&parse(args)).unwrap_or_else(|e| panic!("{args:?}: {e:#}"));
    }
}

#[test]
fn json_is_a_usage_error_where_there_is_nothing_to_print() {
    for args in [
        &["--json", "home"][..],
        &["--json", "sleep"],
        &["--json", "wake"],
        &["--json", "set", "zoom-move", "1,3", "--for", "1s"],
        &["--json", "completions", "zsh"],
        &["--json", "dump-descriptor"],
    ] {
        let err = check_json(&parse(args)).expect_err("--json should be refused");
        assert_eq!(exit_for(&err), Exit::Usage, "{args:?}");
        let text = format!("{err:#}");
        assert!(
            text.contains("--json applies only to list, controls, formats, get, set and point"),
            "{args:?}: {text}"
        );
    }
}

#[test]
fn completions_and_dump_descriptor_are_commands() {
    assert!(matches!(
        parse(&["completions", "zsh"]).command,
        Command::Completions { shell: Shell::Zsh }
    ));
    assert!(matches!(
        parse(&["dump-descriptor"]).command,
        Command::DumpDescriptor
    ));
    assert_eq!(
        parse_error(&["completions", "tcsh"]),
        ErrorKind::InvalidValue
    );
}

#[test]
fn help_documents_exit_codes_selection_and_directions() {
    let help = Cli::command().render_long_help().to_string();
    for want in [
        "Exit status:",
        "  3    no camera",
        "3564:fef9",
        "0x00122400",
        "degrees right and up",
        "camera's own",
        "\"vendor_id\"",
        "  set       the `get` object",
        "  point     {\"right\", \"up\", \"zoom\"}",
    ] {
        assert!(help.contains(want), "{want:?} is not in:\n{help}");
    }
    let mut cmd = Cli::command();
    let point = cmd
        .find_subcommand_mut("point")
        .unwrap()
        .render_long_help()
        .to_string();
    assert!(point.contains("right and up"), "{point}");
    assert!(point.contains("camera's own pan"), "{point}");
    let set = cmd
        .find_subcommand_mut("set")
        .unwrap()
        .render_long_help()
        .to_string();
    assert!(set.contains("camera's own numbers"), "{set}");
    assert!(set.contains("keep moving"), "{set}");
}

#[test]
fn completions_cover_commands_and_control_keys() {
    let script = |shell| {
        let mut out = Vec::new();
        completions(shell, &mut out);
        String::from_utf8(out).unwrap()
    };
    for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
        assert!(script(shell).contains("dump-descriptor"), "{shell}");
    }
    // clap_complete's fish script completes commands and options, not
    // positional values.
    for shell in [Shell::Bash, Shell::Zsh] {
        for want in ["pan-tilt-move", "focus-auto"] {
            assert!(script(shell).contains(want), "{shell}: no {want}");
        }
    }
}

#[test]
fn dump_descriptor_refuses_a_terminal() {
    let err = refuse_terminal(true).unwrap_err();
    assert_eq!(exit_for(&err), Exit::Usage);
    assert!(refuse_terminal(false).is_ok());
}

#[test]
#[expect(clippy::float_cmp, reason = "the numbers parse exactly")]
fn point_numbers_take_a_plus_only_when_relative() {
    assert_eq!(number("-20.5", false).unwrap(), -20.5);
    assert_eq!(number("+5", true).unwrap(), 5.0);
    let err = number("+5", false).unwrap_err();
    assert_eq!(exit_for(&err), Exit::Usage);
    assert!(err.to_string().contains("point --by"), "{err}");
    assert_eq!(exit_for(&number("left", false).unwrap_err()), Exit::Usage);
    assert_eq!(exit_for(&number("inf", false).unwrap_err()), Exit::Usage);
}

// ---- list ------------------------------------------------------------------

const TINY: UsbIdentity = UsbIdentity {
    location: 0x0012_2400,
    vendor_id: 0x3564,
    product_id: 0xfef9,
};
const PLAIN: UsbIdentity = UsbIdentity {
    location: 0x0011_0000,
    vendor_id: 0x046d,
    product_id: 0x085e,
};

fn listed(cameras: &[Candidate<'_>], json: bool) -> String {
    let mut out = Vec::new();
    write_list(cameras, json, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn no_cameras_lists_nothing() {
    assert_eq!(listed(&[], false), "");
    assert_eq!(listed(&[], true), "[]\n");
}

#[test]
fn list_prints_each_selector_form() {
    let cams = [Candidate {
        name: "OBSBOT Tiny 2 Lite",
        identity: TINY,
    }];
    assert_eq!(
        listed(&cams, false),
        "0: OBSBOT Tiny 2 Lite (3564:fef9, location 0x00122400)\n"
    );
    let json: serde_json::Value = serde_json::from_str(&listed(&cams, true)).unwrap();
    assert_eq!(
        json,
        json!([{
            "index": 0,
            "name": "OBSBOT Tiny 2 Lite",
            "vendor_id": "3564",
            "product_id": "fef9",
            "location": "0x00122400",
        }])
    );
}

// ---- camera commands, against a fake Tiny 2 Lite ---------------------------

const FIXTURE: &[u8] = include_bytes!("../../uvc/tests/fixtures/obsbot-tiny-2-lite-config.bin");

const ZOOM: u16 = 0x0b00;
const ZOOM_MOVE: u16 = 0x0c00;
const PAN_TILT: u16 = 0x0d00;
const FOCUS: u16 = 0x0600;

/// The SETs a [`Fake`] has seen: the selector and the bytes of each.
type Sets = Rc<RefCell<Vec<(u16, Vec<u8>)>>>;

/// Answers GETs from a table and records every SET sent. Anything
/// unanswered, and any SET to a selector in `refuse`, stalls. A GET in
/// `silent` times out, and so do the first `lost_sets` SETs, after the
/// camera took them. `released` is how many SETs had gone out when the
/// last [`FakeHold`] was dropped.
#[derive(Default)]
struct Fake {
    answers: HashMap<(RequestCode, u16), Vec<u8>>,
    refuse: HashSet<u16>,
    silent: HashSet<(RequestCode, u16)>,
    lost_sets: Cell<usize>,
    sets: Sets,
    released: Rc<Cell<Option<usize>>>,
}

impl Fake {
    fn answer(mut self, code: RequestCode, selector: u16, bytes: Vec<u8>) -> Self {
        self.answers.insert((code, selector), bytes);
        self
    }

    fn zoom(self, now: u16, min: u16, max: u16) -> Self {
        self.answer(RequestCode::GetCur, ZOOM, now.to_le_bytes().to_vec())
            .answer(RequestCode::GetMin, ZOOM, min.to_le_bytes().to_vec())
            .answer(RequestCode::GetMax, ZOOM, max.to_le_bytes().to_vec())
            .answer(RequestCode::GetRes, ZOOM, 1u16.to_le_bytes().to_vec())
    }

    /// A Tiny 2 Lite's range, 150 degrees each way and 90 up and down,
    /// pointing at `pan`, `tilt` (camera sign).
    fn pan_tilt(self, pan: f64, tilt: f64) -> Self {
        self.answer(RequestCode::GetCur, PAN_TILT, pan_tilt(pan, tilt))
            .answer(RequestCode::GetMin, PAN_TILT, pan_tilt(-150.0, -90.0))
            .answer(RequestCode::GetMax, PAN_TILT, pan_tilt(150.0, 90.0))
    }

    fn sets(&self) -> Vec<(u16, Vec<u8>)> {
        self.sets.borrow().clone()
    }
}

fn pan_tilt(pan: f64, tilt: f64) -> Vec<u8> {
    Value::pan_tilt_from_degrees(pan, tilt)
        .unwrap()
        .encode(Control::PanTiltAbsolute.spec().shape)
        .unwrap()
}

impl Transport for Fake {
    fn control_in(&self, req: &Request) -> Result<Vec<u8>, TransportError> {
        assert_eq!(req.index & 0xff00, req.index, "interface 0");
        if self.silent.contains(&(req.code, req.value)) {
            return Err(TransportError::Timeout);
        }
        self.answers
            .get(&(req.code, req.value))
            .cloned()
            .ok_or(TransportError::Stall)
    }

    fn control_out(&self, req: &Request, data: &[u8]) -> Result<(), TransportError> {
        self.sets.borrow_mut().push((req.value, data.to_vec()));
        if self.refuse.contains(&req.value) {
            return Err(TransportError::Stall);
        }
        let lost = self.lost_sets.get();
        if lost > 0 {
            self.lost_sets.set(lost - 1);
            return Err(TransportError::Timeout);
        }
        Ok(())
    }
}

/// How a fake [`Hold`] behaves: whether its wait runs to the end, the
/// signal it reports, and whether the wait panics.
#[derive(Debug, Clone, Copy)]
struct Script {
    finish: bool,
    caught: Option<Signal>,
    panic: bool,
}

impl Script {
    const FINISH: Script = Script {
        finish: true,
        caught: None,
        panic: false,
    };
}

/// A [`Hold`] that waits for nothing and logs the waits asked of it.
/// Dropped, it notes in `released` how many of the camera's `sets` had
/// gone out.
struct FakeHold {
    script: Script,
    waits: Rc<RefCell<Vec<Duration>>>,
    sets: Sets,
    released: Rc<Cell<Option<usize>>>,
}

impl Drop for FakeHold {
    fn drop(&mut self) {
        self.released.set(Some(self.sets.borrow().len()));
    }
}

impl Hold for FakeHold {
    fn wait(&mut self, duration: Duration) -> Option<Signal> {
        self.waits.borrow_mut().push(duration);
        assert!(!self.script.panic, "the wait panicked");
        (!self.script.finish).then_some(Signal::Interrupt)
    }

    fn caught(&self) -> Option<Signal> {
        self.script
            .caught
            .or((!self.script.finish).then_some(Signal::Interrupt))
    }
}

/// The result of running `args` against `fake` as camera `identity`, what
/// it printed, the waits `--for` asked for, and how many SETs had gone
/// out each time signals began to be caught.
struct Ran {
    result: Result<()>,
    out: String,
    holds: Vec<Duration>,
    catches: Vec<usize>,
}

fn run_with(
    fake: &Fake,
    identity: UsbIdentity,
    args: &[&str],
    saved: Option<Pose>,
    finish: bool,
) -> Ran {
    let cam = Camera::new(parse_configuration(FIXTURE).unwrap(), fake);
    let script = Script {
        finish,
        ..Script::FINISH
    };
    run_on(&cam, identity, args, saved, script)
}

fn run_on(
    cam: &Camera<&Fake>,
    identity: UsbIdentity,
    args: &[&str],
    saved: Option<Pose>,
    script: Script,
) -> Ran {
    let cli = parse(args);
    let Command::Camera(command) = cli.command else {
        panic!("{args:?} is not a camera command");
    };
    let fake: &Fake = cam.transport();
    let selector = cli.camera.as_ref().map(ToString::to_string);
    let mut out = Vec::new();
    let waits = Rc::new(RefCell::new(Vec::new()));
    let mut catches = Vec::new();
    let result = drive(
        cam,
        identity,
        command,
        &Options {
            json: cli.json,
            selector: selector.as_deref(),
        },
        &mut Io {
            out: &mut out,
            pause: &mut |_| {},
            catch: &mut || {
                catches.push(fake.sets().len());
                Ok(Box::new(FakeHold {
                    script,
                    waits: Rc::clone(&waits),
                    sets: Rc::clone(&fake.sets),
                    released: Rc::clone(&fake.released),
                }))
            },
            saved: &|| saved,
        },
    );
    let holds = waits.borrow().clone();
    Ran {
        result,
        out: String::from_utf8(out).unwrap(),
        holds,
        catches,
    }
}

/// The Tiny 2 Lite with the controls in `missing` taken out of its
/// descriptor.
fn tiny_without(missing: &[Control]) -> camctl_uvc::Topology {
    let mut topology = parse_configuration(FIXTURE).unwrap();
    let terminal = topology.camera_terminal.as_mut().unwrap();
    let mut bits = terminal.controls.bytes().to_vec();
    for c in missing {
        let bit = c.spec().bit;
        bits[usize::from(bit / 8)] &= !(1 << (bit % 8));
    }
    terminal.controls = bits.into();
    for c in missing {
        assert!(!topology.supports(*c), "{c:?}");
    }
    topology
}

fn ok(fake: &Fake, args: &[&str]) -> String {
    let ran = run_with(fake, TINY, args, None, true);
    ran.result.unwrap_or_else(|e| panic!("{args:?}: {e:#}"));
    ran.out
}

fn fails(fake: &Fake, args: &[&str]) -> (Exit, String) {
    let ran = run_with(fake, TINY, args, None, true);
    let err = ran.result.expect_err("should fail");
    (exit_for(&err), format!("{err:#}"))
}

#[test]
fn get_prints_what_set_takes() {
    let fake = Fake::default().zoom(40, 0, 100).pan_tilt(9.0, -84.0);
    assert_eq!(ok(&fake, &["get", "zoom"]), "40\n");
    let printed = ok(&fake, &["get", "pan-tilt"]);
    assert_eq!(printed, "9,-84\n");
    ok(&fake, &["set", "pan-tilt", printed.trim()]);
    assert_eq!(fake.sets()[0], (PAN_TILT, pan_tilt(9.0, -84.0)));
}

#[test]
fn get_json_has_the_documented_keys() {
    let fake = Fake::default().zoom(40, 0, 100);
    let json: serde_json::Value =
        serde_json::from_str(&ok(&fake, &["--json", "get", "zoom"])).unwrap();
    assert_eq!(
        json,
        json!({
            "key": "zoom",
            "name": "Zoom",
            "value": "40",
            "min": "0",
            "max": "100",
            "step": "1",
            "default": null,
            "error": null,
        })
    );
}

#[test]
fn controls_json_is_an_array_of_control_objects() {
    let fake = Fake::default().zoom(40, 0, 100);
    let json: serde_json::Value =
        serde_json::from_str(&ok(&fake, &["controls", "--json"])).unwrap();
    let rows = json.as_array().unwrap();
    let zoom = rows.iter().find(|r| r["key"] == "zoom").unwrap();
    assert_eq!(zoom["value"], "40");
    let focus = rows.iter().find(|r| r["key"] == "focus").unwrap();
    assert_eq!(focus["value"], serde_json::Value::Null);
    assert!(focus["error"].is_string());
}

#[test]
fn formats_json_lists_frames() {
    let fake = Fake::default();
    let json: serde_json::Value = serde_json::from_str(&ok(&fake, &["formats", "--json"])).unwrap();
    let first = &json.as_array().unwrap()[0];
    for key in ["format", "width", "height", "fps"] {
        assert!(first.get(key).is_some(), "no {key} in {first}");
    }
}

#[test]
fn set_json_prints_the_value_read_back() {
    let fake = Fake::default().zoom(40, 0, 100);
    assert_eq!(ok(&fake, &["set", "zoom", "50"]), "zoom = 40\n");
    let json: serde_json::Value =
        serde_json::from_str(&ok(&fake, &["--json", "set", "zoom", "50"])).unwrap();
    assert_eq!(
        json,
        json!({
            "key": "zoom",
            "name": "Zoom",
            "value": "40",
            "min": "0",
            "max": "100",
            "step": "1",
            "default": null,
            "error": null,
        })
    );
}

#[test]
fn set_json_reports_a_read_back_that_failed() {
    let fake = Fake::default();
    let json: serde_json::Value =
        serde_json::from_str(&ok(&fake, &["--json", "set", "focus", "10"])).unwrap();
    assert_eq!(json["key"], "focus");
    assert_eq!(json["value"], serde_json::Value::Null);
    assert!(json["error"].is_string(), "{json}");
    assert_eq!(fake.sets().len(), 1);
}

#[test]
fn set_refuses_a_value_outside_the_range_before_sending() {
    let fake = Fake::default().zoom(40, 0, 100);
    let (exit, text) = fails(&fake, &["set", "zoom", "150"]);
    assert_eq!(exit, Exit::Rejected);
    assert!(text.contains("outside the camera's range 0..100"), "{text}");
    assert!(fake.sets().is_empty());
}

#[test]
fn set_refuses_a_leading_plus() {
    let fake = Fake::default().zoom(40, 0, 100);
    let (exit, text) = fails(&fake, &["set", "zoom", "+10"]);
    assert_eq!(exit, Exit::Usage);
    assert!(text.contains("camctl set zoom --by 10"), "{text}");
    assert!(fake.sets().is_empty());
}

#[test]
fn set_by_changes_from_the_current_value_within_the_range() {
    let fake = Fake::default().zoom(40, 0, 100);
    ok(&fake, &["set", "zoom", "--by", "10"]);
    ok(&fake, &["set", "zoom", "--by", "-5"]);
    let fake_near_end = Fake::default().zoom(95, 0, 100);
    ok(&fake_near_end, &["set", "zoom", "--by", "10"]);
    assert_eq!(
        fake.sets(),
        [
            (ZOOM, 50u16.to_le_bytes().to_vec()),
            (ZOOM, 35u16.to_le_bytes().to_vec())
        ]
    );
    assert_eq!(
        fake_near_end.sets(),
        [(ZOOM, 100u16.to_le_bytes().to_vec())]
    );
}

#[test]
fn a_refused_write_names_the_auto_control_that_holds_it() {
    let mut fake = Fake::default().answer(RequestCode::GetInfo, FOCUS, vec![0x07]);
    fake.refuse.insert(FOCUS);
    let ran = run_with(&fake, TINY, &["-c", "1", "set", "focus", "10"], None, true);
    let err = ran.result.unwrap_err();
    assert_eq!(exit_for(&err), Exit::Rejected);
    assert!(
        format!("{err:#}")
            .starts_with("focus is under auto control; run `camctl -c 1 set focus-auto off` first"),
        "{err:#}"
    );
}

#[test]
fn a_timed_move_sends_its_own_stop() {
    let fake = Fake::default();
    let ran = run_with(
        &fake,
        TINY,
        &["set", "zoom-move", "1,3", "--for", "300ms"],
        None,
        true,
    );
    ran.result.unwrap();
    assert_eq!(ran.holds, [Duration::from_millis(300)]);
    // Signals are caught from before the move is sent until after the
    // stop.
    assert_eq!(ran.catches, [0]);
    assert_eq!(fake.released.get(), Some(2));
    assert_eq!(
        fake.sets(),
        [(ZOOM_MOVE, vec![1, 0, 3]), (ZOOM_MOVE, vec![0, 0, 3])]
    );
}

#[test]
fn a_move_without_a_duration_catches_no_signals() {
    let fake = Fake::default();
    let ran = run_with(&fake, TINY, &["set", "zoom-move", "1,3"], None, true);
    ran.result.unwrap();
    assert!(ran.catches.is_empty());
    assert_eq!(fake.sets(), [(ZOOM_MOVE, vec![1, 0, 3])]);
}

#[test]
fn an_interrupted_move_still_stops() {
    let fake = Fake::default();
    let ran = run_with(
        &fake,
        TINY,
        &["set", "zoom-move", "-1,3", "--for", "2s"],
        None,
        false,
    );
    let err = ran.result.unwrap_err();
    assert_eq!(exit_for(&err), Exit::Interrupted);
    assert_eq!(err.to_string(), "interrupted; zoom-move stopped");
    assert_eq!(fake.sets().last(), Some(&(ZOOM_MOVE, vec![0, 0, 3])));
}

#[test]
fn a_signal_after_the_wait_is_still_reported_after_the_stop() {
    for (caught, exit, words) in [
        (Signal::Interrupt, Exit::Interrupted, "interrupted"),
        (Signal::Terminate, Exit::Terminated, "terminated"),
        (Signal::HangUp, Exit::HungUp, "hung up"),
    ] {
        let fake = Fake::default();
        let cam = Camera::new(parse_configuration(FIXTURE).unwrap(), &fake);
        let script = Script {
            caught: Some(caught),
            ..Script::FINISH
        };
        let ran = run_on(
            &cam,
            TINY,
            &["set", "zoom-move", "1,3", "--for", "1s"],
            None,
            script,
        );
        let err = ran.result.unwrap_err();
        assert_eq!(exit_for(&err), exit);
        assert_eq!(err.to_string(), format!("{words}; zoom-move stopped"));
        assert_eq!(
            fake.sets(),
            [(ZOOM_MOVE, vec![1, 0, 3]), (ZOOM_MOVE, vec![0, 0, 3])]
        );
    }
}

#[test]
fn a_move_whose_write_failed_is_still_stopped() {
    // The camera took the move, but its answer never came back.
    let fake = Fake::default();
    fake.lost_sets.set(1);
    let ran = run_with(
        &fake,
        TINY,
        &["set", "zoom-move", "1,3", "--for", "1s"],
        None,
        true,
    );
    assert_eq!(exit_for(&ran.result.unwrap_err()), Exit::Device);
    assert!(ran.holds.is_empty());
    // The stop went out while signals were still caught.
    assert_eq!(fake.released.get(), Some(2));
    assert_eq!(
        fake.sets(),
        [(ZOOM_MOVE, vec![1, 0, 3]), (ZOOM_MOVE, vec![0, 0, 3])]
    );
}

#[test]
fn a_move_the_camera_refused_is_not_stopped() {
    // A stall means the camera did not take the move, so there is nothing
    // to stop, and a stop it would refuse too only muddles the error.
    let mut fake = Fake::default();
    fake.refuse.insert(ZOOM_MOVE);
    let ran = run_with(
        &fake,
        TINY,
        &["set", "zoom-move", "1,3", "--for", "1s"],
        None,
        true,
    );
    assert_eq!(exit_for(&ran.result.unwrap_err()), Exit::Rejected);
    assert!(ran.holds.is_empty());
    assert_eq!(fake.sets(), [(ZOOM_MOVE, vec![1, 0, 3])]);
}

#[test]
fn a_panic_during_a_move_still_stops_it() {
    let fake = Fake::default();
    let cam = Camera::new(parse_configuration(FIXTURE).unwrap(), &fake);
    let script = Script {
        panic: true,
        ..Script::FINISH
    };
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        run_on(
            &cam,
            TINY,
            &["set", "zoom-move", "1,3", "--for", "1s"],
            None,
            script,
        )
    }));
    assert!(panicked.is_err());
    // The stop went out while signals were still caught.
    assert_eq!(fake.released.get(), Some(2));
    assert_eq!(
        fake.sets(),
        [(ZOOM_MOVE, vec![1, 0, 3]), (ZOOM_MOVE, vec![0, 0, 3])]
    );
}

#[test]
fn set_reports_a_range_it_could_not_read() {
    for args in [&["set", "zoom", "50"][..], &["set", "zoom", "--by", "10"]] {
        let mut fake = Fake::default().zoom(40, 0, 100);
        fake.silent.insert((RequestCode::GetMax, ZOOM));
        let (exit, text) = fails(&fake, args);
        assert_eq!(exit, Exit::Device, "{args:?}");
        assert!(text.starts_with("reading zoom's range"), "{args:?}: {text}");
        assert!(fake.sets().is_empty(), "{args:?}");
    }
}

#[test]
fn set_goes_ahead_when_the_camera_reports_no_range() {
    // GET_MIN and GET_MAX stall: the camera does not say.
    let fake = Fake::default().answer(RequestCode::GetCur, ZOOM, 40u16.to_le_bytes().to_vec());
    ok(&fake, &["set", "zoom", "500"]);
    ok(&fake, &["set", "zoom", "--by", "10"]);
    assert_eq!(
        fake.sets(),
        [
            (ZOOM, 500u16.to_le_bytes().to_vec()),
            (ZOOM, 50u16.to_le_bytes().to_vec())
        ]
    );
}

#[test]
fn for_applies_only_to_moves() {
    let fake = Fake::default().zoom(40, 0, 100);
    let (exit, _) = fails(&fake, &["set", "zoom", "40", "--for", "1s"]);
    assert_eq!(exit, Exit::Usage);
    assert!(fake.sets().is_empty());
}

#[test]
fn point_with_no_arguments_prints_right_and_up() {
    // An OBSBOT reports pan positive to the left: 10 is 10 degrees left.
    let fake = Fake::default().zoom(40, 0, 100).pan_tilt(10.0, -5.5);
    assert_eq!(ok(&fake, &["point"]), "right -10 up -5.5 zoom 40\n");
    let json: serde_json::Value = serde_json::from_str(&ok(&fake, &["point", "--json"])).unwrap();
    assert_eq!(json, json!({ "right": -10, "up": -5.5, "zoom": 40 }));
    // A camera that follows UVC prints its own numbers.
    let ran = run_with(&fake, PLAIN, &["point"], None, true);
    ran.result.unwrap();
    assert_eq!(ran.out, "right 10 up -5.5 zoom 40\n");
}

#[test]
fn point_is_right_positive_on_every_camera() {
    let fake = Fake::default().pan_tilt(0.0, 0.0);
    ok(&fake, &["point", "10", "5"]);
    run_with(&fake, PLAIN, &["point", "10", "5"], None, true)
        .result
        .unwrap();
    assert_eq!(
        fake.sets(),
        [
            (PAN_TILT, pan_tilt(-10.0, 5.0)),
            (PAN_TILT, pan_tilt(10.0, 5.0))
        ]
    );
}

#[test]
fn what_point_prints_point_takes() {
    let fake = Fake::default().pan_tilt(10.0, -5.5);
    let printed = ok(&fake, &["point"]);
    let words: Vec<&str> = printed.split_whitespace().collect();
    assert_eq!(words[0], "right");
    ok(&fake, &["point", words[1], words[3]]);
    assert_eq!(fake.sets(), [(PAN_TILT, pan_tilt(10.0, -5.5))]);
}

#[test]
fn point_json_prints_the_aim_it_sent() {
    let fake = Fake::default().zoom(40, 0, 100).pan_tilt(10.0, 80.0);
    assert_eq!(ok(&fake, &["point", "10", "5"]), "");
    let json: serde_json::Value =
        serde_json::from_str(&ok(&fake, &["--json", "point", "10", "5"])).unwrap();
    assert_eq!(json, json!({ "right": 10, "up": 5, "zoom": 40 }));
    // With --by, the aim after stopping at the ends of the range.
    let json: serde_json::Value =
        serde_json::from_str(&ok(&fake, &["--json", "point", "--by", "5", "20"])).unwrap();
    assert_eq!(json, json!({ "right": -5, "up": 90, "zoom": 40 }));
    // A camera without zoom prints a null zoom.
    let no_zoom = Fake::default().pan_tilt(0.0, 0.0);
    let ran = run_with(&no_zoom, PLAIN, &["--json", "point", "10", "5"], None, true);
    ran.result.unwrap();
    let json: serde_json::Value = serde_json::from_str(&ran.out).unwrap();
    assert_eq!(json, json!({ "right": 10, "up": 5, "zoom": null }));
}

#[test]
fn point_by_turns_from_where_the_camera_points() {
    let fake = Fake::default().pan_tilt(10.0, 80.0);
    ok(&fake, &["point", "--by", "5", "20"]);
    // Right 5 from 10 left is 5 left; up 20 from 80 stops at 90.
    assert_eq!(fake.sets(), [(PAN_TILT, pan_tilt(5.0, 90.0))]);
}

#[test]
fn point_refuses_an_aim_outside_the_range() {
    let fake = Fake::default().pan_tilt(0.0, 0.0);
    let (exit, text) = fails(&fake, &["point", "200", "0"]);
    assert_eq!(exit, Exit::Rejected);
    assert!(
        text.contains("right 200 is outside the camera's range -150..150 degrees"),
        "{text}"
    );
    let (_, text) = fails(&fake, &["point", "0", "-95"]);
    assert!(text.contains("up -95 is outside"), "{text}");
    assert!(fake.sets().is_empty());
}

#[test]
fn home_centres_and_zooms_out() {
    let fake = Fake::default().zoom(40, 0, 100).pan_tilt(10.0, 10.0);
    ok(&fake, &["home"]);
    assert_eq!(
        fake.sets(),
        [(PAN_TILT, pan_tilt(0.0, 0.0)), (ZOOM, vec![0, 0])]
    );
}

#[test]
fn sleep_uses_the_quirk_tilt() {
    let fake = Fake::default().pan_tilt(10.0, 10.0);
    ok(&fake, &["sleep"]);
    run_with(&fake, PLAIN, &["sleep"], None, true)
        .result
        .unwrap();
    assert_eq!(
        fake.sets(),
        [
            (PAN_TILT, pan_tilt(0.0, -80.0)),
            (PAN_TILT, pan_tilt(0.0, -90.0))
        ]
    );
}

#[test]
fn wake_restores_the_saved_pose() {
    let fake = Fake::default();
    let pose = Pose {
        pan: 11.0,
        tilt: -11.0,
        zoom: 20.4,
    };
    run_with(&fake, TINY, &["wake"], Some(pose), true)
        .result
        .unwrap();
    assert_eq!(
        fake.sets(),
        [
            (PAN_TILT, pan_tilt(11.0, -11.0)),
            (ZOOM, 20u16.to_le_bytes().to_vec())
        ]
    );
}

#[test]
fn wake_without_a_saved_pose_centres() {
    let fake = Fake::default();
    run_with(&fake, TINY, &["wake"], None, true).result.unwrap();
    assert_eq!(fake.sets(), [(PAN_TILT, pan_tilt(0.0, 0.0))]);
}

#[test]
fn wake_without_pan_tilt_still_restores_the_zoom() {
    let fake = Fake::default();
    let cam = Camera::new(tiny_without(&[Control::PanTiltAbsolute]), &fake);
    let pose = Pose {
        pan: 11.0,
        tilt: -11.0,
        zoom: 20.4,
    };
    run_on(&cam, TINY, &["wake"], Some(pose), Script::FINISH)
        .result
        .unwrap();
    assert_eq!(fake.sets(), [(ZOOM, 20u16.to_le_bytes().to_vec())]);
}

#[test]
fn wake_with_nothing_it_can_send_is_rejected() {
    let fake = Fake::default();
    let pose = Pose {
        pan: 11.0,
        tilt: -11.0,
        zoom: 20.4,
    };
    let zoom_only = Camera::new(tiny_without(&[Control::PanTiltAbsolute]), &fake);
    let neither = Camera::new(
        tiny_without(&[Control::PanTiltAbsolute, Control::ZoomAbsolute]),
        &fake,
    );
    for (cam, saved) in [(&zoom_only, None), (&neither, Some(pose))] {
        let ran = run_on(cam, TINY, &["wake"], saved, Script::FINISH);
        let err = ran.result.unwrap_err();
        assert_eq!(exit_for(&err), Exit::Rejected, "{err:#}");
    }
    assert!(fake.sets().is_empty());
}

#[test]
fn an_unsupported_control_is_rejected() {
    let fake = Fake::default();
    let (exit, _) = fails(&fake, &["get", "privacy"]);
    assert_eq!(exit, Exit::Rejected);
}
