use clap::CommandFactory as _;

use super::*;

#[test]
fn the_command_line_definition_is_valid() {
    Cli::command().debug_assert();
}

fn parse(args: &[&str]) -> Task {
    let mut all = vec!["cargo xtask"];
    all.extend_from_slice(args);
    Cli::try_parse_from(all).unwrap().task
}

#[test]
fn tag_pushes_only_when_asked() {
    assert!(matches!(parse(&["tag"]), Task::Tag { push: false }));
    assert!(matches!(
        parse(&["tag", "--push"]),
        Task::Tag { push: true }
    ));
}

#[test]
fn commit_msg_takes_the_message_file() {
    assert!(matches!(
        parse(&["commit-msg", ".git/COMMIT_EDITMSG"]),
        Task::CommitMsg { file } if file == std::path::Path::new(".git/COMMIT_EDITMSG")
    ));
}

#[test]
fn pre_push_takes_the_hook_arguments() {
    assert!(matches!(
        parse(&["pre-push", "origin", "git@github.com:jamesainslie/camctl.git"]),
        Task::PrePush { remote: Some(r), url: Some(_) } if r == "origin"
    ));
    assert!(matches!(
        parse(&["pre-push"]),
        Task::PrePush {
            remote: None,
            url: None
        }
    ));
}

#[test]
fn app_builds_and_optionally_runs() {
    assert!(matches!(
        parse(&["app"]),
        Task::App {
            run: false,
            release: false
        }
    ));
    assert!(matches!(
        parse(&["app", "--run", "--release"]),
        Task::App {
            run: true,
            release: true
        }
    ));
}

#[test]
fn hardware_runs_both_tiers_unless_told_otherwise() {
    assert!(matches!(
        parse(&["hardware"]),
        Task::Hardware {
            only: None,
            report: None
        }
    ));
    assert!(matches!(
        parse(&["hardware", "--only", "cli", "--report", "out.md"]),
        Task::Hardware { only: Some(hardware::Tier::Cli), report: Some(r) }
            if r == std::path::Path::new("out.md")
    ));
    assert!(matches!(
        parse(&["hardware", "--only", "app"]),
        Task::Hardware {
            only: Some(hardware::Tier::App),
            ..
        }
    ));
    assert!(Cli::try_parse_from(["cargo xtask", "hardware", "--only", "both"]).is_err());
}
