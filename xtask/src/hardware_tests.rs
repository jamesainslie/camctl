use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};

use super::*;

/// A tester who gives scripted answers; `None` once they run out, as at
/// the end of standard input.
struct Script {
    answers: VecDeque<String>,
    said: String,
}

impl Script {
    fn new(answers: &[&str]) -> Self {
        Self {
            answers: answers.iter().map(|&a| a.to_owned()).collect(),
            said: String::new(),
        }
    }
}

impl Console for Script {
    fn say(&mut self, text: &str) {
        self.said.push_str(text);
        self.said.push('\n');
    }

    fn ask(&mut self, prompt: &str) -> Option<String> {
        self.said.push_str(prompt);
        self.said.push('\n');
        self.answers.pop_front()
    }
}

/// Evidence from no camera: each step's new log lines and each pose read
/// come from queues.
#[derive(Default)]
struct Fake {
    logs: VecDeque<Vec<&'static str>>,
    poses: VecDeque<Pose>,
    pid: Option<u32>,
    /// The executable `pid` runs.
    path: Option<PathBuf>,
    wakeups: Vec<u64>,
    broken_log: bool,
    /// The Mac is under load, as a busy developer machine is.
    busy: bool,
    calls: Vec<&'static str>,
}

impl Evidence for Fake {
    fn log_mark(&mut self) -> LogMark {
        self.calls.push("mark");
        LogMark::default()
    }

    fn log_since(&mut self, _mark: &LogMark) -> Result<Vec<String>> {
        if self.broken_log {
            return Err(anyhow!("permission denied"));
        }
        let lines = self.logs.pop_front().unwrap_or_default();
        Ok(lines.into_iter().map(str::to_owned).collect())
    }

    fn pose(&mut self) -> Result<Pose> {
        self.calls.push("pose");
        self.poses.pop_front().ok_or_else(|| anyhow!("no camera"))
    }

    fn app_pid(&mut self) -> Result<Option<u32>> {
        Ok(self.pid)
    }

    fn executable(&mut self, _pid: u32) -> Result<Option<PathBuf>> {
        Ok(self.path.clone())
    }

    fn wakeups(&mut self, _pid: u32) -> Result<Vec<u64>> {
        self.calls.push("wakeups");
        Ok(self.wakeups.clone())
    }

    fn load(&mut self) -> Result<Load> {
        self.calls.push("load");
        Ok(if self.busy { BUSY } else { IDLE })
    }
}

const IDLE: Load = Load {
    one_minute: 1.5,
    cores: 8,
};

const BUSY: Load = Load {
    one_minute: 237.0,
    cores: 8,
};

const GROUPS: &[Group] = &[
    Group {
        id: "one",
        title: "First group",
        needs: "a camera",
    },
    Group {
        id: "two",
        title: "Second group",
        needs: "a cable",
    },
];

const BASE: Step = Step {
    id: "base",
    group: "one",
    title: "A check",
    covers: &["app-preview 1"],
    setup: None,
    action: "Do the thing.",
    expect: "The thing happens.",
    judge: Judge::Evidence,
    probes: &[],
};

const STREAMS: Step = Step {
    id: "streams",
    probes: &[Probe::Log("first frame"), Probe::App { running: true }],
    ..BASE
};

const LOOKS: Step = Step {
    id: "looks",
    judge: Judge::Tester,
    probes: &[Probe::Log("first frame")],
    ..BASE
};

const UNPLUG: Step = Step {
    id: "unplug",
    group: "two",
    judge: Judge::Tester,
    ..BASE
};

const KEPT: Step = Step {
    id: "kept",
    setup: Some("Aim away from centre."),
    probes: &[Probe::PoseKept],
    ..BASE
};

const HIDDEN: Step = Step {
    id: "hidden",
    probes: &[Probe::Wakeups],
    ..BASE
};

fn pose(right: f64, up: f64, zoom: f64) -> Pose {
    Pose {
        right: Some(right),
        up: Some(up),
        zoom: Some(zoom),
    }
}

