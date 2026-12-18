use super::*;

const A: &str = "1111111111111111111111111111111111111111";
const B: &str = "2222222222222222222222222222222222222222";
const ZERO: &str = "0000000000000000000000000000000000000000";

fn checks(paths: &[&str]) -> Checks {
    classify(paths.iter().copied())
}

#[test]
fn docs_alone_need_no_checks() {
    let c = checks(&["README.md", "docs/RELEASING.md", "LICENSE"]);
    assert_eq!(c, Checks::default());
    assert!(c.is_empty());
}

#[test]
fn nothing_pushed_needs_no_checks() {
    assert!(checks(&[]).is_empty());
}

#[test]
fn rust_inputs_need_the_rust_checks() {
    for path in [
        "crates/app/src/preview.rs",
        "xtask/src/main.rs",
        "build.rs",
        "Cargo.toml",
        "Cargo.lock",
        "crates/uvc/Cargo.toml",
        "rust-toolchain.toml",
        "clippy.toml",
        "deny.toml",
        "rustfmt.toml",
        ".cargo/config.toml",
        "scripts/bundle.sh",
        "scripts/camctl.entitlements",
        "crates/uvc/tests/fixtures/obsbot-tiny-2-lite-config.bin",
        "crates/app/assets/icon.svg",
        "xtask/templates/formula.rb",
    ] {
        let c = checks(&[path]);
        assert!(c.rust, "{path} should need the Rust checks");
        assert!(c.workspace, "{path} should need the workspace rules");
    }
}

#[test]
fn look_alikes_are_not_rust_inputs() {
    for path in [
        "docs/rust.md",
        "notes.rst",
        "CargoNotes.md",
        "crates/uvc/README.md",
        "xtask/NOTES.md",
        "my-scripts/x.sh",
    ] {
        assert!(!checks(&[path]).rust, "{path} is not a Rust input");
    }
}

#[test]
fn the_changelog_needs_only_the_workspace_rules() {
    let c = checks(&["CHANGELOG.md"]);
    assert_eq!(
        c,
        Checks {
            workspace: true,
            ..Checks::default()
        }
    );
}

#[test]
fn dependency_changes_need_cargo_deny() {
    for path in [
        "Cargo.toml",
        "Cargo.lock",
        "crates/core/Cargo.toml",
        "deny.toml",
    ] {
        assert!(checks(&[path]).dependencies, "{path}");
    }
    assert!(!checks(&["crates/core/src/lib.rs"]).dependencies);
}

#[test]
fn shell_scripts_and_hooks_need_shellcheck() {
    assert!(checks(&["scripts/bundle.sh"]).shell);
    let hooks = checks(&[".githooks/pre-push"]);
    assert!(hooks.shell);
    assert!(!hooks.rust);
}

#[test]
fn workflows_need_their_linters() {
    let c = checks(&[".github/workflows/checks.yml"]);
    assert!(c.workflows);
    assert!(!c.rust);
}

#[test]
fn tool_pins_need_the_tool_check() {
    assert!(checks(&["mise.toml"]).tools);
}

#[test]
fn any_rust_input_among_docs_needs_the_rust_checks() {
    assert!(checks(&["README.md", "crates/core/src/motion.rs"]).rust);
}

#[test]
fn all_is_every_check() {
    let all = Checks::all();
    assert!(all.rust && all.workspace && all.dependencies && all.shell && all.workflows);
    assert!(all.tools);
}

#[test]
fn updates_name_what_to_compare() {
    let stdin = format!("refs/heads/fix {A} refs/heads/fix {B}\n");
    assert_eq!(
        parse_updates(&stdin),
        Some(vec![Update {
            local: A.to_owned(),
            remote: Some(B.to_owned()),
        }])
    );
}

#[test]
fn a_new_branch_has_no_remote_commit() {
    let stdin = format!("refs/heads/new {A} refs/heads/new {ZERO}\n");
    assert_eq!(
        parse_updates(&stdin),
        Some(vec![Update {
            local: A.to_owned(),
            remote: None,
        }])
    );
}

#[test]
fn deleting_a_branch_needs_no_checks() {
    let stdin = format!("(delete) {ZERO} refs/heads/old {B}\n");
    assert_eq!(parse_updates(&stdin), Some(vec![]));
}

#[test]
fn several_updates_and_blank_lines() {
    let stdin =
        format!("refs/heads/a {A} refs/heads/a {B}\n\nrefs/tags/v1 {B} refs/tags/v1 {ZERO}\n");
    let updates = parse_updates(&stdin).unwrap();
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[1].remote, None);
}

#[test]
fn sha256_object_names_are_understood() {
    let local = "a".repeat(64);
    let remote = "b".repeat(64);
    let stdin = format!("refs/heads/x {local} refs/heads/x {remote}\n");
    assert_eq!(
        parse_updates(&stdin),
        Some(vec![Update {
            local,
            remote: Some(remote),
        }])
    );
}

#[test]
fn anything_unexpected_is_unsure() {
    assert_eq!(parse_updates("refs/heads/x abc refs/heads/x def\n"), None);
    assert_eq!(parse_updates(&format!("refs/heads/x {A}\n")), None);
    assert_eq!(
        parse_updates(&format!("refs/heads/x {A} refs/heads/x {B} extra\n")),
        None
    );
    assert_eq!(
        parse_updates(&format!(
            "refs/heads/x {} refs/heads/x {B}\n",
            "g".repeat(40)
        )),
        None
    );
}
