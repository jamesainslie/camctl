//! Held keys, pad buttons and drags, and the moves they make.
//!
//! Held input is kept in [`Held`] and combined into one [`Stick`] in
//! screen terms; a mirrored picture flips it into camera terms. One-shot
//! input (a click to aim, a scroll step, Home) moves the rig directly. Every
//! move goes to the camera through the pose keeper.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use camctl_core::motion::{Stick, Targets, cover_offset, drag_stick, mirror_offset};
use gpui_kit::{
    Bounds, Context, KeyDownEvent, KeyUpEvent, Modifiers, ModifiersChangedEvent, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollWheelEvent, Task, Window,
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
const ZOOM_PER_LINE: f64 = 4.0;
const ZOOM_PER_PIXEL: f64 = 0.15;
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
        }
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
        if self.keeper.is_asleep() || is_shortcut(*modifiers) {
            return;
        }
        let raw = event.keystroke.key.as_str();
        if raw == "h" || raw == "0" {
            self.home(window, cx);
            cx.stop_propagation();
            return;
        }
        let Some(key) = MoveKey::from_key(raw) else {
            return;
        };
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        self.input.held.press_key(key, modifiers.shift);
        self.update_stick(window, cx);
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
        let delta = match event.delta {
            ScrollDelta::Lines(p) => f64::from(p.y) * ZOOM_PER_LINE,
            ScrollDelta::Pixels(p) => px_f64(p.y) * ZOOM_PER_PIXEL,
        };
        if delta != 0.0 && self.keeper.can_zoom() && !self.keeper.is_asleep() {
            self.zoom_by(delta, window, cx);
            cx.stop_propagation();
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
}

#[cfg(test)]
mod tests {
    use camctl_core::motion::Stick;
    use gpui_kit::{point, px};

    use super::{Held, MoveKey, Press, SLOW};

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
}