fn run<'a>(steps: &'a [Step], answers: &[&str], fake: &mut Fake) -> (Vec<Outcome<'a>>, String) {
    let mut console = Script::new(answers);
    let outcomes = run_app(GROUPS, steps, &mut console, fake);
    (outcomes, console.said)
}

#[test]
fn a_step_whose_evidence_holds_passes_without_asking() {
    let mut fake = Fake {
        logs: [vec!["2026-12-18 09:00:00.000 first frame"]].into(),
        pid: Some(7),
        ..Fake::default()
    };
    // Enter for the group, Enter once the action is done; nothing else.
    let (out, said) = run(&[STREAMS], &["", ""], &mut fake);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].verdict, Verdict::Pass);
    assert_eq!(out[0].by, By::Evidence);
    assert!(
        out[0].evidence.iter().any(|e| e.contains("first frame")),
        "{:?}",
        out[0].evidence
    );
    assert!(
        out[0].evidence.iter().any(|e| e.contains("pid 7")),
        "{:?}",
        out[0].evidence
    );
    assert!(!said.contains("Result?"), "{said}");
}

#[test]
fn evidence_that_falls_short_is_shown_and_the_tester_decides() {
    let mut fake = Fake {
        logs: [vec!["2026-12-18 09:00:00.000 camera open"]].into(),
        pid: Some(7),
        ..Fake::default()
    };
    let (out, said) = run(&[STREAMS], &["", "", "f", "the picture froze"], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Fail);
    assert_eq!(out[0].by, By::Tester);
    assert_eq!(out[0].note, "the picture froze");
    assert!(said.contains("log lacks `first frame`"), "{said}");
}

#[test]
fn a_tester_step_asks_even_when_the_evidence_holds() {
    let mut fake = Fake {
        logs: [vec!["first frame"]].into(),
        ..Fake::default()
    };
    let (out, said) = run(&[LOOKS], &["", "", "p"], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Pass);
    assert_eq!(out[0].by, By::Tester);
    assert!(said.contains("Result?"), "{said}");
}

#[test]
fn answers_are_asked_again_until_they_make_sense() {
    let mut fake = Fake::default();
    let (out, said) = run(&[LOOKS], &["", "", "maybe", "PASS"], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Pass);
    assert_eq!(said.matches("Result?").count(), 2, "{said}");
}

#[test]
fn the_tester_can_skip_a_step() {
    let mut fake = Fake::default();
    let (out, _) = run(&[LOOKS, UNPLUG], &["", "s", "", "", "p"], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Skipped);
    assert_eq!(out[0].note, "skipped by the tester");
    assert_eq!(out[1].verdict, Verdict::Pass);
}

#[test]
fn skipping_a_group_skips_its_steps_and_runs_the_next() {
    let mut fake = Fake::default();
    let (out, said) = run(&[STREAMS, LOOKS, UNPLUG], &["s", "", "", "p"], &mut fake);
    let verdicts: Vec<Verdict> = out.iter().map(|o| o.verdict).collect();
    assert_eq!(
        verdicts,
        [Verdict::Skipped, Verdict::Skipped, Verdict::Pass]
    );
    assert_eq!(out[0].note, "group skipped");
    assert_eq!(out[0].by, By::NotRun);
    assert!(said.contains("Second group"), "{said}");
    assert!(said.contains("Needs: a cable"), "{said}");
}

#[test]
fn steps_run_group_by_group_whatever_the_table_order() {
    let mut fake = Fake::default();
    let (out, _) = run(&[UNPLUG, LOOKS], &["", "", "p", "", "", "f", ""], &mut fake);
    let ids: Vec<&str> = out.iter().map(|o| o.step.id).collect();
    assert_eq!(ids, ["looks", "unplug"]);
}

#[test]
fn quitting_leaves_every_later_check_not_run() {
    let mut fake = Fake::default();
    let (out, said) = run(&[LOOKS, STREAMS, UNPLUG], &["", "q"], &mut fake);
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|o| o.verdict == Verdict::Skipped));
    assert_eq!(out[0].note, "not run: the tester quit");
    assert_eq!(out[2].note, "not run: the tester quit");
    assert!(!said.contains("Second group"), "{said}");
}

