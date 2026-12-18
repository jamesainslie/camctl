//! Held keys, pad buttons and drags, and the moves they make.
//!
//! Held input is kept in [`Held`] and combined into one [`Stick`] in
//! screen terms; a mirrored picture flips it into camera terms. One-shot
//! input (a click to aim, a scroll or pinch step, Home) moves the rig
//! directly. Every move goes to the camera through the pose keeper.
//!
//! [`SHORTCUTS`] lists every key the preview handles, for the overlay
//! that `?` shows.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use camctl_core::motion::{Motion, Stick, Targets, cover_offset, drag_stick, mirror_offset};
use gpui_kit::{
    Bounds, Context, KeyDownEvent, KeyUpEvent, Modifiers, ModifiersChangedEvent, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollDelta, ScrollWheelEvent, Task,
    Window,
};

use super::Preview;

/// How often held input advances the targets.
const TICK: Duration = Duration::from_millis(33);
/// Shift slows arrow-key moves to this fraction, for fine framing.
pub(super) const SLOW: f64 = 0.3;
/// Drag distance, in pixels, for full speed.
const DRAG_RADIUS: f64 = 140.0;
/// Pointer travel, in pixels, that turns a click into a drag.
const CLICK_SLOP: f64 = 5.0;
/// Zoom units per line of a scroll wheel.
const ZOOM_PER_LINE: f64 = 4.0;
/// Zoom units per pixel of a trackpad scroll.
const ZOOM_PER_PIXEL: f64 = 0.15;
/// Degrees of pan per line of sideways scroll, at the widest zoom.
const PAN_PER_LINE: f64 = 4.0;
/// Degrees of pan per pixel of sideways trackpad scroll, at the widest
/// zoom.
const PAN_PER_PIXEL: f64 = 0.1;
/// Zoom units per unit of trackpad magnification: a pinch that would
/// double the size of the picture zooms by this much.
const ZOOM_PER_PINCH: f64 = 50.0;
/// How long the click marker stays.
const MARKER_FOR: Duration = Duration::from_millis(600);

/// A key that moves the camera while held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum MoveKey {
    Left,
    Right,
    Up,
    Down,
    ZoomIn,
    ZoomOut,
}

impl MoveKey {
    /// The move for a key, by GPUI's name for it. `+` and `=` both zoom
    /// in, since `+` needs shift on many layouts.
    pub(super) fn from_key(key: &str) -> Option<MoveKey> {
        Some(match key {
            "left" => MoveKey::Left,
            "right" => MoveKey::Right,
            "up" => MoveKey::Up,
            "down" => MoveKey::Down,
            "=" | "+" => MoveKey::ZoomIn,
            "-" => MoveKey::ZoomOut,
            _ => return None,
        })
    }

    /// Add this key's full push, in screen terms, to `stick`.
    fn push(self, stick: &mut Stick) {
        match self {
            MoveKey::Left => stick.right -= 1.0,
            MoveKey::Right => stick.right += 1.0,
            MoveKey::Up => stick.up += 1.0,
            MoveKey::Down => stick.up -= 1.0,
            MoveKey::ZoomIn => stick.zoom_in += 1.0,
            MoveKey::ZoomOut => stick.zoom_in -= 1.0,
        }
    }

    /// This key's full push on its own, in screen terms: what its pad
    /// button holds.
    pub(super) fn stick(self) -> Stick {
        let mut stick = Stick::default();
        self.push(&mut stick);
        stick
    }
}

/// What a key does in the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyAction {
    /// Move while held.
    Move(MoveKey),
    /// Aim straight ahead, zoomed out.
    Home,
    /// Show or hide the shortcuts.
    Shortcuts,
    /// Hide the shortcuts.
    Close,
}

impl KeyAction {
    /// The action for a key, by GPUI's name for it. GPUI names a shifted
    /// symbol by the symbol it types, so `?` arrives as `?`.
    pub(super) fn from_key(key: &str) -> Option<KeyAction> {
        Some(match key {
            "h" | "0" => KeyAction::Home,
            "?" => KeyAction::Shortcuts,
            "escape" => KeyAction::Close,
            _ => KeyAction::Move(MoveKey::from_key(key)?),
        })
    }

    /// What this key does now: with the shortcuts shown (`shortcuts`) or
    /// not, and the camera `asleep` or not. The shortcuts can be read
    /// while asleep, and nothing else works then. While they are shown,
    /// only `?` and `Esc` act, as pointer input reaches nothing under the
    /// overlay either.
    pub(super) fn effect(self, shortcuts: bool, asleep: bool) -> KeyEffect {
        match self {
            KeyAction::Shortcuts => KeyEffect::ToggleShortcuts,
            KeyAction::Close if shortcuts => KeyEffect::HideShortcuts,
            KeyAction::Close => KeyEffect::Pass,
            _ if shortcuts => KeyEffect::Swallow,
            _ if asleep => KeyEffect::Pass,
            KeyAction::Home => KeyEffect::Home,
            KeyAction::Move(key) => KeyEffect::Move(key),
        }
    }
}

/// What a key press does now (see [`KeyAction::effect`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyEffect {
    /// Show or hide the shortcuts.
    ToggleShortcuts,
    /// Hide the shortcuts.
    HideShortcuts,
    /// Aim straight ahead, zoomed out.
    Home,
    /// Move while held.
    Move(MoveKey),
    /// The preview's key, but it does nothing now; nothing else gets it.
    Swallow,
    /// Not for the preview now; let it through.
    Pass,
}

/// What a row of the shortcuts is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Binds {
    /// These keys, by GPUI's names for them, do this.
    Keys(&'static [&'static str], KeyAction),
    /// Shift, held with a movement key.
    Shift,
}

