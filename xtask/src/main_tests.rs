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
