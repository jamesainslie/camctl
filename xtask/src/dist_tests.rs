use super::*;

#[test]
fn a_step_that_fails_at_first_is_tried_again() {
    let mut calls = 0;
    let result = retried(5, std::time::Duration::ZERO, || {
        calls += 1;
        if calls < 3 {
            anyhow::bail!("not yet");
        }
        Ok(calls)
    });
    assert_eq!(result.unwrap(), 3);
}

#[test]
fn a_step_that_keeps_failing_returns_its_last_error() {
    let mut calls = 0;
    let result: anyhow::Result<()> = retried(4, std::time::Duration::ZERO, || {
        calls += 1;
        anyhow::bail!("failure {calls}")
    });
    assert_eq!(calls, 4);
    assert_eq!(result.unwrap_err().to_string(), "failure 4");
}

fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        vars.iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| (*v).to_owned())
    }
}

#[test]
fn a_keychain_profile_notarizes_without_a_password_in_the_environment() {
    let vars = [
        ("CAMCTL_NOTARY_PROFILE", "camctl-notary"),
        ("APPLE_ID", "me@example.com"),
    ];
    assert_eq!(
        notary(env(&vars)),
        Some(Notary::Profile("camctl-notary".into()))
    );
}

#[test]
fn an_apple_id_needs_its_team_and_password() {
    let all = [
        ("APPLE_ID", "me@example.com"),
        ("APPLE_TEAM_ID", "TEAM123456"),
        ("APPLE_APP_PASSWORD", "abcd-efgh"),
    ];
    assert_eq!(
        notary(env(&all)),
        Some(Notary::AppleId {
            id: "me@example.com".into(),
            team: "TEAM123456".into(),
            password: "abcd-efgh".into(),
        })
    );
    let partial = [
        ("APPLE_ID", "me@example.com"),
        ("APPLE_TEAM_ID", "TEAM123456"),
    ];
    assert_eq!(notary(env(&partial)), None);
    let empty = [
        ("APPLE_ID", "me@example.com"),
        ("APPLE_TEAM_ID", "TEAM123456"),
        ("APPLE_APP_PASSWORD", ""),
    ];
    assert_eq!(notary(env(&empty)), None);
    assert_eq!(notary(env(&[("CAMCTL_NOTARY_PROFILE", "")])), None);
}

#[test]
fn no_credentials_means_no_notarization() {
    assert_eq!(notary(env(&[])), None);
}

#[test]
fn the_app_is_bundled_into_dist_unless_told_otherwise() {
    assert_eq!(bundled_app(None), Path::new("dist/camctl.app"));
    assert_eq!(
        bundled_app(Some(String::new())),
        Path::new("dist/camctl.app")
    );
    assert_eq!(
        bundled_app(Some("target/app".into())),
        Path::new("target/app/camctl.app")
    );
    assert_eq!(
        bundled_app(Some("/tmp/camctl".into())),
        Path::new("/tmp/camctl/camctl.app")
    );
}

#[test]
fn the_app_task_builds_debug_unless_asked_for_release() {
    assert_eq!(bundle_profile(false), "debug");
    assert_eq!(bundle_profile(true), "release");
}

const KEYCHAIN_WITH_DEVELOPMENT: &str = r#"  1) 0123456789ABCDEF0123456789ABCDEF01234567 "Apple Development: Name (TEAMID)"
     1 valid identities found
"#;

#[test]
fn a_release_signs_with_the_identity_it_is_given() {
    let id = "Developer ID Application: Name (TEAMID)";
    assert_eq!(release_identity(Some(id.to_owned()), "").unwrap(), id);
    assert_eq!(
        release_identity(Some(id.to_owned()), KEYCHAIN_WITH_DEVELOPMENT).unwrap(),
        id
    );
}

#[test]
fn a_release_falls_back_to_the_keychain_development_identity() {
    assert_eq!(
        release_identity(None, KEYCHAIN_WITH_DEVELOPMENT).unwrap(),
        "Apple Development"
    );
    assert_eq!(
        release_identity(Some(String::new()), KEYCHAIN_WITH_DEVELOPMENT).unwrap(),
        "Apple Development"
    );
}

#[test]
fn a_release_refuses_to_sign_ad_hoc() {
    let none = "     0 valid identities found\n";
    for (set, keychain) in [
        (None, none),
        (Some(String::new()), none),
        (Some("-".to_owned()), none),
        (Some("-".to_owned()), KEYCHAIN_WITH_DEVELOPMENT),
    ] {
        let err = release_identity(set.clone(), keychain)
            .expect_err("an ad-hoc release must be refused")
            .to_string();
        assert!(err.contains("CAMCTL_SIGN_IDENTITY"), "{set:?}: {err}");
    }
}
