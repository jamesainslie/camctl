use super::*;

#[test]
fn annotations_escape_their_delimiters() {
    assert_eq!(escape_data("50% done\r\nnext"), "50%25 done%0D%0Anext");
    assert_eq!(
        escape_property("lint: rustfmt, clippy"),
        "lint%3A rustfmt%2C clippy"
    );
}

#[test]
fn every_failed_step_is_reported() {
    let err = all_passed(
        "lint",
        [Ok(()), Err(anyhow::anyhow!("a")), Err(anyhow::anyhow!("b"))],
    )
    .unwrap_err()
    .to_string();
    assert!(err.starts_with("2 lint step(s) failed"), "{err}");
    assert!(err.contains("- a") && err.contains("- b"), "{err}");
    assert!(all_passed("lint", [Ok(()), Ok(())]).is_ok());
}
