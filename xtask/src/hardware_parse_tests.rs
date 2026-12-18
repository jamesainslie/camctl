use super::*;

const LIBTEST: &str = "
running 5 tests
test camctl_list_finds_the_tiny ... ok
test point_round_trip_does_not_move ... FAILED
test set_zoom_out_of_range_is_refused ... ok
test timed_move_stops - should panic ... ok
test needs_two_cameras ... ignored, needs a second camera

failures:

---- point_round_trip_does_not_move stdout ----

thread 'point_round_trip_does_not_move' panicked at crates/cli/tests/hardware.rs:40:5:
assertion `left == right` failed: camera moved
  left: 12
 right: 10
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    point_round_trip_does_not_move

test result: FAILED. 3 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 3.21s
";

#[test]
fn libtest_results_are_read_per_test() {
    let runs = libtest(LIBTEST);
    let got: Vec<(&str, TestResult)> = runs.iter().map(|r| (r.name.as_str(), r.result)).collect();
    assert_eq!(
        got,
        [
            ("camctl_list_finds_the_tiny", TestResult::Passed),
            ("point_round_trip_does_not_move", TestResult::Failed),
            ("set_zoom_out_of_range_is_refused", TestResult::Passed),
            ("timed_move_stops", TestResult::Passed),
            ("needs_two_cameras", TestResult::Ignored),
        ]
    );
}

#[test]
fn a_failed_test_carries_its_panic_message() {
    let runs = libtest(LIBTEST);
    let detail = &runs[1].detail;
    assert!(
        detail.contains("panicked at crates/cli/tests/hardware.rs:40:5"),
        "{detail}"
    );
    assert!(detail.contains("camera moved"), "{detail}");
    assert!(detail.contains("left: 12"), "{detail}");
    assert!(!detail.contains("RUST_BACKTRACE"), "{detail}");
    assert!(runs[0].detail.is_empty());
}

#[test]
fn an_ignored_test_keeps_its_reason() {
    assert_eq!(libtest(LIBTEST)[4].detail, "needs a second camera");
}

#[test]
fn a_result_printed_after_stray_output_still_counts() {
    let out = "test moves_and_stops ... camctl: stray line\nok\ntest refused ... \nFAILED\n";
    let runs = libtest(out);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].result, TestResult::Passed);
    assert_eq!(runs[1].result, TestResult::Failed);
}

#[test]
fn a_test_that_never_finished_is_a_failure() {
    let runs = libtest("running 2 tests\ntest first ... ok\ntest crashes ... ");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].name, "crashes");
    assert_eq!(runs[1].result, TestResult::Failed);
    assert!(
        runs[1].detail.contains("did not finish"),
        "{}",
        runs[1].detail
    );
}

#[test]
fn no_tests_means_no_results() {
    assert!(libtest("error: could not compile `camctl-cli`\n").is_empty());
}

/// libtest's output with `--show-output`: the captured output of passing
/// tests follows the results, in a `successes:` section.
const SHOWN: &str = "
running 4 tests
test list_finds_the_tiny ... ok
test two_cameras_pick_apart ... ok
test zoom_moves ... FAILED
test quiet ... ok

successes:

---- list_finds_the_tiny stdout ----
hw-note: camctl list took 0.4 s
some other line
hw-note: 1 camera listed

---- two_cameras_pick_apart stdout ----
hw-note: one camera connected
hw-skip: needs a second camera

successes:
    list_finds_the_tiny
    quiet
    two_cameras_pick_apart

failures:

---- zoom_moves stdout ----
hw-note: zoom read 0
thread 'zoom_moves' panicked at crates/cli/tests/hardware.rs:9:5:
zoom never moved

failures:
    zoom_moves

test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 9.10s
";

#[test]
fn a_passing_test_that_said_hw_skip_is_skipped() {
    let runs = libtest(SHOWN);
    let pick = &runs[1];
    assert_eq!(pick.name, "two_cameras_pick_apart");
    assert_eq!(pick.result, TestResult::Skipped);
    assert_eq!(
        pick.detail, "needs a second camera\none camera connected",
        "the reason first, then the notes"
    );
}

#[test]
fn a_passing_test_keeps_its_notes_as_evidence() {
    let runs = libtest(SHOWN);
    assert_eq!(runs[0].result, TestResult::Passed);
    assert_eq!(runs[0].detail, "camctl list took 0.4 s\n1 camera listed");
    assert_eq!(runs[3].name, "quiet");
    assert_eq!(runs[3].result, TestResult::Passed);
    assert!(runs[3].detail.is_empty());
}

#[test]
fn shown_output_adds_no_results_of_its_own() {
    let runs = libtest(SHOWN);
    let names: Vec<&str> = runs.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "list_finds_the_tiny",
            "two_cameras_pick_apart",
            "zoom_moves",
            "quiet"
        ]
    );
    let failed = &runs[2];
    assert_eq!(failed.result, TestResult::Failed);
    assert!(
        failed.detail.contains("zoom never moved"),
        "{}",
        failed.detail
    );
    assert!(!failed.detail.contains("list_finds"), "{}", failed.detail);
}