/// One row of the shortcuts overlay.
#[derive(Debug, Clone, Copy)]
pub(super) struct Shortcut {
    /// The keys as drawn on keycaps.
    pub(super) caps: &'static [&'static str],
    /// The keys in words, for tooltips.
    pub(super) spoken: &'static str,
    /// What they do.
    pub(super) does: &'static str,
    pub(super) binds: Binds,
}

impl Shortcut {
    /// The row in words, for assistive technology: the keys as spoken and
    /// what they do, such as "Left arrow: Pan left".
    pub(super) fn label(&self) -> String {
        format!("{}: {}", self.spoken, self.does)
    }
}

/// A row of [`GESTURES`] in words, for assistive technology, such as
/// "Click: Aim at that point".
pub(super) fn gesture_label(what: &str, does: &str) -> String {
    format!("{what}: {does}")
}

/// Every key the preview handles, in the order the overlay lists them.
pub(super) const SHORTCUTS: &[Shortcut] = &[
    Shortcut {
        caps: &["←"],
        spoken: "Left arrow",
        does: "Pan left",
        binds: Binds::Keys(&["left"], KeyAction::Move(MoveKey::Left)),
    },
    Shortcut {
        caps: &["→"],
        spoken: "Right arrow",
        does: "Pan right",
        binds: Binds::Keys(&["right"], KeyAction::Move(MoveKey::Right)),
    },
    Shortcut {
        caps: &["↑"],
        spoken: "Up arrow",
        does: "Tilt up",
        binds: Binds::Keys(&["up"], KeyAction::Move(MoveKey::Up)),
    },
    Shortcut {
        caps: &["↓"],
        spoken: "Down arrow",
        does: "Tilt down",
        binds: Binds::Keys(&["down"], KeyAction::Move(MoveKey::Down)),
    },
    Shortcut {
        caps: &["Shift"],
        spoken: "Shift",
        does: "Hold with an arrow to move slowly, for fine framing",
        binds: Binds::Shift,
    },
    Shortcut {
        caps: &["+"],
        spoken: "+",
        does: "Zoom in",
        binds: Binds::Keys(&["+", "="], KeyAction::Move(MoveKey::ZoomIn)),
    },
    Shortcut {
        caps: &["-"],
        spoken: "-",
        does: "Zoom out",
        binds: Binds::Keys(&["-"], KeyAction::Move(MoveKey::ZoomOut)),
    },
    Shortcut {
        caps: &["H", "0"],
        spoken: "H or 0",
        does: "Home: straight ahead, zoomed out",
        binds: Binds::Keys(&["h", "0"], KeyAction::Home),
    },
    Shortcut {
        caps: &["?"],
        spoken: "?",
        does: "Show or hide these shortcuts",
        binds: Binds::Keys(&["?"], KeyAction::Shortcuts),
    },
    Shortcut {
        caps: &["Esc"],
        spoken: "Escape",
        does: "Hide these shortcuts",
        binds: Binds::Keys(&["escape"], KeyAction::Close),
    },
];

/// The mouse and trackpad, listed under the keys: what, and what it does.
pub(super) const GESTURES: &[(&str, &str)] = &[
    ("Drag", "Look around, faster the further you drag"),
    ("Click", "Aim at that point"),
    ("Scroll or pinch", "Zoom"),
    ("Scroll sideways", "Pan"),
];

/// The tooltip for a pad button that does `action`: what it does and its
/// key, such as "Pan left (Left arrow)".
pub(super) fn tip(action: KeyAction) -> String {
    SHORTCUTS
        .iter()
        .find(|row| matches!(row.binds, Binds::Keys(_, a) if a == action))
        .map_or_else(String::new, |row| format!("{} ({})", row.does, row.spoken))
}

/// What one scroll asks for: degrees to turn right, in view terms (the
/// camera's sign is applied later), and zoom units.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct ScrollMove {
    pub(super) right: f64,
    pub(super) zoom_in: f64,
}

/// The move for a scroll of `delta`. Up and down zoom; sideways pans the
/// way it would scroll a wide picture, so moving two fingers left brings
/// in what is to the right. A scroll moves along its main axis only, so a
/// slightly slanted swipe does not do both. Input is given on the
/// picture, so on a `mirrored` one sideways is flipped. `slow` (Shift)
/// slows panning, as it does for keys, and panning is finer the more the
/// picture is magnified (`zoom_factor`).
pub(super) fn scroll_move(
    delta: ScrollDelta,
    mirrored: bool,
    slow: bool,
    zoom_factor: f64,
) -> ScrollMove {
    let (x, y, pan_per, zoom_per) = match delta {
        ScrollDelta::Lines(p) => (f64::from(p.x), f64::from(p.y), PAN_PER_LINE, ZOOM_PER_LINE),
        ScrollDelta::Pixels(p) => (px_f64(p.x), px_f64(p.y), PAN_PER_PIXEL, ZOOM_PER_PIXEL),
    };
    if !(x.is_finite() && y.is_finite()) {
        return ScrollMove::default();
    }
    if y.abs() >= x.abs() {
        return ScrollMove {
            right: 0.0,
            zoom_in: y * zoom_per,
        };
    }
    let mut right = -x * pan_per / zoom_factor.max(1.0);
    if slow {
        right *= SLOW;
    }
    if mirrored {
        right = -right;
    }
    ScrollMove {
        right,
        zoom_in: 0.0,
    }
}

/// One fixed move: degrees to turn towards the camera's right and up (the
/// camera's pan sign is applied later), and zoom units.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Step {
    pub(super) right: f64,
    pub(super) up: f64,
    pub(super) zoom_in: f64,
}