#[test]
fn quitting_at_the_verdict_keeps_the_evidence() {
    let mut fake = Fake {
        logs: [vec!["first frame"]].into(),
        ..Fake::default()
    };
    let (out, _) = run(&[LOOKS], &["", "", "q"], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Skipped);
    assert!(!out[0].evidence.is_empty());
}

#[test]
fn the_end_of_input_quits() {
    let mut fake = Fake::default();
    let (out, _) = run(&[LOOKS, UNPLUG], &[""], &mut fake);
    assert!(out.iter().all(|o| o.verdict == Verdict::Skipped));
}

#[test]
fn the_pose_before_is_read_after_the_setup() {
    let mut fake = Fake {
        poses: [pose(20.0, 10.0, 30.0), pose(21.0, 9.0, 31.0)].into(),
        ..Fake::default()
    };
    let (out, said) = run(&[KEPT], &["", "", ""], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Pass, "{said}");
    assert!(said.find("Aim away from centre.") < said.find("Do the thing."));
    assert_eq!(fake.calls, ["mark", "pose", "pose"]);
}

#[test]
fn a_pose_that_moved_is_for_the_tester() {
    let mut fake = Fake {
        poses: [pose(20.0, 10.0, 30.0), pose(0.0, -84.0, 30.0)].into(),
        ..Fake::default()
    };
    let (out, said) = run(&[KEPT], &["", "", "", "f", ""], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Fail);
    assert!(said.contains("[no]"), "{said}");
}

#[test]
fn wakeups_are_sampled_from_the_running_app() {
    let mut fake = Fake {
        pid: Some(9),
        wakeups: vec![100, 100, 101, 101, 101, 101],
        ..Fake::default()
    };
    let (out, _) = run(&[HIDDEN], &["", ""], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Pass);
    assert!(
        out[0].evidence[0].contains("1 idle wakeup"),
        "{:?}",
        out[0].evidence
    );
}

#[test]
fn wakeups_need_the_app() {
    let mut fake = Fake::default();
    let (out, said) = run(&[HIDDEN], &["", "", "s"], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Skipped);
    assert!(said.contains("camctl.app is not running"), "{said}");
    assert!(!fake.calls.contains(&"wakeups"));
}

#[test]
fn few_wakeups_pass() {
    let f = wakeups_finding(&[100, 100, 101, 101, 101, 101], &Ok(IDLE));
    assert_eq!(f.verdict, Some(true));
    assert!(f.text.contains("1 idle wakeup in 10 s"), "{}", f.text);
    assert!(f.text.contains("0, 1, 0, 0, 0"), "{}", f.text);
    assert!(f.text.contains("load 1.5 on 8 cores"), "{}", f.text);
}

#[test]
fn a_regular_two_second_wakeup_is_flagged_for_the_tester() {
    let f = wakeups_finding(&[100, 101, 102, 103, 104, 105], &Ok(IDLE));
    assert_eq!(f.verdict, None);
    assert!(f.text.contains("5 idle wakeups in 10 s"), "{}", f.text);
    assert!(f.text.contains("every 2 s"), "{}", f.text);
}

#[test]
fn too_few_samples_decide_nothing() {
    assert_eq!(wakeups_finding(&[100], &Ok(IDLE)).verdict, None);
}

#[test]
fn few_wakeups_on_a_busy_mac_are_for_the_tester() {
    // top reads idle wakeups as 0 under heavy load, whatever the app does.
    let f = wakeups_finding(&[100, 100, 100, 100, 100, 100], &Ok(BUSY));
    assert_eq!(f.verdict, None);
    assert!(f.text.contains("load 237.0 on 8 cores"), "{}", f.text);
    assert!(f.text.contains("Activity Monitor"), "{}", f.text);
}

#[test]
fn a_load_over_a_quarter_of_the_cores_is_busy() {
    let load = |one_minute: f64, cores: usize| Load { one_minute, cores };
    assert!(!load(2.0, 8).busy());
    assert!(load(2.1, 8).busy());
    assert!(load(1.0, 1).busy());
    assert!(!load(0.2, 1).busy());
}