#[test]
fn a_test_line_inside_captured_output_is_not_a_result() {
    let out = "running 1 test\ntest real ... ok\n\nsuccesses:\n\n---- real stdout ----\nrunning camctl point\ntest fake ... ok\n\nsuccesses:\n    real\n";
    let runs = libtest(out);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].name, "real");
}

#[test]
fn a_skip_in_a_failed_test_does_not_hide_the_failure() {
    let out = "running 1 test\ntest broke ... FAILED\n\nfailures:\n\n---- broke stdout ----\nhw-skip: not a Tiny\nthread 'broke' panicked at x.rs:1:1:\nboom\n\nfailures:\n    broke\n";
    let runs = libtest(out);
    assert_eq!(runs[0].result, TestResult::Failed);
    assert!(runs[0].detail.contains("boom"), "{}", runs[0].detail);
}

#[test]
fn the_load_average_is_the_first_of_sysctls_three() {
    assert_eq!(load_average("{ 3.32 2.72 2.21 }"), Some(3.32));
    assert_eq!(load_average("{ 237.08 201.50 180.00 }\n"), Some(237.08));
    assert_eq!(load_average(""), None);
    assert_eq!(load_average("{ busy }"), None);
}

#[test]
fn globs_match_whole_messages() {
    assert!(glob("first frame", "first frame"));
    assert!(!glob("first frame", "first frame again"));
    assert!(glob(
        "restoring pan * tilt * zoom *",
        "restoring pan -12 tilt 4 zoom 30"
    ));
    assert!(!glob("restoring pan * tilt * zoom *", "restoring pan -12"));
    assert!(glob(
        "camera * [*]",
        "camera OBSBOT Tiny 2 Lite [0x122400035643564fef9]"
    ));
    assert!(glob("*", ""));
    assert!(glob("a*b*c", "aXbYbc"));
    assert!(!glob("a*b*c", "aXbYcb"));
}

#[test]
fn a_bar_separates_alternatives() {
    let p = "streaming *|keeping the current format";
    assert!(matches(p, "streaming MJPEG 1920x1080"));
    assert!(matches(p, "keeping the current format"));
    assert!(!matches(p, "format not set: busy"));
}

#[test]
fn log_lines_split_into_time_and_message() {
    let line = log_line("2026-12-18 09:05:23.417 restoring pan 3 tilt -2 zoom 40");
    assert_eq!(line.message, "restoring pan 3 tilt -2 zoom 40");
    let at = line.at.unwrap();
    let next = log_line("2026-12-18 09:05:25.017 first frame").at.unwrap();
    assert!((next - at - 1.6).abs() < 1e-6, "{}", next - at);
}

#[test]
fn a_line_without_a_timestamp_is_all_message() {
    let line = log_line("not a log line");
    assert_eq!(line.message, "not a log line");
    assert!(line.at.is_none());
}

#[test]
fn timestamps_cross_midnight_and_month_ends() {
    let before = log_line("2026-12-31 23:59:59.500 a").at.unwrap();
    let after = log_line("2027-01-01 00:00:00.250 b").at.unwrap();
    assert!((after - before - 0.75).abs() < 1e-6, "{}", after - before);
}

#[test]
fn new_log_text_is_what_follows_the_mark() {
    assert_eq!(since(None, b"old\nnew\n", 4, true), "new\n");
    assert_eq!(since(None, b"old\n", 4, true), "");
    assert_eq!(since(None, b"all\n", 0, true), "all\n");
}

#[test]
fn a_rotated_log_contributes_its_tail() {
    // The log passed 1 MB and moved to camctl.log.1 during the step, and
    // the new log may be as long as the mark already.
    assert_eq!(since(Some(b"old\nmid\n"), b"new\n", 4, false), "mid\nnew\n");
    assert_eq!(since(None, b"new\n", 8, false), "new\n");
}

#[test]
fn a_log_cut_short_by_hand_is_read_whole() {
    assert_eq!(since(None, b"x\n", 8, true), "x\n");
}

const TOP: &str = "Processes: 1548 total, 255 running
2026/12/18 09:05:23
Load Avg: 3.32, 2.72, 2.21

PID    IDLEW  COMMAND
89260  120    camctl
Processes: 1548 total, 251 running

PID    IDLEW  COMMAND
89260  121+   camctl
Processes: 1548 total, 251 running

PID    IDLEW  COMMAND
89260  124    camctl
";

#[test]
fn top_samples_are_the_idle_wakeup_counts() {
    assert_eq!(top_samples(TOP), [120, 121, 124]);
    assert!(top_samples("no samples here").is_empty());
}

