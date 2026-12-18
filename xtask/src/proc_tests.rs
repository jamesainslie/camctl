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

/// A reader that fails after `ok` bytes, as a broken pipe would.
struct Breaks {
    ok: &'static [u8],
}

impl std::io::Read for Breaks {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.ok.is_empty() {
            return Err(std::io::Error::other("pipe broke"));
        }
        let n = self.ok.len().min(buf.len());
        buf[..n].copy_from_slice(&self.ok[..n]);
        self.ok = &self.ok[n..];
        Ok(n)
    }
}

#[test]
fn tee_echoes_and_keeps_everything_read() {
    let mut echoed = Vec::new();
    let mut captured = Vec::new();
    tee(&mut &b"test a ... ok\n"[..], &mut echoed, &mut captured).unwrap();
    assert_eq!(echoed, b"test a ... ok\n");
    assert_eq!(captured, b"test a ... ok\n");
}

#[test]
fn tee_reports_a_read_error_after_keeping_what_came() {
    let mut captured = Vec::new();
    let err = tee(
        &mut Breaks { ok: b"partial" },
        &mut std::io::sink(),
        &mut captured,
    )
    .unwrap_err();
    assert_eq!(err.to_string(), "pipe broke");
    assert_eq!(captured, b"partial");
}

#[test]
fn a_child_whose_output_breaks_is_killed_and_reaped() {
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    let start = Instant::now();
    let err = finish(&mut child, Err(std::io::Error::other("pipe broke"))).unwrap_err();
    assert!(format!("{err:#}").contains("pipe broke"), "{err:#}");
    assert!(start.elapsed().as_secs() < 10, "it waited for sleep to end");
    // Reaped: the exit status is already known.
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn a_child_whose_output_ended_is_waited_for() {
    let mut child = Command::new("true").spawn().unwrap();
    assert!(finish(&mut child, Ok(())).unwrap().success());
}

#[test]
fn interrupts_are_caught_while_held_and_children_still_get_them() {
    use std::os::unix::process::ExitStatusExt as _;

    let held = Interrupts::catch().unwrap();
    assert!(!held.seen());
    // A child started now has SIGINT at its default, so Ctrl-C still
    // stops cargo and the tests.
    let status = Command::new("sh")
        .args(["-c", "kill -INT $$; sleep 5"])
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status}");
    // SAFETY: raise only sends a signal to this thread; the handler
    // `catch` installed is async-signal-safe.
    assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
    assert!(held.seen());
    drop(held);
}