#[test]
fn an_unknown_load_leaves_the_wakeups_to_the_tester() {
    let f = wakeups_finding(&[100, 100, 100, 100, 100, 100], &Err(anyhow!("no sysctl")));
    assert_eq!(f.verdict, None);
    assert!(f.text.contains("no sysctl"), "{}", f.text);
}

#[test]
fn a_busy_mac_sends_the_wakeup_step_to_the_tester() {
    let mut fake = Fake {
        pid: Some(9),
        wakeups: vec![100; 6],
        busy: true,
        ..Fake::default()
    };
    let (out, said) = run(&[HIDDEN], &["", "", "p"], &mut fake);
    assert_eq!(out[0].verdict, Verdict::Pass);
    assert_eq!(out[0].by, By::Tester);
    assert!(said.contains("load 237.0"), "{said}");
    assert!(fake.calls.contains(&"load"));
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the findings take the log as read, which may have failed"
)]
fn lines(text: &[&str]) -> Result<Vec<String>> {
    Ok(text.iter().map(|&l| l.to_owned()).collect())
}

#[test]
fn a_log_line_is_found_by_its_message() {
    let log = lines(&["2026-12-18 09:00:00.000 restoring pan 3 tilt -2 zoom 40"]);
    let f = log_finding("restoring pan * tilt * zoom *", &log);
    assert_eq!(f.verdict, Some(true));
    assert!(
        f.text.contains("restoring pan 3 tilt -2 zoom 40"),
        "{}",
        f.text
    );
    assert_eq!(log_finding("first frame", &log).verdict, Some(false));
}

#[test]
fn a_line_that_must_not_appear() {
    let log = lines(&["2026-12-18 09:00:00.000 reconnect asked for from the menu"]);
    assert_eq!(
        no_log_finding("reconnect asked for from the menu", &log).verdict,
        Some(false)
    );
    assert_eq!(no_log_finding("camera asleep", &log).verdict, Some(true));
}

#[test]
fn an_unreadable_log_decides_nothing() {
    let f = log_finding("first frame", &Err(anyhow!("permission denied")));
    assert_eq!(f.verdict, None);
    assert!(f.text.contains("permission denied"), "{}", f.text);
}

#[test]
fn an_unreadable_log_sends_the_step_to_the_tester() {
    let mut fake = Fake {
        broken_log: true,
        pid: Some(7),
        ..Fake::default()
    };
    let (out, _) = run(&[STREAMS], &["", "", "p"], &mut fake);
    assert_eq!(out[0].by, By::Tester);
}

#[test]
fn the_time_between_two_log_lines() {
    let log = lines(&[
        "2026-12-18 09:00:00.000 open_camera",
        "2026-12-18 09:00:00.200 camera OBSBOT [x]",
        "2026-12-18 09:00:01.500 first frame",
    ]);
    let quick = gap_finding("open_camera", "first frame", 3.0, &log);
    assert_eq!(quick.verdict, Some(true));
    assert!(quick.text.contains("1.5 s"), "{}", quick.text);
    let slow = gap_finding("open_camera", "first frame", 1.0, &log);
    assert_eq!(slow.verdict, None);
    assert_eq!(gap_finding("open_camera", "never", 3.0, &log).verdict, None);
}

#[test]
fn the_pose_after_is_judged() {
    let home = |p: &Pose| p.up.is_some_and(|u| u.abs() <= 2.0);
    assert_eq!(
        pose_after_finding("at home", home, &Ok(pose(0.0, 1.0, 0.0))).verdict,
        Some(true)
    );
    assert_eq!(
        pose_after_finding("at home", home, &Ok(pose(0.0, -84.0, 0.0))).verdict,
        Some(false)
    );
    assert_eq!(
        pose_after_finding("at home", home, &Err(anyhow!("asleep"))).verdict,
        None
    );
}

