# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
While the version is 0.x, a breaking change bumps the minor version and
anything else bumps the patch; see [docs/RELEASING.md](docs/RELEASING.md).

## [Unreleased]

### Added

- `camctl --json` prints JSON from `list`, `controls`, `formats`, `get`,
  `set` (the value read back) and `point` (where the camera points, or
  the aim it was sent), in shapes `camctl --help` documents. Commands
  with nothing to print, such as `home`, `sleep`, `wake` and
  `set --for`, refuse `--json` with a usage error instead of ignoring
  it.
- `camctl point` with no arguments prints where the camera points, in
  degrees right and up, and its zoom.
- `camctl set zoom --by 10` and `camctl point --by 5 0` change by an
  amount, stopping at the ends of the camera's range.
- `camctl set zoom-move 1,3 --for 500ms` moves for that long, up to an
  hour, and then sends the stop itself. The stop also goes out when
  Ctrl-C, `kill` or a closed terminal ends camctl at any point in the
  move, or a write fails part way.
- `-c` also picks a camera by part of its name, by `VID:PID` or by USB
  location. A camera whose whole name is given wins over others whose
  names contain it.
- `camctl completions <shell>`, and the Homebrew formula installs bash,
  zsh and fish completions.
- `camctl dump-descriptor` writes the camera's raw USB configuration
  descriptor, for test fixtures.
- Press `?` in the preview, or choose **Keyboard Shortcuts** in the menu
  bar menu, to see every key and gesture over the video. `?` or `Esc`
  hides them again, and the bar under the video mentions `?`. While they
  are shown, the other keys leave the camera alone, as clicks and
  scrolls do, and a key held when they open stops moving it. VoiceOver
  reads each row in words, such as "Left arrow: Pan left".
- The pad's buttons have tooltips naming what they do and their key,
  such as "Pan left (Left arrow)", and are labelled for VoiceOver.
  Pressing an arrow or zoom button with VoiceOver moves the camera one
  step that way.
- When camera access is off, the preview has an **Open Privacy
  Settings** button that opens the Camera pane of System Settings.
- On a trackpad, scrolling sideways pans and pinching zooms. Sideways
  scrolling follows the mirrored picture, and Shift makes it finer.
- `cargo xtask hardware` checks camctl on a real Tiny 2 Lite: it runs
  the CLI's hardware tests, then walks you through the app checks,
  judging each from the app's log, the camera's position and the app's
  wakeups where it can, and writes a Markdown report for the pull
  request.

### Changed

- `camctl set` refuses a value outside the camera's range and names the
  range, and when the camera refuses a write it says which automatic
  control holds it and how to release it, such as
  `camctl set focus-auto off`, with the camera quoted for the shell. A
  range the camera fails to answer for is an error, not skipped.
- `camctl set zoom +10` is refused with a hint to use `--by`, instead of
  setting 10.
- `camctl wake` returns the camera to the pan, tilt and zoom camctl.app
  saved for it, instead of to centre. A camera that cannot pan or tilt
  still gets its zoom back.
- `camctl` exits with distinct, documented codes: 2 for usage, 3 for no
  matching camera, 4 for an unsupported control or a rejected value, 5
  for a device or USB failure, and 130, 143 or 129 when Ctrl-C, SIGTERM
  or a closed terminal stops a timed move. `camctl list` with no cameras
  prints nothing and exits 0.
- `--help` lists every control key and says which commands use the
  camera's own pan sign (`get` and `set pan-tilt`) and which use right
  and up (`point`).
- The preview is mirrored, as a mirror or a video call shows you, so
  raising your right hand raises the hand on the right of the picture.
  Keys, the pad, drags and clicks follow the mirrored picture: pressing
  right, dragging right or clicking the right of the picture still
  brings what is on the right of the screen into view. A camera that
  cannot mirror its frames is shown as its lens sees it, with controls
  to match.
- Opening the camera, and rebuilding a stream that stalled, no longer
  holds up the window: the camera is set up off the main thread, and
  its USB controls are opened and read on a thread of their own.
- While the preview is hidden or paused, camctl no longer wakes every
  two seconds to read the camera's position. It reads it only while
  the preview streams.
- When camctl gives up reaching the camera's controls, the bar under
  the video says why and suggests Reconnect Camera, even if the
  controls never opened.
- `cargo xtask dist` refuses to start without a real signing identity,
  and `scripts/bundle.sh release` no longer falls back to an ad-hoc
  signature when the keychain has no Apple Development certificate. Only
  debug builds fall back to ad hoc.
