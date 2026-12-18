//! How `camctl` ends: its exit codes, and the errors that carry them.
//!
//! Commands fail with [`anyhow::Error`]. [`exit_for`] walks the error's
//! chain for the first cause it knows: a [`Fail`] raised by the CLI itself,
//! a [`CameraError`], a [`UsbError`] or a value that did not parse.

use std::fmt;
use std::io::{self, Write as _};

use camctl_usb::UsbError;
use camctl_uvc::{CameraError, ParseValueError, TransportError, ValueError};

/// Why `camctl` stopped, as its exit status says. `--help` lists the codes
/// ([`HELP`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Any other failure, such as output that could not be written.
    Failure,
    /// The command line is wrong: an unknown control, a value in the
    /// wrong form, options that do not go together.
    Usage,
    /// No connected camera matches `--camera`, or none is connected.
    NoCamera,
    /// The camera lacks the control, or the value is outside its range
    /// or refused by the camera.
    Rejected,
    /// The camera or the USB link failed: a timeout, a disconnect, an
    /// answer that makes no sense.
    Device,
    /// Ctrl-C (SIGINT) stopped a timed move, after camctl sent the stop.
    Interrupted,
    /// SIGTERM stopped a timed move, after camctl sent the stop.
    Terminated,
    /// SIGHUP (the terminal closed) stopped a timed move, after camctl
    /// sent the stop.
    HungUp,
}

impl Exit {
    /// The process exit status.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Exit::Failure => 1,
            Exit::Usage => 2,
            Exit::NoCamera => 3,
            Exit::Rejected => 4,
            Exit::Device => 5,
            Exit::HungUp => 129,
            Exit::Interrupted => 130,
            Exit::Terminated => 143,
        }
    }
}

/// A signal that ended a timed move, after camctl sent the stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// Ctrl-C (SIGINT).
    Interrupt,
    /// SIGTERM, as `kill` sends by default.
    Terminate,
    /// SIGHUP: the terminal closed.
    HangUp,
}

impl Signal {
    /// The exit status camctl ends with.
    #[must_use]
    pub const fn exit(self) -> Exit {
        match self {
            Signal::Interrupt => Exit::Interrupted,
            Signal::Terminate => Exit::Terminated,
            Signal::HangUp => Exit::HungUp,
        }
    }

    /// What happened, as the error line says it.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Signal::Interrupt => "interrupted",
            Signal::Terminate => "terminated",
            Signal::HangUp => "hung up",
        }
    }
}

/// The exit status section of `camctl --help`.
pub const HELP: &str = "\
Exit status:
  0    success
  1    any other failure, such as output that could not be written
  2    usage: an unknown command, control or option, or a value in the wrong form
  3    no camera: nothing connected, or nothing matches --camera
  4    rejected: the camera lacks the control, or the value is out of range or refused
  5    device: the camera or its USB link failed (timeout, disconnect, bad answer)
  129  hung up: the terminal closed during a timed move (camctl sends the stop first)
  130  interrupted: Ctrl-C during a timed move (camctl sends the stop first)
  143  terminated: SIGTERM during a timed move (camctl sends the stop first)";

/// An error the CLI raises itself, with the exit status it ends with.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Fail {
    /// The exit status.
    pub exit: Exit,
    /// What went wrong, for the user.
    pub message: String,
}

/// A usage error: the command line itself is wrong.
pub fn usage(message: impl Into<String>) -> anyhow::Error {
    fail(Exit::Usage, message)
}

/// No camera matches.
pub fn no_camera(message: impl Into<String>) -> anyhow::Error {
    fail(Exit::NoCamera, message)
}

/// The camera cannot take the value or lacks the control.
pub fn rejected(message: impl Into<String>) -> anyhow::Error {
    fail(Exit::Rejected, message)
}

/// A signal stopped the command, which exits as [`Signal::exit`] says.
pub fn signalled(signal: Signal, message: impl Into<String>) -> anyhow::Error {
    fail(signal.exit(), message)
}

/// Print `line` to stderr on camctl's way out. After the terminal has
/// closed, stderr may be a terminal that fails every write or a pipe with
/// no reader. Neither may cost camctl the exit status that says why it
/// stopped, so a failed write is ignored, and so is SIGPIPE from then on.
pub fn complain(line: impl fmt::Display) {
    // SAFETY: SIG_IGN installs no handler, so no code runs in a signal
    // context. camctl is about to exit, and nothing after this relies on
    // SIGPIPE ending it.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    // Nowhere is left to report a failure to: the exit status says it.
    let _ = writeln!(io::stderr(), "{line}");
}

fn fail(exit: Exit, message: impl Into<String>) -> anyhow::Error {
    Fail {
        exit,
        message: message.into(),
    }
    .into()
}

