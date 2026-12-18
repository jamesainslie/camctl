//! camctl's last error line must not change its exit status when stderr
//! has gone away, as it does when the terminal closes (SIGHUP) during a
//! timed move: the status still says why camctl stopped.

use std::os::fd::{FromRawFd as _, OwnedFd};
use std::process::{Command, ExitStatus, Stdio};

/// Run `camctl --json home`, which fails with a usage error (status 2)
/// before it looks for a camera, with `stderr` as its standard error.
fn usage_error_into(stderr: OwnedFd) -> ExitStatus {
    Command::new(env!("CARGO_BIN_EXE_camctl"))
        .args(["--json", "home"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr))
        .status()
        .expect("camctl should start")
}

#[test]
fn a_pipe_with_no_reader_does_not_kill_camctl() {
    let mut fds = [0; 2];
    // SAFETY: pipe(2) writes two descriptors into an array of two.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: pipe(2) just opened both, and nothing else owns them.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    // The reader went away with the terminal.
    drop(read);
    let status = usage_error_into(write);
    assert_eq!(status.code(), Some(2), "{status:?}");
}

#[test]
fn a_terminal_that_closed_does_not_make_camctl_panic() {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty(3) writes a descriptor into each pointer; the name,
    // termios and window size pointers may be null.
    let rc = unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0);
    // SAFETY: openpty(3) just opened both, and nothing else owns them.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    // The terminal window closed: writes to the slave now fail.
    drop(master);
    let status = usage_error_into(slave);
    assert_eq!(status.code(), Some(2), "{status:?}");
}