#[test]
fn a_pose_kept_allows_a_few_degrees() {
    let before = Ok(pose(20.0, 10.0, 30.0));
    assert_eq!(
        kept_finding(&before, &Ok(pose(22.0, 8.0, 32.0))).verdict,
        Some(true)
    );
    assert_eq!(
        kept_finding(&before, &Ok(pose(25.0, 10.0, 30.0))).verdict,
        Some(false)
    );
    let unknown = Pose {
        right: None,
        ..pose(20.0, 10.0, 30.0)
    };
    assert_eq!(kept_finding(&before, &Ok(unknown)).verdict, None);
}

#[test]
fn the_app_running_or_not() {
    assert_eq!(app_finding(true, &Ok(Some(3))).verdict, Some(true));
    assert_eq!(app_finding(true, &Ok(None)).verdict, Some(false));
    assert_eq!(app_finding(false, &Ok(None)).verdict, Some(true));
}

#[test]
fn the_intro_says_whether_the_app_runs() {
    let ours = [PathBuf::from("/w")];
    let mut fake = Fake::default();
    let mut console = Script::new(&[""]);
    assert!(intro(&mut console, &mut fake, &ours));
    assert!(
        console.said.contains("cargo xtask app --run"),
        "{}",
        console.said
    );
    let mut fake = Fake {
        pid: Some(5),
        path: Some(PathBuf::from("/w/dist/camctl.app/Contents/MacOS/camctl")),
        ..Fake::default()
    };
    let mut console = Script::new(&["q"]);
    assert!(!intro(&mut console, &mut fake, &ours));
    assert!(console.said.contains("pid 5"), "{}", console.said);
    assert!(!console.said.contains("not a build"), "{}", console.said);
}

#[test]
fn the_intro_warns_when_the_app_is_not_this_checkouts_build() {
    let ours = [PathBuf::from("/w"), PathBuf::from("/b/camctl.app")];
    let installed = "/Applications/camctl.app/Contents/MacOS/camctl";
    let mut fake = Fake {
        pid: Some(5),
        path: Some(PathBuf::from(installed)),
        ..Fake::default()
    };
    let mut console = Script::new(&[""]);
    assert!(intro(&mut console, &mut fake, &ours));
    for words in [
        installed,
        "not a build of this checkout",
        "cargo xtask app --run",
    ] {
        assert!(console.said.contains(words), "{words}: {}", console.said);
    }
    // A bundle built elsewhere with CAMCTL_BUNDLE_DIR is this checkout's.
    let mut fake = Fake {
        pid: Some(5),
        path: Some(PathBuf::from("/b/camctl.app/Contents/MacOS/camctl")),
        ..Fake::default()
    };
    let mut console = Script::new(&[""]);
    assert!(intro(&mut console, &mut fake, &ours));
    assert!(!console.said.contains("not a build"), "{}", console.said);
    // When ps cannot say, the intro says nothing about it.
    let mut fake = Fake {
        pid: Some(5),
        ..Fake::default()
    };
    let mut console = Script::new(&[""]);
    assert!(intro(&mut console, &mut fake, &ours));
    assert!(!console.said.contains("not a build"), "{}", console.said);
}

#[test]
fn both_tiers_run_by_default_at_a_terminal() {
    let p = plan(None, true).unwrap();
    assert_eq!(p.cli, None);
    assert_eq!(p.app, None);
}

#[test]
fn without_a_terminal_only_the_cli_tier_runs() {
    let p = plan(None, false).unwrap();
    assert_eq!(p.cli, None);
    assert!(p.app.unwrap().contains("not a terminal"));
    assert_eq!(plan(Some(Tier::Cli), false).unwrap().cli, None);
    assert!(plan(Some(Tier::App), false).is_err());
}

#[test]
fn only_runs_one_tier() {
    let cli = plan(Some(Tier::Cli), true).unwrap();
    assert_eq!(cli.cli, None);
    assert_eq!(cli.app, Some("--only cli"));
    let app = plan(Some(Tier::App), true).unwrap();
    assert_eq!(app.cli, Some("--only app"));
    assert_eq!(app.app, None);
}

#[test]
fn the_tier_1_command_is_the_one_the_report_shows() {
    assert_eq!(
        format!("cargo {}", TIER1_ARGS.join(" ")),
        crate::hardware_report::TIER1
    );
}

