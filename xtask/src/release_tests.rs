use semver::Version;

use super::*;

const MAIN: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222";

fn ready(version: &Version) -> TagState<'_> {
    TagState {
        status: "",
        head: MAIN,
        origin_main: MAIN,
        version,
        has_notes: true,
        tag_exists: false,
    }
}

#[test]
fn a_clean_merged_release_is_tagged_with_its_version() {
    let version = Version::new(0, 2, 0);
    assert_eq!(tag_to_make(&ready(&version)).unwrap(), "v0.2.0");
}

#[test]
fn uncommitted_changes_block_the_tag() {
    let version = Version::new(0, 2, 0);
    let state = TagState {
        status: " M README.md",
        ..ready(&version)
    };
    let err = tag_to_make(&state).unwrap_err().to_string();
    assert!(err.contains("uncommitted changes"), "{err}");
    assert!(err.contains("README.md"), "{err}");
}

#[test]
fn only_the_tip_of_origin_main_is_tagged() {
    let version = Version::new(0, 2, 0);
    let state = TagState {
        head: OTHER,
        ..ready(&version)
    };
    let err = tag_to_make(&state).unwrap_err().to_string();
    assert!(err.contains("origin/main"), "{err}");
    assert!(err.contains("2222222") && err.contains("1111111"), "{err}");
}

#[test]
fn a_version_without_release_notes_is_not_tagged() {
    let version = Version::new(0, 2, 0);
    let state = TagState {
        has_notes: false,
        ..ready(&version)
    };
    let err = tag_to_make(&state).unwrap_err().to_string();
    assert!(err.contains("## [0.2.0]"), "{err}");
    assert!(err.contains("cargo xtask release"), "{err}");
}

#[test]
fn an_existing_tag_is_not_made_again() {
    let version = Version::new(0, 2, 0);
    let state = TagState {
        tag_exists: true,
        ..ready(&version)
    };
    let err = tag_to_make(&state).unwrap_err().to_string();
    assert!(err.contains("v0.2.0 already exists"), "{err}");
}
