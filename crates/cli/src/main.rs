//! `camctl`: list, inspect and drive UVC camera controls from the shell.

mod commands;
mod duration;
mod exit;
mod explain;
mod saved;
mod select;
mod values;

use std::ffi::OsStr;
use std::io::{self, IsTerminal as _, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use camctl_core::identity::UsbIdentity;
use camctl_core::quirks::quirks;
use camctl_uvc::{Camera, Control, Transport};
use clap::builder::{PossibleValue, TypedValueParser};
use clap::{CommandFactory as _, Parser, Subcommand};
use clap_complete::Shell;
use serde_json::json;

use crate::commands::SetRequest;
use crate::select::{Candidate, Selector};

/// Shown after the long help (`camctl --help`).
const AFTER_HELP: &str = "\
Choosing a camera (-c, --camera):
  0, 1, ...     by index, as `camctl list` numbers them
  3564:fef9     by USB vendor and product ID, in hex
  0x00122400    by USB location, as `camctl list` shows it
  tiny          by part of the name, in any case
  Without -c, camctl uses the first camera.

Directions:
  `point` takes and prints degrees right and up from centre, the same for
  every camera. `get pan-tilt` and `set pan-tilt` use the camera's own
  numbers, and some cameras (OBSBOT) turn left for a positive pan, so on
  those the two disagree in the sign of the pan.

JSON (--json):
  list      [{\"index\", \"name\", \"vendor_id\", \"product_id\", \"location\"}]
            IDs are 4 hex digits, location is 0x and 8 hex digits
  controls  [{\"key\", \"name\", \"value\", \"min\", \"max\", \"step\", \"default\", \"error\"}]
  get       {\"key\", \"name\", \"value\", \"min\", \"max\", \"step\", \"default\", \"error\"}
            values are strings in the form `set` takes, null when unreported
  formats   [{\"format\", \"width\", \"height\", \"fps\"}]
  set       the `get` object for the value read back; \"error\" says why
            a read-back failed. Not with --for
  point     {\"right\", \"up\", \"zoom\"}, numbers or null: where the camera
            points, or with RIGHT UP the aim sent
  Other commands refuse --json.

";

#[derive(Parser)]
#[command(
    name = "camctl",
    version,
    about = "Control UVC cameras: zoom, pan, tilt, exposure and more",
    after_long_help = format!("{AFTER_HELP}{}", exit::HELP),
)]
struct Cli {
    /// The camera: an index from `camctl list`, part of its name, its USB
    /// VID:PID in hex (3564:fef9) or its USB location (0x00122400).
    /// Default: the first.
    #[arg(short, long, global = true, value_name = "CAMERA")]
    camera: Option<Selector>,
    /// Print JSON (list, controls, formats, get, set and point); see
    /// --help for the shapes.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List connected UVC cameras.
    List,
    #[command(flatten)]
    Camera(CameraCommand),
    /// Write the camera's raw USB configuration descriptor to stdout.
    ///
    /// For test fixtures: `camctl dump-descriptor > camera.bin`. camctl
    /// will not write it to a terminal.
    DumpDescriptor,
    /// Print a shell completion script.
    ///
    /// For example `camctl completions zsh > _camctl`, or
    /// `camctl completions fish > ~/.config/fish/completions/camctl.fish`.
    Completions {
        /// The shell.
        shell: Shell,
    },
}

#[derive(Subcommand)]
enum CameraCommand {
    /// Show every supported control with its value and range.
    Controls,
    /// Show the streaming formats and frame rates.
    Formats,
    /// Read one control, printed in the form `set` takes.
    ///
    /// pan-tilt is in the camera's own numbers: an OBSBOT turns left for a
    /// positive pan. `point` with no arguments prints right and up.
    Get {
        /// The control.
        #[arg(value_parser = ControlParser)]
        control: Control,
    },
    /// Set one control, or change it with --by.
    ///
    /// For example `set zoom 40`, `set zoom --by -5` or `set pan-tilt
    /// -20,5`. A value outside the camera's range is refused, naming the
    /// range. pan-tilt is in the camera's own numbers: an OBSBOT turns left
    /// for a positive pan (`point` is always right and up).
    ///
    /// The *-move controls keep moving until sent a zero direction (for
    /// example `set pan-tilt-move 0,0,0,0`), unless --for sends that stop
    /// itself.
    Set {
        /// The control.
        #[arg(value_parser = ControlParser)]
        control: Control,
        /// The value, in the form `get` prints; with --by, the change.
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// Change a numeric control by VALUE instead of setting it to
        /// VALUE (`set zoom --by 10`, `set zoom --by -5`), stopping at the
        /// ends of its range.
        #[arg(long)]
        by: bool,
        /// For a *-move control: move for this long, then send the stop
        /// (300ms, 2s). Without it the camera keeps moving.
        #[arg(long = "for", value_name = "DURATION", value_parser = duration::parse)]
        duration: Option<Duration>,
    },
    /// Point the camera right and up, or print where it points.
    ///
    /// RIGHT and UP are degrees from centre, the same for every camera,
    /// unlike pan-tilt, which uses the camera's own pan sign. With no
    /// arguments, print where the camera points, as `right R up U zoom Z`.
    /// An aim outside the camera's range is refused.
    Point {
        /// Degrees right of centre (negative is left).
        #[arg(allow_negative_numbers = true, requires = "up")]
        right: Option<String>,
        /// Degrees up from centre (negative is down).
        #[arg(allow_negative_numbers = true)]
        up: Option<String>,
        /// Turn by RIGHT and UP from where the camera points, stopping at
        /// the ends of its range.
        #[arg(long, requires = "right")]
        by: bool,
    },
    /// Centre the camera and zoom all the way out.
    Home,
    /// Put the camera to sleep, facing the desk.
    ///
    /// Pan centred and the lens tilted down as far as the camera obeys.
    /// Zoom is left alone. A Tiny 2 Lite then enters its own sleep, and
    /// stays there until an app opens its video.
    Sleep,
    /// Wake the camera, back to where camctl.app last had it.
    ///
    /// Sends the pan, tilt and zoom camctl.app saved for this camera, or
    /// centres it with zoom left alone when the app saved none. A Tiny 2
    /// Lite in its own sleep ignores this. It wakes when an app opens its
    /// video.
    Wake,
}

/// Reads a control key, and lists every key in `--help` and completions.
#[derive(Debug, Clone, Copy)]
struct ControlParser;

impl TypedValueParser for ControlParser {
    type Value = Control;

    fn parse_ref(
        &self,
        cmd: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Control, clap::Error> {
        let keys = clap::builder::PossibleValuesParser::new(possible_controls());
        let key = keys.parse_ref(cmd, arg, value)?;
        Control::from_key(&key)
            .ok_or_else(|| clap::Error::new(clap::error::ErrorKind::InvalidValue).with_cmd(cmd))
    }

    fn possible_values(&self) -> Option<Box<dyn Iterator<Item = PossibleValue> + '_>> {
        Some(Box::new(possible_controls()))
    }
}

fn possible_controls() -> impl Iterator<Item = PossibleValue> {
    Control::ALL.into_iter().map(|c| {
        let help = match c {
            Control::PanTiltAbsolute => "Pan and tilt, degrees, the camera's own sign".to_owned(),
            _ => c.to_string(),
        };
        PossibleValue::new(c.key()).help(help)
    })
}

fn main() -> ExitCode {
    // Exit quietly when the reader goes away (`camctl controls | head`)
    // instead of panicking on a broken pipe.
    // SAFETY: restoring the default disposition of SIGPIPE at startup, before
    // any other thread exists.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    // Usage errors exit 2 and --help exits 0, as `exit::HELP` says.
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("camctl: {e:#}");
            ExitCode::from(exit::exit_for(&e).code())
        }
    }
}

/// The commands that print JSON with `--json`, as its usage error names
/// them.
const JSON_COMMANDS: &str = "list, controls, formats, get, set and point";

/// A usage error for `--json` on a command with nothing to print as JSON:
/// `home`, `sleep`, `wake`, a timed move (`set --for`), `completions` and
/// `dump-descriptor`. Checked before any camera is opened.
fn check_json(cli: &Cli) -> Result<()> {
    if !cli.json {
        return Ok(());
    }
    let command = match &cli.command {
        Command::List
        | Command::Camera(
            CameraCommand::Controls
            | CameraCommand::Formats
            | CameraCommand::Get { .. }
            | CameraCommand::Set { duration: None, .. }
            | CameraCommand::Point { .. },
        ) => return Ok(()),
        Command::Camera(CameraCommand::Set {
            duration: Some(_), ..
        }) => "set --for",
        Command::Camera(CameraCommand::Home) => "home",
        Command::Camera(CameraCommand::Sleep) => "sleep",
        Command::Camera(CameraCommand::Wake) => "wake",
        Command::Completions { .. } => "completions",
        Command::DumpDescriptor => "dump-descriptor",
    };
    Err(exit::usage(format!(
        "--json applies only to {JSON_COMMANDS}; {command} has no JSON output"
    )))
}

fn run(cli: Cli) -> Result<()> {
    check_json(&cli)?;
    let mut stdout = io::stdout().lock();
    match cli.command {
        Command::List => list(cli.json, &mut stdout),
        Command::Completions { shell } => {
            completions(shell, &mut stdout);
            Ok(())
        }
        Command::DumpDescriptor => {
            refuse_terminal(stdout.is_terminal())?;
            let info = pick(cli.camera.as_ref())?;
            stdout.write_all(&info.configuration_descriptor()?)?;
            stdout.flush()?;
            Ok(())
        }
        Command::Camera(command) => {
            let info = pick(cli.camera.as_ref())?;
            let cam = info.open()?;
            let selector = cli.camera.as_ref().map(ToString::to_string);
            let saved =
                || saved::read_defaults().and_then(|d| saved::pose_for(&d, info.identity()));
            drive(
                &cam,
                info.identity(),
                command,
                &Options {
                    json: cli.json,
                    selector: selector.as_deref(),
                },
                &mut Io {
                    out: &mut stdout,
                    pause: &mut std::thread::sleep,
                    hold: &mut hold,
                    saved: &saved,
                },
            )
        }
    }
}

/// The global options a camera command sees.
struct Options<'a> {
    json: bool,
    /// The `--camera` argument, to repeat in suggested commands.
    selector: Option<&'a str>,
}

/// Where a camera command writes, and how it waits.
struct Io<'a> {
    out: &'a mut dyn Write,
    /// The pause between a probe's retries.
    pause: &'a mut dyn FnMut(Duration),
    /// Wait out a timed move; false when Ctrl-C cut it short.
    hold: &'a mut dyn FnMut(Duration) -> bool,
    /// The pose camctl.app saved for this camera.
    saved: &'a dyn Fn() -> Option<camctl_core::pose::Pose>,
}

/// Run one camera command.
fn drive<T: Transport>(
    cam: &Camera<T>,
    identity: UsbIdentity,
    command: CameraCommand,
    options: &Options<'_>,
    io: &mut Io<'_>,
) -> Result<()> {
    let quirks = quirks(identity.vendor_id, identity.product_id);
    let json = options.json;
    match command {
        CameraCommand::Controls => commands::controls(cam, json, io.out),
        CameraCommand::Formats => commands::formats(cam, json, io.out),
        CameraCommand::Get { control } => commands::get(cam, control, json, io.out),
        CameraCommand::Set {
            control,
            value,
            by,
            duration,
        } => commands::set(
            cam,
            &SetRequest {
                control,
                value,
                by,
                duration,
            },
            json,
            options.selector,
            io.hold,
            io.out,
        ),
        CameraCommand::Point { right, up, by } => match (right, up) {
            (Some(right), Some(up)) => commands::point(
                cam,
                quirks,
                (number(&right, by)?, number(&up, by)?),
                by,
                json,
                io.pause,
                io.out,
            ),
            _ => commands::aim(cam, quirks, json, io.pause, io.out),
        },
        CameraCommand::Home => commands::home(cam, io.pause),
        CameraCommand::Sleep => commands::sleep(cam, quirks, io.pause),
        CameraCommand::Wake => commands::wake(cam, (io.saved)()),
    }
}

/// A `point` argument: degrees, with a leading `+` only for `--by`.
fn number(text: &str, by: bool) -> Result<f64> {
    let trimmed = text.trim();
    if !by && trimmed.starts_with('+') {
        return Err(exit::usage(format!(
            "point: {trimmed} is not an absolute aim; to turn by an amount, run `camctl point --by RIGHT UP`"
        )));
    }
    match trimmed.parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(v),
        _ => Err(exit::usage(format!(
            "point: {trimmed:?} is not a number of degrees"
        ))),
    }
}

/// The camera `--camera` picks.
fn pick(selector: Option<&Selector>) -> Result<camctl_usb::CameraInfo> {
    let mut cameras = camctl_usb::list_cameras()?;
    let index = {
        let names: Vec<_> = cameras.iter().map(camctl_usb::CameraInfo::name).collect();
        let candidates = candidates(&cameras, &names);
        select::select(selector, &candidates)?
    };
    Ok(cameras.swap_remove(index))
}

fn candidates<'a>(
    cameras: &[camctl_usb::CameraInfo],
    names: &'a [std::borrow::Cow<'_, str>],
) -> Vec<Candidate<'a>> {
    cameras
        .iter()
        .zip(names)
        .map(|(c, name)| Candidate {
            name,
            identity: c.identity(),
        })
        .collect()
}