#[test]
fn poses_come_from_point_json() {
    let p = pose(r#"{"right": -20.0, "up": 5, "zoom": 40}"#).unwrap();
    assert_eq!(
        p,
        Pose {
            right: Some(-20.0),
            up: Some(5.0),
            zoom: Some(40.0)
        }
    );
    let p = pose(r#"{"right": null, "up": null, "zoom": 0}"#).unwrap();
    assert_eq!(p.right, None);
    assert!(pose("right 3 up 4").is_err());
}

#[test]
fn a_pose_prints_like_camctl_point() {
    let p = Pose {
        right: Some(-20.0),
        up: Some(5.5),
        zoom: None,
    };
    assert_eq!(p.to_string(), "right -20 up 5.5 zoom ?");
}

const LIST: &str = r#"[
  {"index": 0, "name": "FaceTime HD Camera", "vendor_id": "05ac", "product_id": "8514", "location": "0x00100000"},
  {"index": 1, "name": "OBSBOT Tiny 2 Lite StreamCamera", "vendor_id": "3564", "product_id": "fef9", "location": "0x00122400"},
  {"index": 2, "name": "OBSBOT Tiny 2 Lite", "vendor_id": "3564", "product_id": "fef9", "location": "0x00133400"}
]"#;

#[test]
fn the_default_camera_is_the_first_tiny_2_lite_by_location() {
    // Two Tiny 2 Lites share 3564:fef9, which camctl refuses as ambiguous,
    // so the default names the first one's location instead.
    let cams = cameras(LIST).unwrap();
    let (selector, camera) = choose(&cams, None).unwrap();
    assert_eq!(selector, "0x00122400");
    assert_eq!(camera.index, 1);
    assert_eq!(choose(&cams, Some("  ")).unwrap().0, "0x00122400");
    let err = choose(&cams[..1], None).unwrap_err().to_string();
    assert!(err.contains("no OBSBOT Tiny 2 Lite (3564:fef9)"), "{err}");
    assert!(err.contains("FaceTime HD Camera"), "{err}");
    let err = choose(&[], None).unwrap_err().to_string();
    assert!(err.contains("no UVC camera"), "{err}");
}

#[test]
fn a_chosen_selector_is_kept_as_given() {
    let cams = cameras(LIST).unwrap();
    let (selector, camera) = choose(&cams, Some(" facetime ")).unwrap();
    assert_eq!(selector, "facetime");
    assert_eq!(camera.index, 0);
    let err = format!("{:#}", choose(&cams, Some("3564:fef9")).unwrap_err());
    assert!(err.contains("CAMCTL_HW_CAMERA"), "{err}");
    assert!(err.contains("matches 2 cameras"), "{err}");
}

#[test]
fn a_selector_picks_like_camctl_does() {
    let cams = cameras(LIST).unwrap();
    let pick = |s: &str| select(&cams, s).ok().map(|c| c.index);
    assert_eq!(pick("0"), Some(0));
    assert_eq!(pick("2"), Some(2));
    assert_eq!(pick("3"), None);
    assert_eq!(pick("05AC:8514"), Some(0));
    assert_eq!(pick("0x00133400"), Some(2));
    // camctl reads a location in one to eight hex digits.
    assert_eq!(pick("0x133400"), Some(2));
    assert_eq!(pick("0X133400"), Some(2));
    assert_eq!(pick("facetime"), Some(0));
    // A whole name wins over a longer name that contains it.
    assert_eq!(pick("obsbot tiny 2 lite"), Some(2));
    assert_eq!(pick("OBSBOT Tiny 2 Lite StreamCamera"), Some(1));
    assert_eq!(pick("nothing"), None);
    // Not quite IDs, so part of a name, as camctl reads it.
    assert_eq!(pick("05a:8514"), None);
}

#[test]
fn a_selector_that_matches_several_cameras_is_refused() {
    let cams = cameras(LIST).unwrap();
    for ambiguous in ["3564:fef9", "tiny", "obsbot"] {
        let err = select(&cams, ambiguous).unwrap_err().to_string();
        assert!(err.contains("matches 2 cameras"), "{ambiguous}: {err}");
    }
    let err = select(&cams, "nothing").unwrap_err().to_string();
    assert!(err.contains("no camera matches nothing"), "{err}");
    let err = select(&cams, "7").unwrap_err().to_string();
    assert!(err.contains("no camera 7"), "{err}");
}

#[test]
fn a_camera_describes_itself_for_the_report() {
    let cams = cameras(LIST).unwrap();
    assert_eq!(
        cams[1].to_string(),
        "OBSBOT Tiny 2 Lite StreamCamera (3564:fef9, location 0x00122400)"
    );
}

#[test]
fn times_are_given_in_utc_then_eastern() {
    assert_eq!(
        when("2026-12-18 14:30", "2026-12-18 09:30"),
        "2026-12-18 14:30 UTC (09:30 ET)"
    );
    assert_eq!(
        when("2026-12-19 02:00", "2026-12-18 21:00"),
        "2026-12-19 02:00 UTC (2026-12-18 21:00 ET)"
    );
}

#[test]
fn pgrep_gives_the_first_process() {
    assert_eq!(first_pid("4242\n4343\n"), Some(4242));
    assert_eq!(first_pid(""), None);
    assert_eq!(first_pid("junk"), None);
}