#[test]
fn tier_1_shows_the_output_of_passing_tests() {
    // Without it, a passing test's hw-skip: and hw-note: lines are lost.
    assert!(TIER1_ARGS.contains(&"--show-output"));
    assert!(RESTORE_ARGS.contains(&"--show-output"));
}

#[test]
fn the_restore_runs_only_the_snapshot_test() {
    let args = RESTORE_ARGS.join(" ");
    assert!(
        args.starts_with(
            "test -p camctl-cli --test hardware -- --ignored --exact restore_from_snapshot --test-threads=1"
        ),
        "{args}"
    );
}

/// A directory of its own for one test, empty.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xtask-hardware-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

const PASSED: &str = "running 1 test\ntest lists ... ok\n\ntest result: ok. 1 passed\n";
const CUT_SHORT: &str = "running 2 tests\ntest lists ... ok\ntest zoom_moves ... ";
const RESTORED: &str = "running 1 test\ntest restore_from_snapshot ... ok\n\nsuccesses:\n\n---- restore_from_snapshot stdout ----\nhw-note: put back pan 3 tilt -2 zoom 40\n\nsuccesses:\n    restore_from_snapshot\n";
const NOT_RESTORED: &str = "running 1 test\ntest restore_from_snapshot ... FAILED\n\nfailures:\n\n---- restore_from_snapshot stdout ----\nthread 'restore_from_snapshot' panicked at x.rs:1:1:\ncamera did not answer\n\nfailures:\n    restore_from_snapshot\n";

fn ran(success: bool, out: &str) -> CargoRun {
    CargoRun {
        success,
        status: if success {
            "exit status: 0"
        } else {
            "signal: 2 (SIGINT)"
        }
        .to_owned(),
        out: out.to_owned(),
    }
}

/// Run the CLI tier with cargo's runs scripted; returns the tier and
/// each call's arguments and snapshot variable.
fn cli(
    snapshot: &Path,
    mut runs: VecDeque<(CargoRun, bool)>,
) -> (Result<CliTier>, Vec<(String, String)>) {
    let mut calls = Vec::new();
    let tier = run_cli(
        &mut |args: &[&str], envs: &[(&str, &str)]| {
            let var = envs
                .iter()
                .find(|(k, _)| *k == SNAPSHOT_VAR)
                .map(|(_, v)| (*v).to_owned())
                .unwrap_or_default();
            calls.push((args.join(" "), var));
            let (run, remove) = runs.pop_front().ok_or_else(|| anyhow!("no more runs"))?;
            if remove {
                let _ = fs::remove_file(snapshot);
            }
            Ok(run)
        },
        snapshot,
    );
    (tier, calls)
}

#[test]
fn tier_1_is_told_where_to_keep_its_snapshot() {
    let dir = scratch("told");
    let snapshot = dir.join("hardware-snapshot.json");
    let (tier, calls) = cli(&snapshot, VecDeque::from([(ran(true, PASSED), false)]));
    let CliTier::Ran {
        success,
        tests,
        recovery,
        ..
    } = tier.unwrap()
    else {
        panic!("tier 1 did not run");
    };
    assert!(success);
    assert_eq!(tests.len(), 1);
    assert!(recovery.is_none());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, TIER1_ARGS.join(" "));
    assert_eq!(calls[0].1, snapshot.display().to_string());
}

#[test]
fn a_failed_run_that_left_a_snapshot_is_put_back() {
    let dir = scratch("put-back");
    let snapshot = dir.join("hardware-snapshot.json");
    fs::write(&snapshot, "{}").unwrap();
    let (tier, calls) = cli(
        &snapshot,
        VecDeque::from([(ran(false, CUT_SHORT), false), (ran(true, RESTORED), true)]),
    );
    let CliTier::Ran { recovery, .. } = tier.unwrap() else {
        panic!("tier 1 did not run");
    };
    let recovery = recovery.expect("a recovery");
    assert!(recovery.restored, "{recovery:?}");
    assert!(
        recovery.detail.contains(&snapshot.display().to_string()),
        "{}",
        recovery.detail
    );
    assert!(
        recovery.detail.contains("put back pan 3 tilt -2 zoom 40"),
        "{}",
        recovery.detail
    );
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, RESTORE_ARGS.join(" "));
    assert_eq!(calls[1].1, snapshot.display().to_string());
}