/// The move a pad button makes when assistive technology presses it,
/// rather than holding it with the mouse: one line of scroll the way its
/// key moves. Input is given on the picture, so on a `mirrored` one
/// sideways is flipped, and turning is finer the more the picture is
/// magnified (`zoom_factor`), as for scrolling.
pub(super) fn nudge_step(key: MoveKey, mirrored: bool, zoom_factor: f64) -> Step {
    let stick = key.stick();
    let stick = if mirrored { stick.mirrored() } else { stick };
    let turn = PAN_PER_LINE / zoom_factor.max(1.0);
    Step {
        right: stick.right * turn,
        up: stick.up * turn,
        zoom_in: stick.zoom_in * ZOOM_PER_LINE,
    }
}

/// Zoom units for a pinch that magnifies by `delta` (0.1 is 10 percent
/// larger). Spreading the fingers zooms in.
pub(super) fn pinch_zoom(delta: f32) -> f64 {
    let delta = f64::from(delta);
    if delta.is_finite() {
        delta * ZOOM_PER_PINCH
    } else {
        0.0
    }
}

/// A press on the video that may become a drag.
#[derive(Debug, Clone, Copy)]
pub(super) struct Press {
    pub(super) start: Point<Pixels>,
    pub(super) dragging: bool,
    pub(super) stick: Stick,
}

/// Everything held down that moves the camera.
#[derive(Debug, Default)]
pub(super) struct Held {
    /// Movement keys held down.
    keys: BTreeSet<MoveKey>,
    /// Whether shift is down.
    slow: bool,
    /// An on-screen pad button held down.
    pub(super) button: Option<Stick>,
    /// A press on the video, which may be a drag.
    pub(super) press: Option<Press>,
}

impl Held {
    /// A movement key went down, with shift down (`slow`) or not.
    pub(super) fn press_key(&mut self, key: MoveKey, slow: bool) {
        self.slow = slow;
        self.keys.insert(key);
    }

    /// A movement key came up. Returns whether it was held.
    pub(super) fn release_key(&mut self, key: MoveKey) -> bool {
        self.keys.remove(&key)
    }

    /// Shift went down or up mid-hold.
    pub(super) fn set_slow(&mut self, slow: bool) {
        self.slow = slow;
    }

    /// Forget the keys: their key-ups may never come.
    pub(super) fn release_keys(&mut self) {
        self.keys.clear();
    }

    /// Let go of everything.
    pub(super) fn release_all(&mut self) {
        self.keys.clear();
        self.button = None;
        self.press = None;
    }

    /// The held inputs as one stick, in screen terms: a drag wins, then a
    /// pad button, then the keyboard.
    pub(super) fn screen_stick(&self) -> Stick {
        if let Some(press) = self.press.filter(|p| p.dragging) {
            return press.stick;
        }
        if let Some(button) = self.button {
            return button;
        }
        let mut stick = Stick::default();
        for key in &self.keys {
            key.push(&mut stick);
        }
        // Shift slows aiming only: `+` itself needs shift on many layouts.
        if self.slow {
            stick.right *= SLOW;
            stick.up *= SLOW;
        }
        stick
    }
}

/// Input state that is not the camera's.
pub(super) struct Input {
    pub(super) held: Held,
    /// Whether held motion is advancing, and when it last did.
    pub(super) ticking: bool,
    last_tick: Instant,
    /// Where the user last clicked to aim, shown briefly.
    pub(super) marker: Option<Point<Pixels>>,
    marker_task: Option<Task<()>>,
    /// Where the video is in the window, recorded as it is drawn.
    pub(super) video_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Whether the keyboard shortcuts are shown over the video.
    pub(super) shortcuts: bool,
}

impl Input {
    /// Nothing held.
    pub(super) fn new() -> Self {
        Input {
            held: Held::default(),
            ticking: false,
            last_tick: Instant::now(),
            marker: None,
            marker_task: None,
            video_bounds: Rc::new(Cell::new(Bounds::default())),
            shortcuts: false,
        }
    }

    /// Show the shortcuts over the video, and let go of everything held:
    /// a key held while pressing `?` must not go on moving the camera
    /// behind the overlay, whose keys and pointer input reach nothing.
    pub(super) fn open_shortcuts(&mut self) {
        self.shortcuts = true;
        self.held.release_all();
    }
}

/// Command, Control or Option: the key belongs to a shortcut, not to us.
fn is_shortcut(m: Modifiers) -> bool {
    m.platform || m.control || m.alt
}

fn px_f64(p: Pixels) -> f64 {
    f64::from(f32::from(p))
}

impl Preview {
    // --- Motion -------------------------------------------------------------

    /// Send targets the rig has already moved to.
    fn send(&mut self, targets: Targets, cx: &mut Context<Self>) {
        let fx = self.keeper.send(targets, Instant::now());
        let _ = self.run_effects(fx, cx);
    }

    /// The held inputs as one stick in camera terms. Input is given on the
    /// picture, so on a mirrored picture right means the camera's left.
    pub(super) fn held_stick(&self) -> Stick {
        let stick = self.input.held.screen_stick();
        if self.stream.mirrored {
            stick.mirrored()
        } else {
            stick
        }
    }

