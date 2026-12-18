use super::*;
use crate::hardware::{By, Judge, Step};
use crate::hardware_parse::{TestResult, TestRun};

fn env() -> Environment {
    Environment {
        date: "2026-12-18 14:30 UTC (09:30 ET)".to_owned(),
        macos: "26.1 (25B78)".to_owned(),
        camctl: "camctl 0.1.3".to_owned(),
        commit: "abc1234".to_owned(),
        camera: "OBSBOT Tiny 2 Lite (3564:fef9, location 0x00122400)".to_owned(),
        selector: "3564:fef9".to_owned(),
    }
}

fn test(name: &str, result: TestResult, detail: &str) -> TestRun {
    TestRun {
        name: name.to_owned(),
        result,
        detail: detail.to_owned(),
    }
}

const STEP: Step = Step {
    id: "launch-stream",
    group: "launch",
    title: "The preview opens and streams",
    covers: &["app-preview 1", "capture-fixes 3"],
    setup: None,
    action: "Launch it.",
    expect: "It streams.",
    judge: Judge::Evidence,
    probes: &[],
};

const OTHER: Step = Step {
    id: "unplug-replug",
    title: "Replug | reopen",
    ..STEP
};

fn ran() -> CliTier {
    CliTier::Ran {
        success: false,
        status: "exit status: 101".to_owned(),
        tests: vec![
            test("list_finds_the_tiny", TestResult::Passed, ""),
            test(
                "zoom_out_of_range",
                TestResult::Failed,
                "panicked at hardware.rs:9:5:\nexit 1 | expected 4",
            ),
            test("two_cameras", TestResult::Ignored, "needs a second camera"),
        ],
        recovery: None,
    }
}

fn app() -> Vec<Outcome<'static>> {
    vec![
        Outcome {
            step: &STEP,
            verdict: Verdict::Pass,
            by: By::Evidence,
            evidence: vec!["[ok] log has `first frame`".to_owned()],
            note: String::new(),
        },
        Outcome {
            step: &OTHER,
            verdict: Verdict::Fail,
            by: By::Tester,
            evidence: vec!["[no] log lacks `camera connected [*]`".to_owned()],
            note: "menu stayed stale".to_owned(),
        },
    ]
}

#[test]
fn the_report_names_the_environment() {
    let md = markdown(
        &env(),
        &CliTier::NotRun("--only app".to_owned()),
        &AppTier::NotRun("x".to_owned()),
    );
    for want in [
        "| Date | 2026-12-18 14:30 UTC (09:30 ET) |",
        "| macOS | 26.1 (25B78) |",
        "| camctl | camctl 0.1.3 (abc1234) |",
        "| Camera | OBSBOT Tiny 2 Lite (3564:fef9, location 0x00122400) |",
        "| Selector | `-c 3564:fef9` |",
    ] {
        assert!(md.contains(want), "{want}\n{md}");
    }
}

#[test]
fn each_cli_test_gets_a_row() {
    let md = markdown(&env(), &ran(), &AppTier::NotRun("--only cli".to_owned()));
    assert!(md.contains(TIER1), "{md}");
    assert!(md.contains("| list_finds_the_tiny | pass |  |"), "{md}");
    assert!(
        md.contains(
            "| zoom_out_of_range | fail | panicked at hardware.rs:9:5:<br>exit 1 \\| expected 4 |"
        ),
        "{md}"
    );
    assert!(
        md.contains("| two_cameras | skipped | needs a second camera |"),
        "{md}"
    );
    assert!(md.contains("Not run: --only cli"), "{md}");
}

#[test]
fn a_cli_run_that_failed_without_a_failed_test_says_so() {
    let broken = CliTier::Ran {
        success: false,
        status: "exit status: 101".to_owned(),
        tests: Vec::new(),
        recovery: None,
    };
    let md = markdown(&env(), &broken, &AppTier::NotRun("x".to_owned()));
    assert!(
        md.contains("| cargo test | fail | cargo test failed (exit status: 101)"),
        "{md}"
    );
    assert_eq!(tally(&broken, &AppTier::NotRun(String::new())).failed, 1);
}

#[test]
fn a_cli_run_with_failed_tests_needs_no_extra_row() {
    let md = markdown(&env(), &ran(), &AppTier::NotRun("x".to_owned()));
    assert!(!md.contains("| cargo test |"), "{md}");
}

#[test]
fn each_app_step_gets_a_row() {
    let md = markdown(
        &env(),
        &CliTier::NotRun("x".to_owned()),
        &AppTier::Ran(app()),
    );
    assert!(
        md.contains(
            "| launch-stream | The preview opens and streams | app-preview 1, capture-fixes 3 | pass | evidence | [ok] log has `first frame` |"
        ),
        "{md}"
    );
    assert!(
        md.contains(
            "| unplug-replug | Replug \\| reopen | app-preview 1, capture-fixes 3 | fail | tester | [no] log lacks `camera connected [*]`<br>Tester: menu stayed stale |"
        ),
        "{md}"
    );
}

#[test]
fn the_summary_counts_both_tiers() {
    let t = tally(&ran(), &AppTier::Ran(app()));
    assert_eq!(
        t,
        Tally {
            passed: 2,
            failed: 2,
            skipped: 1
        }
    );
    let md = markdown(&env(), &ran(), &AppTier::Ran(app()));
    assert!(md.contains("2 passed, 2 failed, 1 skipped"), "{md}");
}

#[test]
fn cells_keep_tables_intact() {
    assert_eq!(cell("a | b\nc\r\n"), "a \\| b<br>c");
    assert_eq!(cell(""), "");
}

#[test]
fn a_test_that_said_hw_skip_is_counted_as_skipped() {
    let cli = CliTier::Ran {
        success: true,
        status: "exit status: 0".to_owned(),
        tests: vec![
            test("pick_apart", TestResult::Skipped, "needs a second camera"),
            test("lists", TestResult::Passed, "camctl list took 0.4 s"),
        ],
        recovery: None,
    };
    let md = markdown(&env(), &cli, &AppTier::NotRun("x".to_owned()));
    assert!(
        md.contains("| pick_apart | skipped | needs a second camera |"),
        "{md}"
    );
    assert!(
        md.contains("| lists | pass | camctl list took 0.4 s |"),
        "{md}"
    );
    assert_eq!(
        tally(&cli, &AppTier::NotRun(String::new())),
        Tally {
            passed: 1,
            failed: 0,
            skipped: 1
        }
    );
}

#[test]
fn a_recovery_gets_a_row_of_its_own() {
    let with = |restored: bool| CliTier::Ran {
        success: false,
        status: "signal: 2 (SIGINT)".to_owned(),
        tests: vec![test("zoom_moves", TestResult::Failed, "did not finish")],
        recovery: Some(Recovery {
            restored,
            detail: "put back from target/hardware-snapshot.json".to_owned(),
        }),
    };
    let md = markdown(&env(), &with(true), &AppTier::NotRun("x".to_owned()));
    assert!(
        md.contains("| restore_from_snapshot (recovery) | pass | put back from target/hardware-snapshot.json |"),
        "{md}"
    );
    let md = markdown(&env(), &with(false), &AppTier::NotRun("x".to_owned()));
    assert!(
        md.contains("| restore_from_snapshot (recovery) | fail |"),
        "{md}"
    );
    assert_eq!(
        tally(&with(false), &AppTier::NotRun(String::new())).failed,
        2
    );
}