#[test]
fn a_restore_that_fails_says_how_to_retry() {
    let dir = scratch("retry");
    let snapshot = dir.join("hardware-snapshot.json");
    fs::write(&snapshot, "{}").unwrap();
    let (tier, _) = cli(
        &snapshot,
        VecDeque::from([
            (ran(false, CUT_SHORT), false),
            (ran(false, NOT_RESTORED), false),
        ]),
    );
    let CliTier::Ran { recovery, .. } = tier.unwrap() else {
        panic!("tier 1 did not run");
    };
    let recovery = recovery.expect("a recovery");
    assert!(!recovery.restored);
    let detail = &recovery.detail;
    assert!(detail.contains("camera did not answer"), "{detail}");
    assert!(
        detail.contains(&format!("{SNAPSHOT_VAR}={}", snapshot.display())),
        "{detail}"
    );
    assert!(detail.contains("restore_from_snapshot"), "{detail}");
}

#[test]
fn a_restore_that_passes_but_keeps_the_snapshot_has_not_put_it_back() {
    let dir = scratch("kept");
    let snapshot = dir.join("hardware-snapshot.json");
    fs::write(&snapshot, "{}").unwrap();
    let (tier, _) = cli(
        &snapshot,
        VecDeque::from([(ran(false, CUT_SHORT), false), (ran(true, RESTORED), false)]),
    );
    let CliTier::Ran { recovery, .. } = tier.unwrap() else {
        panic!("tier 1 did not run");
    };
    assert!(!recovery.expect("a recovery").restored);
}

#[test]
fn a_failed_run_without_a_snapshot_needs_no_restore() {
    let dir = scratch("none");
    let snapshot = dir.join("hardware-snapshot.json");
    let (tier, calls) = cli(&snapshot, VecDeque::from([(ran(false, CUT_SHORT), false)]));
    let CliTier::Ran { recovery, .. } = tier.unwrap() else {
        panic!("tier 1 did not run");
    };
    assert!(recovery.is_none());
    assert_eq!(calls.len(), 1);
}

#[test]
fn a_passing_run_is_not_restored() {
    // A passing run puts the camera back itself; the snapshot is its own.
    let dir = scratch("passing");
    let snapshot = dir.join("hardware-snapshot.json");
    fs::write(&snapshot, "{}").unwrap();
    let (tier, calls) = cli(&snapshot, VecDeque::from([(ran(true, PASSED), false)]));
    assert!(tier.is_ok());
    assert_eq!(calls.len(), 1);
}

#[test]
fn a_cargo_that_cannot_run_is_an_error() {
    let dir = scratch("no-cargo");
    let (tier, _) = cli(&dir.join("hardware-snapshot.json"), VecDeque::new());
    assert!(tier.is_err());
}

#[test]
fn a_restore_that_cannot_run_is_recorded_not_lost() {
    let dir = scratch("restore-cannot-run");
    let snapshot = dir.join("hardware-snapshot.json");
    fs::write(&snapshot, "{}").unwrap();
    // Only tier 1's run is scripted, so the restore's cargo fails to run.
    let (tier, calls) = cli(&snapshot, VecDeque::from([(ran(false, CUT_SHORT), false)]));
    let CliTier::Ran {
        tests, recovery, ..
    } = tier.unwrap()
    else {
        panic!("tier 1 did not run");
    };
    assert_eq!(tests.len(), 2);
    let recovery = recovery.expect("a recovery");
    assert!(!recovery.restored);
    assert!(
        recovery.detail.contains("no more runs"),
        "{}",
        recovery.detail
    );
    assert!(
        recovery.detail.contains(SNAPSHOT_VAR),
        "{}",
        recovery.detail
    );
    assert_eq!(calls.len(), 2);
}