- Listing the connected cameras no longer holds up the menu bar or the
  preview: camctl lists them on a background thread when the preview
  opens, when you pick a camera, and when cameras connect or
  disconnect. The Camera menu shows the list from the last change, so
  opening it never waits.

### Fixed

- The bar under the video fits a narrow window. Its hint pushed the
  pose readout and the Sleep button out of a window at its narrowest,
  and clipped the Sleep button even at the default width. The hint now
  starts with `? for shortcuts` and is cut short instead, and the zoom
  slider narrows when it must.
- camctl.app points the camera back where it was after the camera is
  plugged in again or wakes from its own sleep, rather than forgetting
  the pose. A Tiny 2 Lite runs a sweep of its own then that ignores the
  restored pose and ends at centre, and camctl read centre back and
  saved it, so every later launch restored centre too. For 20 seconds
  after it wakes, camctl now sends the pose again until the camera
  reads back there, unless you move it.
- A debug build of camctl.app no longer aborts when a camera is
  unplugged. Checking the disconnected device's class tripped objc2's
  message check, and the panic could not unwind through AppKit. A
  notification handler that panics now drops its event instead.
- After a pan, tilt or zoom the camera refused, the position readout
  goes back to where the camera points at once, instead of up to two
  seconds later.
- The menu bar icon no longer shows the camera as live after camctl
  gives up on a stream that sends no video.
- Switching to another camera, or closing the preview, while a camera is
  still opening cancels that open, so it no longer goes on to change the
  camera's video format afterwards.
- camctl changes one camera's format at a time, so two opens of the same
  camera can no longer leave it streaming a format neither asked for, or
  fail with a spurious format error. A camera stuck changing its format
  holds up only itself, so switching to another camera still works.
- Reconnect Camera, Sleep Camera and the Mac waking no longer act on
  the closing preview when you quit during a camera switch, and
  Reconnect Camera or choosing a camera while quitting no longer opens
  a new preview.
- While camctl rebuilds a stream that stalled, the menu bar icon no
  longer shows the camera as live and the window no longer shows the
  last frozen frame, and hiding the window or locking the screen
  meanwhile pauses the preview as it should.
- A camera that never finishes opening no longer leaves the preview
  saying it is starting forever: after 10 seconds it says the camera did
  not open and suggests Reconnect Camera. The Camera menu no longer
  checks a camera that failed to open, and a camera change that came
  while it was opening is looked at again.
- After you allow camera access, the preview says the camera is
  starting instead of still asking for access.
- A pan, tilt or zoom the camera refused before its first frame no
  longer saves the pose the camera reports while still in its own
  sleep, so the next launch does not point it at the floor. A write
  that timed out is no longer followed by a read that would time out
  too and drop the controls sooner.
- Switching cameras or closing the preview no longer cuts short a move
  just sent, such as Home's pan and zoom.
- Choosing Keyboard Shortcuts in the menu bar menu focuses the preview,
  so `Esc` closes the overlay.
- Choosing one camera and then another in quick succession always
  shows the one chosen last, even when listing the cameras for the
  first choice takes longer.
- A camera plugged in while the preview is still picking which camera
  to show is looked at again once it has picked, so the preview no
  longer stays on the built-in camera when the camera you chose arrives.

## [0.1.3] - 2026-10-29

### Added

- camctl remembers where each camera points. Pan, tilt and zoom are
  saved in its user defaults, per camera, while they change and on quit,
  and sent back whenever the camera may have reset itself: when camctl
  next opens it, after the camera reconnects or the Mac wakes, and when
  the preview resumes after a pause. A Tiny 2 Lite that dropped into its
  own sleep no longer wakes wherever it settled.

## [0.1.2] - 2026-10-22

### Added

- Choosing the camera. A **Camera** submenu in the menu bar menu lists
  the connected cameras, checks the one the preview shows, and switches
  the preview and its controls to another. The choice is remembered
  across launches; when the chosen camera is not connected, camctl falls
  back to the first USB camera.
- One camctl at a time. A second launch, of another copy or a fresh
  build, adds no menu bar icon: it asks the running camctl to show its
  preview and quits. The lock is
  `~/Library/Application Support/camctl/instance.lock`.
- **Reconnect Camera** in the menu bar menu closes the camera and opens it
  afresh.

### Changed

- The repository is public. `brew install --cask yaklabco/tap/camctl`
  needs no GitHub token, and the release workflow pushes to the tap
  with a deploy key scoped to it.
- Releases are Developer ID signed and notarized, so Gatekeeper opens a
  downloaded camctl and the camera permission survives updates. The
  release workflow refuses to publish without the signing and notary
  secrets, or an app that `scripts/verify-signed.sh` rejects. The cask no
  longer clears the download quarantine. Local releases can notarize with
  a keychain profile, `CAMCTL_NOTARY_PROFILE`.