    fn update_stick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stick = self.held_stick();
        let Some(motion) = self.keeper.motion_mut() else {
            return;
        };
        motion.set_stick(stick);
        if motion.is_active() && !self.input.ticking {
            self.input.ticking = true;
            self.input.last_tick = Instant::now();
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(TICK).await;
                    let more = this.update_in(cx, Preview::tick).unwrap_or(false);
                    if !more {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// One step of held motion. Returns whether to keep ticking.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let now = Instant::now();
        let dt = (now - self.input.last_tick).as_secs_f64().min(0.1);
        self.input.last_tick = now;
        let Some(motion) = self.keeper.motion_mut() else {
            self.input.ticking = false;
            return false;
        };
        let targets = motion.tick(dt);
        let more = motion.is_active();
        if let Some(t) = targets {
            self.send(t, cx);
            if t.zoom.is_some() {
                self.sync_slider(window, cx);
            }
            cx.notify();
        }
        if !more {
            self.input.ticking = false;
        }
        more
    }

    /// Let go of everything held, and stop the camera moving.
    pub(super) fn release_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.held.release_all();
        self.update_stick(window, cx);
    }

    /// Move the zoom slider to the rig's zoom.
    pub(super) fn sync_slider(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(slider), Some(rig)) = (&self.zoom, self.keeper.rig()) {
            slider.show(rig.zoom, window, cx);
        }
    }

    /// The slider moved.
    pub(super) fn zoom_to(&mut self, zoom: f64, cx: &mut Context<Self>) {
        if self.keeper.is_asleep() {
            return;
        }
        let Some(motion) = self.keeper.motion_mut() else {
            return;
        };
        let delta = zoom - motion.rig().zoom;
        if let Some(z) = motion.zoom_by(delta) {
            self.send(
                Targets {
                    pan_tilt: None,
                    zoom: Some(z),
                },
                cx,
            );
            cx.notify();
        }
    }

    fn zoom_by(&mut self, delta: f64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(motion) = self.keeper.motion_mut() else {
            return;
        };
        if let Some(z) = motion.zoom_by(delta) {
            self.send(
                Targets {
                    pan_tilt: None,
                    zoom: Some(z),
                },
                cx,
            );
            self.sync_slider(window, cx);
            cx.notify();
        }
    }

    /// Point the camera straight ahead, zoomed out.
    pub(super) fn home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(motion) = self.keeper.motion_mut() else {
            return;
        };
        motion.home();
        let r = *motion.rig();
        self.input.held.release_keys();
        self.input.held.button = None;
        let targets = Targets {
            pan_tilt: self.keeper.can_aim().then_some((r.pan, r.tilt)),
            zoom: self.keeper.can_zoom().then_some(r.zoom),
        };
        self.send(targets, cx);
        self.sync_slider(window, cx);
        cx.notify();
    }

    /// Turn the camera to centre the point clicked at `position`. The
    /// camera's continuous autofocus then refocuses on what is now centred.
    fn aim_at(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let bounds = self.input.video_bounds.get();
        let (fw, fh) = self.stream.frame.as_ref().map_or((16.0, 9.0), |f| {
            let (w, h) = f.size();
            #[expect(clippy::cast_precision_loss, reason = "frame sizes fit in f64")]
            (w as f64, h as f64)
        });
        let view = (px_f64(bounds.size.width), px_f64(bounds.size.height));
        let point = (
            px_f64(position.x - bounds.origin.x),
            px_f64(position.y - bounds.origin.y),
        );
        let Some(offset) = cover_offset(view, (fw, fh), point) else {
            return;
        };
        let (x, y) = if self.stream.mirrored {
            mirror_offset(offset)
        } else {
            offset
        };
        let Some(motion) = self.keeper.motion_mut() else {
            return;
        };
        if let Some(aim) = motion.aim_at(x, y, fw / fh) {
            self.send(
                Targets {
                    pan_tilt: Some(aim),
                    zoom: None,
                },
                cx,
            );
            self.input.marker = Some(position);
            // Replacing the task cancels the previous marker's timer.
            self.input.marker_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(MARKER_FOR).await;
                let _ = this.update(cx, |this, cx| {
                    this.input.marker = None;
                    cx.notify();
                });
            }));
            cx.notify();
        }
    }

    // --- Input ----------------------------------------------------------------

    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = &event.keystroke.modifiers;
        if is_shortcut(*modifiers) {
            return;
        }
        let Some(action) = KeyAction::from_key(event.keystroke.key.as_str()) else {
            return;
        };
        let key = match action.effect(self.input.shortcuts, self.keeper.is_asleep()) {
            KeyEffect::Pass => return,
            KeyEffect::ToggleShortcuts => {
                if !event.is_held {
                    if self.input.shortcuts {
                        self.hide_shortcuts(cx);
                    } else {
                        self.open_shortcuts(window, cx);
                    }
                }
                cx.stop_propagation();
                return;
            }
            KeyEffect::HideShortcuts => {
                self.hide_shortcuts(cx);
                cx.stop_propagation();
                return;
            }
            KeyEffect::Swallow => {
                cx.stop_propagation();
                return;
            }
            KeyEffect::Home => {
                self.home(window, cx);
                cx.stop_propagation();
                return;
            }
            KeyEffect::Move(key) => key,
        };
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        self.input.held.press_key(key, modifiers.shift);
        self.update_stick(window, cx);
    }

    /// Show the keyboard shortcuts over the video, and focus the preview
    /// so its keys, Esc among them, reach it.
    pub fn show_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_shortcuts(window, cx);
        window.focus(&self.focus, cx);
    }

    /// Show the keyboard shortcuts, letting go of anything held so the
    /// camera stops (see [`Input::open_shortcuts`]).
    fn open_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.open_shortcuts();
        self.update_stick(window, cx);
        cx.notify();
    }

    /// Hide the keyboard shortcuts.
    pub(super) fn hide_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.input.shortcuts = false;
        cx.notify();
    }

    pub(super) fn on_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(key) = MoveKey::from_key(event.keystroke.key.as_str())
            && self.input.held.release_key(key)
        {
            self.update_stick(window, cx);
        }
    }

    /// macOS sends no key-up while Command is held, so drop held keys when
    /// a shortcut modifier goes down; and follow Shift mid-hold.
    pub(super) fn on_modifiers(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_shortcut(event.modifiers) {
            self.input.held.release_keys();
        }
        self.input.held.set_slow(event.modifiers.shift);
        self.update_stick(window, cx);
    }

    pub(super) fn on_video_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        if self.keeper.is_asleep() {
            return;
        }
        self.input.held.press = Some(Press {
            start: event.position,
            dragging: false,
            stick: Stick::default(),
        });
    }

    /// Steers a drag, wherever in the window the pointer is.
    pub(super) fn on_drag_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut press) = self.input.held.press else {
            return;
        };
        if event.pressed_button.is_none() {
            // Released somewhere we did not hear about.
            self.input.held.press = None;
            self.update_stick(window, cx);
            return;
        }
        let dx = px_f64(event.position.x - press.start.x);
        let dy = px_f64(event.position.y - press.start.y);
        if !press.dragging && dx.hypot(dy) > CLICK_SLOP && self.keeper.can_aim() {
            press.dragging = true;
        }
        if press.dragging {
            press.stick = drag_stick(dx, dy, DRAG_RADIUS);
            self.input.held.press = Some(press);
            self.update_stick(window, cx);
        } else {
            self.input.held.press = Some(press);
        }
    }

    /// Any button released anywhere ends a drag or a pad press; a short
    /// press on the video is a click to aim.
    pub(super) fn on_release(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_button = self.input.held.button.take().is_some();
        let press = self.input.held.press.take();
        match press {
            Some(p) if p.dragging => self.update_stick(window, cx),
            Some(_)
                if self.keeper.can_aim()
                    && self.input.video_bounds.get().contains(&event.position) =>
            {
                self.aim_at(event.position, cx);
            }
            _ => {}
        }
        if had_button {
            self.update_stick(window, cx);
        }
    }

    pub(super) fn on_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.keeper.is_asleep() {
            return;
        }
        let Some(factor) = self.keeper.motion().map(Motion::zoom_factor) else {
            return;
        };
        let step = scroll_move(
            event.delta,
            self.stream.mirrored,
            event.modifiers.shift,
            factor,
        );
        if step.zoom_in != 0.0 && self.keeper.can_zoom() {
            self.zoom_by(step.zoom_in, window, cx);
            cx.stop_propagation();
        }
        if step.right != 0.0 && self.keeper.can_aim() {
            self.turn_by(step.right, 0.0, cx);
            cx.stop_propagation();
        }
    }

    /// A trackpad pinch: spreading the fingers zooms in.
    pub(super) fn on_pinch(
        &mut self,
        event: &PinchEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = pinch_zoom(event.delta);
        if delta != 0.0 && self.keeper.can_zoom() && !self.keeper.is_asleep() {
            self.zoom_by(delta, window, cx);
            cx.stop_propagation();
        }
    }

    /// Turn `right` degrees towards the camera's right (negative for its
    /// left) and `up` degrees up (negative for down).
    fn turn_by(&mut self, right: f64, up: f64, cx: &mut Context<Self>) {
        let Some(motion) = self.keeper.motion_mut() else {
            return;
        };
        let rig = *motion.rig();
        let pan = rig.pan + rig.pan_direction.sign() * right;
        if let Some(aim) = motion.aim(pan, rig.tilt + up) {
            self.send(
                Targets {
                    pan_tilt: Some(aim),
                    zoom: None,
                },
                cx,
            );
            cx.notify();
        }
    }

    /// A pad button went down: move while it is held.
    pub(super) fn press_button(
        &mut self,
        stick: Stick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.held.button = Some(stick);
        self.update_stick(window, cx);
    }

    /// Assistive technology pressed the pad button for `key`, which it
    /// cannot hold: move one fixed step that way (see [`nudge_step`]).
    pub(super) fn nudge(&mut self, key: MoveKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.keeper.is_asleep() || self.input.shortcuts {
            return;
        }
        let Some(factor) = self.keeper.motion().map(Motion::zoom_factor) else {
            return;
        };
        let step = nudge_step(key, self.stream.mirrored, factor);
        if step.zoom_in != 0.0 && self.keeper.can_zoom() {
            self.zoom_by(step.zoom_in, window, cx);
        }
        if (step.right != 0.0 || step.up != 0.0) && self.keeper.can_aim() {
            self.turn_by(step.right, step.up, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use camctl_core::motion::Stick;
    use gpui_kit::{ScrollDelta, point, px};

    use super::{
        Binds, GESTURES, Held, Input, KeyAction, KeyEffect, MoveKey, PAN_PER_LINE, PAN_PER_PIXEL,
        Press, SHORTCUTS, SLOW, ScrollMove, Shortcut, Step, ZOOM_PER_LINE, ZOOM_PER_PINCH,
        ZOOM_PER_PIXEL, gesture_label, nudge_step, pinch_zoom, scroll_move, tip,
    };

    #[test]
    fn keys_do_what_they_say_with_the_shortcuts_hidden() {
        let cases = [
            (KeyAction::Shortcuts, KeyEffect::ToggleShortcuts),
            (KeyAction::Close, KeyEffect::Pass),
            (KeyAction::Home, KeyEffect::Home),
            (
                KeyAction::Move(MoveKey::Left),
                KeyEffect::Move(MoveKey::Left),
            ),
            (
                KeyAction::Move(MoveKey::ZoomIn),
                KeyEffect::Move(MoveKey::ZoomIn),
            ),
        ];
        for (action, want) in cases {
            assert_eq!(action.effect(false, false), want, "{action:?}");
        }
    }

    #[test]
    fn with_the_shortcuts_shown_only_question_mark_and_escape_act() {
        // Like a click or scroll on the overlay, a movement key must not
        // aim or zoom the camera behind it; it is kept from anything else.
        let cases = [
            (KeyAction::Shortcuts, KeyEffect::ToggleShortcuts),
            (KeyAction::Close, KeyEffect::HideShortcuts),
            (KeyAction::Home, KeyEffect::Swallow),
            (KeyAction::Move(MoveKey::Left), KeyEffect::Swallow),
            (KeyAction::Move(MoveKey::Up), KeyEffect::Swallow),
            (KeyAction::Move(MoveKey::ZoomOut), KeyEffect::Swallow),
        ];
        for asleep in [false, true] {
            for (action, want) in cases {
                assert_eq!(action.effect(true, asleep), want, "{action:?} {asleep}");
            }
        }
    }

    #[test]
    fn asleep_only_the_shortcuts_keys_act() {
        assert_eq!(
            KeyAction::Shortcuts.effect(false, true),
            KeyEffect::ToggleShortcuts
        );
        assert_eq!(KeyAction::Home.effect(false, true), KeyEffect::Pass);
        assert_eq!(
            KeyAction::Move(MoveKey::Down).effect(false, true),
            KeyEffect::Pass
        );
    }

    #[test]
    fn opening_the_shortcuts_lets_go_of_everything_held() {
        // A key held while pressing ? would otherwise keep moving the
        // camera behind the overlay, its key-up swallowed or never sent.
        let mut input = Input::new();
        input.held.press_key(MoveKey::Right, false);
        input.held.button = Some(stick(0.0, 0.0, 1.0));
        input.open_shortcuts();
        assert!(input.shortcuts);
        assert_eq!(input.held.screen_stick(), Stick::default());
        assert!(input.held.button.is_none());
    }

    #[test]
    fn a_nudge_moves_one_line_the_way_its_key_does() {
        let cases = [
            (MoveKey::Left, step(-PAN_PER_LINE, 0.0, 0.0)),
            (MoveKey::Right, step(PAN_PER_LINE, 0.0, 0.0)),
            (MoveKey::Up, step(0.0, PAN_PER_LINE, 0.0)),
            (MoveKey::Down, step(0.0, -PAN_PER_LINE, 0.0)),
            (MoveKey::ZoomIn, step(0.0, 0.0, ZOOM_PER_LINE)),
            (MoveKey::ZoomOut, step(0.0, 0.0, -ZOOM_PER_LINE)),
        ];
        for (key, want) in cases {
            assert_eq!(nudge_step(key, false, 1.0), want, "{key:?}");
        }
    }

    #[test]
    fn a_nudge_follows_the_mirrored_picture_sideways_only() {
        assert_eq!(
            nudge_step(MoveKey::Left, true, 1.0),
            step(PAN_PER_LINE, 0.0, 0.0)
        );
        assert_eq!(
            nudge_step(MoveKey::Up, true, 1.0),
            step(0.0, PAN_PER_LINE, 0.0)
        );
        assert_eq!(
            nudge_step(MoveKey::ZoomIn, true, 1.0),
            step(0.0, 0.0, ZOOM_PER_LINE)
        );
    }

    #[test]
    fn a_nudge_turns_less_when_zoomed_in_but_zooms_the_same() {
        assert_eq!(
            nudge_step(MoveKey::Right, false, 2.0),
            step(PAN_PER_LINE / 2.0, 0.0, 0.0)
        );
        assert_eq!(
            nudge_step(MoveKey::Down, false, 4.0),
            step(0.0, -PAN_PER_LINE / 4.0, 0.0)
        );
        assert_eq!(
            nudge_step(MoveKey::ZoomOut, false, 4.0),
            step(0.0, 0.0, -ZOOM_PER_LINE)
        );
        assert_eq!(
            nudge_step(MoveKey::Left, false, 0.0),
            step(-PAN_PER_LINE, 0.0, 0.0),
            "a zoom factor below 1 counts as 1"
        );
    }

    fn step(right: f64, up: f64, zoom_in: f64) -> Step {
        Step { right, up, zoom_in }
    }

    #[test]
    fn shortcut_rows_are_named_in_words_for_assistive_technology() {
        let labels: Vec<String> = SHORTCUTS.iter().map(Shortcut::label).collect();
        assert_eq!(labels[0], "Left arrow: Pan left");
        assert!(labels.contains(&"Escape: Hide these shortcuts".to_owned()));
        assert!(labels.contains(&"H or 0: Home: straight ahead, zoomed out".to_owned()));
        for label in &labels {
            for glyph in ["←", "→", "↑", "↓", "Esc:"] {
                assert!(!label.contains(glyph), "{label:?} has {glyph:?}");
            }
        }
    }

    #[test]
    fn gesture_rows_are_named_by_what_and_what_it_does() {
        let (what, does) = GESTURES[0];
        assert_eq!(
            gesture_label(what, does),
            "Drag: Look around, faster the further you drag"
        );
    }

    fn stick(right: f64, up: f64, zoom_in: f64) -> Stick {
        Stick { right, up, zoom_in }
    }

    #[test]
    fn arrow_and_zoom_keys_map_to_moves_and_nothing_else_does() {
        let cases = [
            ("left", Some(MoveKey::Left)),
            ("right", Some(MoveKey::Right)),
            ("up", Some(MoveKey::Up)),
            ("down", Some(MoveKey::Down)),
            ("=", Some(MoveKey::ZoomIn)),
            ("+", Some(MoveKey::ZoomIn)),
            ("-", Some(MoveKey::ZoomOut)),
            ("h", None),
            ("0", None),
            ("a", None),
            ("", None),
            ("Left", None),
        ];
        for (key, want) in cases {
            assert_eq!(MoveKey::from_key(key), want, "{key:?}");
        }
    }

    #[test]
    fn each_move_key_pushes_the_stick_its_own_way() {
        let cases = [
            (MoveKey::Left, stick(-1.0, 0.0, 0.0)),
            (MoveKey::Right, stick(1.0, 0.0, 0.0)),
            (MoveKey::Up, stick(0.0, 1.0, 0.0)),
            (MoveKey::Down, stick(0.0, -1.0, 0.0)),
            (MoveKey::ZoomIn, stick(0.0, 0.0, 1.0)),
            (MoveKey::ZoomOut, stick(0.0, 0.0, -1.0)),
        ];
        for (key, want) in cases {
            let mut held = Held::default();
            held.press_key(key, false);
            assert_eq!(held.screen_stick(), want, "{key:?}");
        }
    }

    #[test]
    fn opposite_keys_cancel_and_keys_combine() {
        let mut held = Held::default();
        held.press_key(MoveKey::Left, false);
        held.press_key(MoveKey::Right, false);
        held.press_key(MoveKey::Up, false);
        held.press_key(MoveKey::ZoomIn, false);
        assert_eq!(held.screen_stick(), stick(0.0, 1.0, 1.0));
        assert!(held.release_key(MoveKey::Right));
        assert!(!held.release_key(MoveKey::Right), "already up");
        assert_eq!(held.screen_stick(), stick(-1.0, 1.0, 1.0));
    }

    #[test]
    fn shift_slows_aiming_but_not_zoom() {
        let mut held = Held::default();
        held.press_key(MoveKey::Right, true);
        held.press_key(MoveKey::Down, true);
        held.press_key(MoveKey::ZoomOut, true);
        assert_eq!(held.screen_stick(), stick(SLOW, -SLOW, -1.0));
        held.set_slow(false);
        assert_eq!(held.screen_stick(), stick(1.0, -1.0, -1.0));
    }

    #[test]
    fn a_drag_beats_a_pad_button_which_beats_the_keys() {
        let mut held = Held::default();
        held.press_key(MoveKey::Left, false);
        held.button = Some(stick(0.0, 0.0, 1.0));
        assert_eq!(held.screen_stick(), stick(0.0, 0.0, 1.0));
        let drag = stick(0.5, 0.25, 0.0);
        held.press = Some(Press {
            start: point(px(0.0), px(0.0)),
            dragging: false,
            stick: drag,
        });
        assert_eq!(
            held.screen_stick(),
            stick(0.0, 0.0, 1.0),
            "a press is not a drag yet"
        );
        held.press = held.press.map(|p| Press {
            dragging: true,
            ..p
        });
        assert_eq!(held.screen_stick(), drag);
    }

    #[test]
    fn releasing_everything_leaves_the_stick_still() {
        let mut held = Held::default();
        held.press_key(MoveKey::Up, false);
        held.button = Some(stick(1.0, 0.0, 0.0));
        held.press = Some(Press {
            start: point(px(0.0), px(0.0)),
            dragging: true,
            stick: stick(1.0, 1.0, 0.0),
        });
        held.release_all();
        assert_eq!(held.screen_stick(), Stick::default());
    }

    #[test]
    fn a_shortcut_modifier_drops_the_held_keys() {
        let mut held = Held::default();
        held.press_key(MoveKey::Up, false);
        held.release_keys();
        assert_eq!(held.screen_stick(), Stick::default());
    }

    #[test]
    fn the_preview_handles_moves_home_and_the_shortcuts_keys() {
        let cases = [
            ("left", Some(KeyAction::Move(MoveKey::Left))),
            ("=", Some(KeyAction::Move(MoveKey::ZoomIn))),
            ("-", Some(KeyAction::Move(MoveKey::ZoomOut))),
            ("h", Some(KeyAction::Home)),
            ("0", Some(KeyAction::Home)),
            ("?", Some(KeyAction::Shortcuts)),
            ("escape", Some(KeyAction::Close)),
            ("/", None),
            ("a", None),
            ("H", None),
        ];
        for (key, want) in cases {
            assert_eq!(KeyAction::from_key(key), want, "{key:?}");
        }
    }

    #[test]
    fn every_key_in_the_shortcuts_does_what_its_row_says() {
        for row in SHORTCUTS {
            if let Binds::Keys(keys, action) = row.binds {
                assert!(!keys.is_empty(), "{:?} names no key", row.does);
                assert!(!row.caps.is_empty(), "{:?} shows no key", row.does);
                for key in keys {
                    assert_eq!(KeyAction::from_key(key), Some(action), "{key:?}");
                }
            }
        }
    }

    #[test]
    fn every_key_the_preview_handles_is_in_the_shortcuts() {
        let named = [
            "left",
            "right",
            "up",
            "down",
            "escape",
            "enter",
            "space",
            "tab",
            "backspace",
            "delete",
            "home",
            "end",
            "pageup",
            "pagedown",
        ];
        let printable = (b' '..=b'~').map(|c| char::from(c).to_string());
        for key in named.into_iter().map(str::to_owned).chain(printable) {
            if KeyAction::from_key(&key).is_some() {
                assert!(
                    SHORTCUTS.iter().any(
                        |row| matches!(row.binds, Binds::Keys(keys, _) if keys.contains(&key.as_str()))
                    ),
                    "{key:?} is handled but not listed"
                );
            }
        }
    }

    #[test]
    fn the_shortcuts_say_shift_is_for_fine_moves() {
        let shift = SHORTCUTS
            .iter()
            .find(|row| matches!(row.binds, Binds::Shift))
            .expect("a Shift row");
        assert_eq!(shift.caps, ["Shift"]);
    }

    #[test]
    fn pad_tips_name_the_move_and_its_key() {
        let cases = [
            (KeyAction::Move(MoveKey::Left), "Pan left (Left arrow)"),
            (KeyAction::Move(MoveKey::Right), "Pan right (Right arrow)"),
            (KeyAction::Move(MoveKey::Up), "Tilt up (Up arrow)"),
            (KeyAction::Move(MoveKey::Down), "Tilt down (Down arrow)"),
            (KeyAction::Move(MoveKey::ZoomIn), "Zoom in (+)"),
            (KeyAction::Move(MoveKey::ZoomOut), "Zoom out (-)"),
            (KeyAction::Home, "Home: straight ahead, zoomed out (H or 0)"),
        ];
        for (action, want) in cases {
            assert_eq!(tip(action), want, "{action:?}");
        }
    }

    #[test]
    fn a_pad_button_pushes_like_its_key() {
        for key in [
            MoveKey::Left,
            MoveKey::Right,
            MoveKey::Up,
            MoveKey::Down,
            MoveKey::ZoomIn,
            MoveKey::ZoomOut,
        ] {
            let mut held = Held::default();
            held.press_key(key, false);
            assert_eq!(key.stick(), held.screen_stick(), "{key:?}");
        }
    }

    fn pixels(x: f32, y: f32) -> ScrollDelta {
        ScrollDelta::Pixels(point(px(x), px(y)))
    }

    fn lines(x: f32, y: f32) -> ScrollDelta {
        ScrollDelta::Lines(point(x, y))
    }

    fn scroll(right: f64, zoom_in: f64) -> ScrollMove {
        ScrollMove { right, zoom_in }
    }

    #[test]
    fn scrolling_up_or_down_zooms() {
        assert_eq!(
            scroll_move(pixels(0.0, 10.0), false, false, 1.0),
            scroll(0.0, 10.0 * ZOOM_PER_PIXEL)
        );
        assert_eq!(
            scroll_move(lines(0.0, -1.0), false, false, 1.0),
            scroll(0.0, -ZOOM_PER_LINE)
        );
    }

    #[test]
    fn scrolling_sideways_pans_like_a_wide_picture() {
        // Content follows the fingers: moving them left brings in what is
        // to the right, so the camera turns right.
        assert_eq!(
            scroll_move(pixels(-10.0, 0.0), false, false, 1.0),
            scroll(10.0 * PAN_PER_PIXEL, 0.0)
        );
        assert_eq!(
            scroll_move(lines(1.0, 0.0), false, false, 1.0),
            scroll(-PAN_PER_LINE, 0.0)
        );
    }

    #[test]
    fn a_scroll_moves_only_along_its_main_axis() {
        assert_eq!(
            scroll_move(pixels(-10.0, 3.0), false, false, 1.0),
            scroll(10.0 * PAN_PER_PIXEL, 0.0)
        );
        assert_eq!(
            scroll_move(pixels(-3.0, 10.0), false, false, 1.0),
            scroll(0.0, 10.0 * ZOOM_PER_PIXEL)
        );
        assert_eq!(
            scroll_move(pixels(4.0, 4.0), false, false, 1.0),
            scroll(0.0, 4.0 * ZOOM_PER_PIXEL),
            "a tie zooms, as a plain wheel does"
        );
    }

    #[test]
    fn sideways_scrolling_follows_the_mirrored_picture() {
        assert_eq!(
            scroll_move(pixels(-10.0, 0.0), true, false, 1.0),
            scroll(-10.0 * PAN_PER_PIXEL, 0.0)
        );
        assert_eq!(
            scroll_move(pixels(0.0, 10.0), true, false, 1.0),
            scroll(0.0, 10.0 * ZOOM_PER_PIXEL),
            "zoom is the same either way"
        );
    }

    #[test]
    fn shift_slows_scroll_panning_but_not_zoom() {
        assert_eq!(
            scroll_move(pixels(-10.0, 0.0), false, true, 1.0),
            scroll(10.0 * PAN_PER_PIXEL * SLOW, 0.0)
        );
        assert_eq!(
            scroll_move(pixels(0.0, 10.0), false, true, 1.0),
            scroll(0.0, 10.0 * ZOOM_PER_PIXEL)
        );
    }

    #[test]
    fn scroll_panning_is_finer_when_zoomed_in() {
        assert_eq!(
            scroll_move(pixels(-10.0, 0.0), false, false, 2.0),
            scroll(5.0 * PAN_PER_PIXEL, 0.0)
        );
    }

    #[test]
    fn a_scroll_that_is_not_a_number_does_nothing() {
        assert_eq!(
            scroll_move(pixels(f32::NAN, 0.0), false, false, 1.0),
            scroll(0.0, 0.0)
        );
        assert_eq!(
            scroll_move(pixels(-10.0, 0.0), false, false, 0.0),
            scroll(10.0 * PAN_PER_PIXEL, 0.0),
            "a zoom factor below 1 counts as 1"
        );
    }

    #[test]
    fn pinching_out_zooms_in() {
        // Exact in f32, so the widening to f64 adds nothing.
        assert!((pinch_zoom(0.125) - 0.125 * ZOOM_PER_PINCH).abs() < 1e-9);
        assert!((pinch_zoom(-0.25) + 0.25 * ZOOM_PER_PINCH).abs() < 1e-9);
        assert!(pinch_zoom(f32::NAN).abs() < f64::EPSILON, "not a number");
        assert!(pinch_zoom(f32::INFINITY).abs() < f64::EPSILON, "infinite");
    }
}