/// `list`: the connected cameras, or nothing (and a note on stderr) when
/// there are none.
fn list(json: bool, out: &mut dyn Write) -> Result<()> {
    let cameras = camctl_usb::list_cameras()?;
    let names: Vec<_> = cameras.iter().map(camctl_usb::CameraInfo::name).collect();
    let candidates = candidates(&cameras, &names);
    if candidates.is_empty() && !json {
        eprintln!("no UVC cameras found");
    }
    write_list(&candidates, json, out)
}

fn write_list(cameras: &[Candidate<'_>], json: bool, out: &mut dyn Write) -> Result<()> {
    if json {
        let rows: Vec<_> = cameras
            .iter()
            .enumerate()
            .map(|(index, c)| {
                let id = c.identity;
                json!({
                    "index": index,
                    "name": c.name,
                    "vendor_id": format!("{:04x}", id.vendor_id),
                    "product_id": format!("{:04x}", id.product_id),
                    "location": format!("{:#010x}", id.location),
                })
            })
            .collect();
        writeln!(out, "{}", serde_json::Value::Array(rows))?;
    } else {
        for (i, c) in cameras.iter().enumerate() {
            writeln!(out, "{}", select::describe(i, c))?;
        }
    }
    Ok(())
}

/// `completions`: the shell's completion script.
fn completions(shell: Shell, out: &mut dyn Write) {
    clap_complete::generate(shell, &mut Cli::command(), "camctl", out);
}

/// `dump-descriptor` writes binary, which would garble a terminal.
fn refuse_terminal(is_terminal: bool) -> Result<()> {
    if is_terminal {
        return Err(exit::usage(
            "dump-descriptor writes binary; redirect it to a file, for example `camctl dump-descriptor > camera.bin`",
        ));
    }
    Ok(())
}

/// Set by the SIGINT handler while a timed move waits.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_signal: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Wait `duration`, or until Ctrl-C; false when interrupted. Ctrl-C is
/// caught only during the wait, so the move's stop is always sent.
fn hold(duration: Duration) -> bool {
    let handler = on_interrupt as extern "C" fn(libc::c_int);
    // SAFETY: the handler only stores to an atomic, which is
    // async-signal-safe, and has the signature signal(3) expects.
    unsafe {
        libc::signal(libc::SIGINT, handler as libc::sighandler_t);
    }
    let end = Instant::now() + duration;
    let finished = loop {
        if INTERRUPTED.load(Ordering::SeqCst) {
            break false;
        }
        let now = Instant::now();
        if now >= end {
            break true;
        }
        std::thread::sleep((end - now).min(Duration::from_millis(20)));
    };
    // SAFETY: restoring the default disposition of SIGINT.
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_DFL);
    }
    finished
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