- Quit stops the camera, then quits, and leaves within about 2 s even if
  the camera does not stop.
- The event log records why a request failed (for example
  `Zoom: SET_CUR failed: device disconnected`), cameras connected and
  disconnected, the Mac waking, and control reconnects.

### Fixed

- A camera that was unplugged, or that re-enumerated while the Mac slept,
  stayed lost until camctl restarted. The preview now follows the cameras
  and reopens on the chosen one, else the first USB camera, else the
  built-in camera. The shown camera gets about 4 s to come back before
  camctl falls back to another. A reopen camctl makes by itself does not
  bring the window forward or turn the camera on while the window is
  hidden, and a sleeping camera stays asleep.
- Pan, tilt and zoom stopped working when the USB control link died, after
  sleep or a re-enumeration. camctl now drops and reopens the link, with
  waits from 0.5 s doubling to 5 s and up to 8 tries, and also after every
  Mac wake. The bar says "reconnecting to the camera's controls…"
  meanwhile, and "controls lost · choose Reconnect Camera in the menu" if
  it gives up.
- Pending control writes are sent in the order of their latest request, so
  turning auto focus off and then setting a manual focus works within one
  batch.
- A camera that answers GET_RES or GET_DEF with a short or empty packet
  keeps the limits it did report.

## [0.1.1] - 2026-10-18

### Added

- Camera sleep. A **Sleep** button in the preview's bar, and **Sleep
  Camera** in the menu bar menu, turn the lens down and stop the preview.
  Zoom is left alone. **Wake** aims the camera back and resumes. On a
  Tiny 2 Lite this enters the camera's own sleep mode through the
  standard pan-tilt control.
- `camctl sleep` and `camctl wake` CLI commands: lens down with pan
  centred, and pan and tilt back to centre.
- Per-camera quirk: the Tiny 2 Lite's sleep tilt of -80 degrees, since it
  ignores tilts below about -84.
- Homebrew: a `camctl` cask (the app) and a `camctl-cli` formula in
  yaklabco/homebrew-tap, written by `cargo xtask homebrew` and pushed by
  the release workflow when `HOMEBREW_TAP_TOKEN` is set.

## [0.1.0] - 2026-10-17

### Added

- Menu bar app (`camctl.app`) with a custom template icon whose lens fills
  while the camera streams. Left click shows or hides the preview; right
  click opens a menu.
- Floating, always-on-top live preview window that draws camera frames
  zero-copy through GPUI's surface element, with a dark interface built on
  gpui-component.
- Smooth pan, tilt and zoom:
  - Hold arrow keys (Shift for fine moves, `+` and `-` to zoom).
  - Drag on the video like a joystick, or hold the buttons of an on-video
    pad.
  - Click a point to aim the camera at it, scroll to zoom, and press `H`
    to go home.
- Streaming only while the preview can be seen and the user is present.
  Hiding, covering or minimizing the window, the screen saver, and the
  lock screen all stop the camera and turn its light off.
- A stream liveness watchdog that restarts or rebuilds a stalled capture
  session and says plainly when the camera sends no video.
- Stream format policy that prefers raw YUY2 for small previews (no
  decoding), uses the smallest MJPEG mode that covers larger windows, caps
  previews at 30 fps, and never changes the format of a camera another app
  is using.
- Position sync every 2 seconds while idle, so the camera's own tracking
  does not throw off aiming.
- An event log of state changes at `~/Library/Logs/camctl/camctl.log`.
- `camctl` CLI:
  - `list`, `controls`, `formats`, `get`, `set`, `point` and `home`,
    covering every standard UVC 1.1 camera terminal and processing unit
    control the camera advertises.
  - `point` takes degrees right and up from centre on every camera.
- `camctl-uvc` library: UVC descriptor parsing, the control catalogue,
  checked wire encoding, and a transport-agnostic `Camera` API, tested
  against a real OBSBOT Tiny 2 Lite descriptor.
- Per-camera quirks: the OBSBOT pan direction and the Tiny 2 Lite's field
  of view for click-to-aim.
- `cargo xtask` task runner, CI on GitHub Actions, and changelog-driven
  releases that publish the signed app and the CLI.

[Unreleased]: https://github.com/jamesainslie/camctl/compare/v0.1.3...HEAD
[0.1.3]: https://github.com/jamesainslie/camctl/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/jamesainslie/camctl/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/jamesainslie/camctl/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/jamesainslie/camctl/releases/tag/v0.1.0