/// The exit status for `err`: that of the outermost cause in its chain
/// that says, or [`Exit::Failure`] when none does.
#[must_use]
pub fn exit_for(err: &anyhow::Error) -> Exit {
    err.chain()
        .find_map(|cause| {
            if let Some(f) = cause.downcast_ref::<Fail>() {
                Some(f.exit)
            } else if let Some(e) = cause.downcast_ref::<CameraError>() {
                Some(camera_exit(e))
            } else if let Some(e) = cause.downcast_ref::<UsbError>() {
                Some(usb_exit(e))
            } else if cause.downcast_ref::<ParseValueError>().is_some() {
                Some(Exit::Usage)
            } else {
                cause.downcast_ref::<ValueError>().map(value_exit)
            }
        })
        .unwrap_or(Exit::Failure)
}

fn camera_exit(e: &CameraError) -> Exit {
    match e {
        CameraError::Unsupported(_)
        | CameraError::Request {
            source: TransportError::Stall,
            ..
        } => Exit::Rejected,
        CameraError::Value(v) => value_exit(v),
        _ => Exit::Device,
    }
}

/// A short answer is the camera's fault; any other value error is a value
/// the camera's wire format cannot carry.
fn value_exit(e: &ValueError) -> Exit {
    match e {
        ValueError::Short { .. } => Exit::Device,
        _ => Exit::Rejected,
    }
}

fn usb_exit(e: &UsbError) -> Exit {
    match e {
        UsbError::NotFound(_) => Exit::NoCamera,
        _ => Exit::Device,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use camctl_core::identity::UsbIdentity;
    use camctl_uvc::{Control, RequestCode, Value};

    fn request(source: TransportError) -> CameraError {
        CameraError::Request {
            control: Control::FocusAbsolute,
            code: RequestCode::SetCur,
            source,
        }
    }

    #[test]
    fn codes_are_the_documented_ones() {
        for (exit, code) in [
            (Exit::Failure, 1),
            (Exit::Usage, 2),
            (Exit::NoCamera, 3),
            (Exit::Rejected, 4),
            (Exit::Device, 5),
            (Exit::HungUp, 129),
            (Exit::Interrupted, 130),
            (Exit::Terminated, 143),
        ] {
            assert_eq!(exit.code(), code);
            assert!(
                HELP.contains(&format!("\n  {code} ")),
                "{code} is not in the help"
            );
        }
    }

    #[test]
    fn the_cli_own_failures_keep_their_status() {
        assert_eq!(exit_for(&usage("bad")), Exit::Usage);
        assert_eq!(exit_for(&no_camera("none")), Exit::NoCamera);
        assert_eq!(exit_for(&rejected("no")), Exit::Rejected);
        for (signal, exit) in [
            (Signal::Interrupt, Exit::Interrupted),
            (Signal::Terminate, Exit::Terminated),
            (Signal::HangUp, Exit::HungUp),
        ] {
            assert_eq!(signal.exit(), exit);
            assert_eq!(exit_for(&signalled(signal, "stopped")), exit);
        }
    }

    #[test]
    fn each_signal_says_what_happened() {
        assert_eq!(Signal::Interrupt.words(), "interrupted");
        assert_eq!(Signal::Terminate.words(), "terminated");
        assert_eq!(Signal::HangUp.words(), "hung up");
    }

    #[test]
    fn a_stall_or_a_missing_control_is_a_rejection() {
        assert_eq!(
            exit_for(&request(TransportError::Stall).into()),
            Exit::Rejected
        );
        assert_eq!(
            exit_for(&CameraError::Unsupported(Control::Privacy).into()),
            Exit::Rejected
        );
    }

    #[test]
    fn silence_and_disconnects_are_device_errors() {
        assert_eq!(
            exit_for(&request(TransportError::Timeout).into()),
            Exit::Device
        );
        assert_eq!(
            exit_for(&request(TransportError::Disconnected).into()),
            Exit::Device
        );
        let short = CameraError::Value(ValueError::Short {
            expected: 2,
            got: 0,
        });
        assert_eq!(exit_for(&short.into()), Exit::Device);
    }

    #[test]
    fn a_value_the_wire_cannot_carry_is_a_rejection() {
        let wrong = CameraError::Value(ValueError::NotASwitch(7));
        assert_eq!(exit_for(&wrong.into()), Exit::Rejected);
    }

    #[test]
    fn a_value_in_the_wrong_form_is_a_usage_error() {
        let err = Value::parse(Control::ZoomAbsolute, "forty").unwrap_err();
        assert_eq!(exit_for(&err.into()), Exit::Usage);
    }

    #[test]
    fn usb_errors_map_by_kind() {
        let gone = UsbError::NotFound(UsbIdentity {
            location: 1,
            vendor_id: 2,
            product_id: 3,
        });
        assert_eq!(exit_for(&gone.into()), Exit::NoCamera);
    }

    #[test]
    fn context_does_not_hide_the_cause() {
        let err = anyhow::Error::from(request(TransportError::Stall)).context("setting focus");
        assert_eq!(exit_for(&err), Exit::Rejected);
        let err: anyhow::Result<()> = Err(request(TransportError::Timeout)).context("reading zoom");
        assert_eq!(exit_for(&err.unwrap_err()), Exit::Device);
    }

    #[test]
    fn anything_else_is_a_plain_failure() {
        let err = anyhow::Error::from(std::io::Error::other("disk full"));
        assert_eq!(exit_for(&err), Exit::Failure);
    }
}
