use super::*;

fn ok(message: &str) {
    if let Err(e) = check(message) {
        panic!("{message:?} was rejected: {e}");
    }
}

fn rejected(message: &str) -> String {
    match check(message) {
        Ok(()) => panic!("{message:?} was accepted"),
        Err(e) => e,
    }
}

#[test]
fn conventional_subjects_pass() {
    ok("feat: remember each camera's pose");
    ok("fix(app): resume after a pause");
    ok("chore(release): v0.1.3");
    ok("chore(brew): update camctl to v0.1.3");
    ok("refactor(xtask)!: drop the old task names");
    ok("feat!: a breaking change without a scope");
    ok("build(deps): bump nusb from 0.1 to 0.2");
}

#[test]
fn every_conventional_type_is_known() {
    for kind in TYPES {
        ok(&format!("{kind}: something"));
        ok(&format!("{kind}(core): something"));
    }
}

#[test]
fn the_body_and_comments_are_not_the_subject() {
    ok(
        "# Please enter the commit message for your changes.\n\nfix(uvc): parse every descriptor\n\nThe body can say anything: it is not checked.\n# a comment\n",
    );
}

#[test]
fn merges_reverts_and_autosquash_commits_pass() {
    ok("Merge branch 'main' into feature");
    ok("Merge pull request #12 from yaklabco/fix");
    ok("Merge remote-tracking branch 'origin/main'");
    ok("Revert \"feat(app): mirror the preview\"\n\nThis reverts commit abc.");
    ok("fixup! feat(app): mirror the preview");
    ok("squash! fix(core): clamp the zoom");
    ok("amend! fix(core): clamp the zoom");
}

#[test]
fn an_empty_message_is_left_to_git() {
    ok("");
    ok("# only comments\n\n");
}

#[test]
fn a_subject_without_a_type_is_rejected() {
    let err = rejected("Mirror the preview and make the controls follow it");
    assert!(err.contains("type(scope)!: summary"), "{err}");
    assert!(err.contains("feat"), "{err}");
}

#[test]
fn an_unknown_type_is_rejected() {
    let err = rejected("feature(app): mirror the preview");
    assert!(err.contains("\"feature\""), "{err}");
}

#[test]
fn types_are_lower_case() {
    rejected("Fix(app): resume after a pause");
}

#[test]
fn a_malformed_scope_is_rejected() {
    rejected("fix(): empty scope");
    rejected("fix(app: unclosed scope");
    rejected("fix(the app): a space in the scope");
}

#[test]
fn the_summary_follows_a_colon_and_one_space() {
    rejected("fix(app) resume after a pause");
    rejected("fix(app):resume after a pause");
    rejected("fix(app): ");
    rejected("fix(app):  two spaces");
}
