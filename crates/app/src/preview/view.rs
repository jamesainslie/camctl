//! What the preview draws: the video (or why there is none), the pad that
//! appears over it, the keyboard shortcuts `?` shows, the zoom slider, and
//! the bar with the camera's pose and what the controls are doing.

use camctl_core::motion::Rig;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AccessibleAction, AnyElement, App, AppContext, Context, CursorStyle, DispatchPhase, Div,
    Entity, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, MouseMoveEvent,
    MouseUpEvent, ObjectFit, ParentElement, Render, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Window, canvas, div, hsla, px, surface,
};

use super::input::{GESTURES, KeyAction, MoveKey, SHORTCUTS, gesture_label, tip};
use super::link::{LinkStatus, hint};
use super::{Preview, Status};

/// Cell size of the on-video pad.
const PAD_CELL: f32 = 30.0;

/// System Settings, Privacy & Security, Camera.
const CAMERA_PRIVACY: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera";

/// A button for what to show with `status`, if any: its label and the URL
/// it opens. Denied camera access offers the camera privacy settings,
/// where the user can turn it back on.
fn settings_link(status: &Status) -> Option<(&'static str, &'static str)> {
    matches!(status, Status::Denied).then_some(("Open Privacy Settings", CAMERA_PRIVACY))
}

/// Whole degrees, without a "-0".
pub(super) fn degrees(v: f64) -> String {
    let rounded = v.round();
    format!("{}°", if rounded == 0.0 { 0.0 } else { rounded })
}

/// Pan in degrees for the readout, positive towards the right of the
/// picture: the camera's right, or its left when the picture is mirrored.
fn shown_pan(rig: &Rig, mirrored: bool) -> f64 {
    let right = rig.pan * rig.pan_direction.sign();
    if mirrored { -right } else { right }
}

/// The theme colours the preview draws with, copied out once per frame.
#[derive(Debug, Clone, Copy)]
struct Colors {
    foreground: Hsla,
    muted: Hsla,
    border: Hsla,
    background: Hsla,
    /// Behind keycaps.
    secondary: Hsla,
}

impl Colors {
    fn of(cx: &App) -> Self {
        let theme = cx.theme();
        Colors {
            foreground: theme.foreground,
            muted: theme.muted_foreground,
            border: theme.border,
            background: theme.background,
            secondary: theme.secondary,
        }
    }
}

/// The zoom slider, for a camera that zooms.
pub(super) struct ZoomSlider {
    state: Entity<SliderState>,
    _events: Subscription,
}

impl ZoomSlider {
    /// A slider over `rig`'s zoom range in steps of `step`, starting at its
    /// zoom, that zooms the camera as it moves.
    pub(super) fn new(rig: &Rig, step: f64, cx: &mut Context<Preview>) -> Self {
        let limits = rig.zoom_limits;
        let zoom = rig.zoom;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "zoom units are small integers"
        )]
        let state = cx.new(|_| {
            SliderState::new()
                .min(limits.min() as f32)
                .max(limits.max() as f32)
                .step(step as f32)
                .default_value(zoom as f32)
        });
        let events = cx.subscribe(&state, |this, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(v) | SliderEvent::Release(v)) = event;
            this.zoom_to(f64::from(v.start()), cx);
        });
        ZoomSlider {
            state,
            _events: events,
        }
    }

    /// Move the slider to `zoom` without zooming.
    pub(super) fn show(&self, zoom: f64, window: &mut Window, cx: &mut Context<Preview>) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "zoom units are small integers"
        )]
        let z = zoom as f32;
        self.state.update(cx, |s, cx| s.set_value(z, window, cx));
    }
}

impl Preview {
    /// What to show instead of video, if anything: an icon, a title and a
    /// line of detail.
    fn message(&self) -> Option<(IconName, &'static str, SharedString)> {
        if self.keeper.is_asleep()
            && matches!(
                self.status,
                Status::Paused(_) | Status::Failed(_) | Status::Starting
            )
        {
            return Some((IconName::Moon, "Asleep", self.pause_reason().into()));
        }
        Some(match &self.status {
            Status::Live => return None,
            Status::Starting => (IconName::Video, "Starting the camera", "".into()),
            Status::Paused(why) => (IconName::Video, "Paused", (*why).into()),
            Status::AskingPermission => (
                IconName::Camera,
                "Camera access",
                "Allow camctl to use the camera to see the preview.".into(),
            ),
            Status::Denied => (
                IconName::Camera,
                "Camera access is off",
                "Turn on camctl in System Settings, Privacy & Security, Camera.".into(),
            ),
            Status::NoCamera => (IconName::Video, "No camera connected", "".into()),
            Status::Failed(why) => (IconName::Video, "The camera did not start", why.clone()),
        })
    }

    /// A round pad button that moves as `key` does while held. The release
    /// is caught at window level by `on_release`. Assistive technology,
    /// which presses rather than holds, moves it one step instead; that is
    /// not a click handler, which would also fire after a mouse hold.
    fn hold_button(
        id: &'static str,
        icon: IconName,
        key: MoveKey,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let stick = key.stick();
        let preview = cx.weak_entity();
        pad_button(id, icon, tip(KeyAction::Move(key)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.press_button(stick, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                let _ = preview.update(cx, |this, cx| this.nudge(key, window, cx));
            })
    }

    /// Sleep while awake, Wake while asleep.
    fn sleep_button(&self, cx: &mut Context<Self>) -> Button {
        let (icon, label, tip) = if self.keeper.is_asleep() {
            (
                IconName::Sun,
                "Wake",
                "Aim the camera back and resume the preview",
            )
        } else {
            (
                IconName::Moon,
                "Sleep",
                "Point the camera down and stop the preview",
            )
        };
        Button::new("sleep")
            .ghost()
            .xsmall()
            .icon(icon)
            .label(label)
            .tooltip(tip)
            .on_click(cx.listener(|this, _, _, cx| this.toggle_sleep(cx)))
    }

    fn pad(&self, cx: &mut Context<Self>) -> Div {
        let gap = || div().size(px(PAD_CELL));
        h_flex()
            .gap_3()
            .items_center()
            .when(self.keeper.can_aim(), |this| {
                this.child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_0p5()
                                .child(gap())
                                .child(Self::hold_button(
                                    "up",
                                    IconName::ChevronUp,
                                    MoveKey::Up,
                                    cx,
                                ))
                                .child(gap()),
                        )
                        .child(
                            h_flex()
                                .gap_0p5()
                                .child(Self::hold_button(
                                    "left",
                                    IconName::ChevronLeft,
                                    MoveKey::Left,
                                    cx,
                                ))
                                .child(
                                    pad_button("home", IconName::LocateFixed, tip(KeyAction::Home))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.home(window, cx);
                                        })),
                                )
                                .child(Self::hold_button(
                                    "right",
                                    IconName::ChevronRight,
                                    MoveKey::Right,
                                    cx,
                                )),
                        )
                        .child(
                            h_flex()
                                .gap_0p5()
                                .child(gap())
                                .child(Self::hold_button(
                                    "down",
                                    IconName::ChevronDown,
                                    MoveKey::Down,
                                    cx,
                                ))
                                .child(gap()),
                        ),
                )
            })
            .when(self.keeper.can_zoom(), |this| {
                this.child(
                    v_flex()
                        .gap_0p5()
                        .child(Self::hold_button(
                            "zoom-in",
                            IconName::Plus,
                            MoveKey::ZoomIn,
                            cx,
                        ))
                        .child(Self::hold_button(
                            "zoom-out",
                            IconName::Minus,
                            MoveKey::ZoomOut,
                            cx,
                        )),
                )
            })
    }

    /// The keyboard shortcuts, over the video. A click outside the panel
    /// hides them, and nothing under them is aimed or zoomed.
    fn shortcuts(colors: Colors, cx: &mut Context<Self>) -> Stateful<Div> {
        let keys = SHORTCUTS.iter().enumerate().map(|(i, shortcut)| {
            overlay_row(
                format!("shortcut-{i}"),
                shortcut.label(),
                h_flex()
                    .gap_1()
                    .children(shortcut.caps.iter().map(|c| keycap(colors, c))),
                shortcut.does,
            )
        });
        let gestures = GESTURES.iter().enumerate().map(|(i, &(what, does))| {
            overlay_row(
                format!("gesture-{i}"),
                gesture_label(what, does),
                div().text_color(colors.muted).child(what),
                does,
            )
        });
        div()
            .id("shortcuts")
            .absolute()
            .inset_0()
            .p_3()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.6))
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    this.hide_shortcuts(cx);
                    cx.stop_propagation();
                }),
            )
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                v_flex()
                    .id("shortcuts-panel")
                    .role(Role::Dialog)
                    .aria_label("Keyboard Shortcuts")
                    .max_w(px(440.))
                    .max_h_full()
                    .overflow_y_scroll()
                    .p_4()
                    .gap_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .text_sm()
                    .text_color(colors.foreground)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .pb_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Keyboard Shortcuts"),
                    )
                    .children(keys)
                    .child(
                        overlay_text("gestures-heading", "Mouse and Trackpad")
                            .pt_2()
                            .pb_1()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .children(gestures)
                    .child(
                        overlay_text("shortcuts-footer", "Press ? or Esc to close")
                            .pt_2()
                            .text_xs()
                            .text_color(colors.muted),
                    ),
            )
    }

    /// The picture, or why there is none.
    fn picture(&self, colors: Colors) -> AnyElement {
        match (&self.stream.frame, self.message()) {
            (Some(frame), None) => surface(frame.clone().into_pixel_buffer())
                .object_fit(ObjectFit::Cover)
                .size_full()
                .into_any_element(),
            (_, message) => {
                let (icon, title, detail) =
                    message.unwrap_or((IconName::Video, "Starting the camera", "".into()));
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(colors.muted)
                    .child(Icon::new(icon).size_8())
                    .child(div().text_color(colors.foreground).child(title))
                    .child(div().text_sm().max_w(px(320.)).text_center().child(detail))
                    .children(settings_link(&self.status).map(|(label, url)| {
                        // Not a click on the video: nothing to aim at.
                        div()
                            .pt_1()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                Button::new("open-settings")
                                    .outline()
                                    .small()
                                    .label(label)
                                    .on_click(move |_, _, cx| cx.open_url(url)),
                            )
                    }))
                    .into_any_element()
            }
        }
    }

    /// The bar under the video: zoom, the pose readout, what the controls
    /// are doing, and Sleep. Shown once the controls have opened, or once
    /// they could not be opened, to say why.
    fn bar(&self, colors: Colors, cx: &mut Context<Self>) -> Option<Div> {
        let link = self.link.status();
        let motion = self.keeper.motion().map(|m| (*m.rig(), m.zoom_factor()));
        if motion.is_none() && !matches!(link, LinkStatus::GaveUp(_)) {
            return None;
        }
        let pose = motion.filter(|_| self.keeper.can_aim()).map(|(r, _)| {
            format!(
                "{}  {}",
                degrees(shown_pan(&r, self.stream.mirrored)),
                degrees(r.tilt)
            )
        });
        // In a narrow window the hint and the zoom group shrink, in
        // proportion to these weights times their widths, so the heavier
        // one all but gives way first; the readout and the Sleep button
        // keep their width. While the controls work the hint is only a
        // reminder, so it goes first; otherwise it says what is wrong and
        // the slider, which moves nothing then, goes first.
        let (hint_shrink, zoom_shrink) = if matches!(link, LinkStatus::Up) {
            (100., 1.)
        } else {
            (1., 100.)
        };
        let zoom = self.zoom.as_ref().zip(motion).map(|(zoom, (_, factor))| {
            h_flex()
                .flex_shrink(zoom_shrink)
                .min_w(px(0.))
                // Squeezed past its parts, it clips rather than overlapping.
                .overflow_hidden()
                .gap_2()
                .items_center()
                .child(Icon::new(IconName::ZoomIn).small())
                .child(
                    div()
                        .w(px(140.))
                        .min_w(px(56.))
                        .child(Slider::new(&zoom.state)),
                )
                .child(div().flex_none().child(format!("{factor:.1}×")))
        });
        let pose = pose.map(|pose| div().flex_none().child(pose));
        Some(
            h_flex()
                .h(px(36.))
                .px_3()
                .gap_3()
                .items_center()
                .border_t_1()
                .border_color(colors.border)
                .bg(colors.background)
                .text_xs()
                .text_color(colors.muted)
                .children(zoom)
                .child(div().flex_1())
                .children(pose)
                .when(!self.keeper.is_asleep(), |this| {
                    this.child(
                        div()
                            .flex_shrink(hint_shrink)
                            .min_w(px(0.))
                            .truncate()
                            .text_color(hsla(0., 0., 1., 0.35))
                            .child(hint(link)),
                    )
                })
                .child(div().flex_none().child(self.sleep_button(cx))),
        )
    }
}

/// A key as drawn in the shortcuts overlay.
fn keycap(colors: Colors, text: &'static str) -> Div {
    div()
        .min_w(px(22.))
        .h(px(20.))
        .px_1p5()
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .border_1()
        .border_color(colors.border)
        .bg(colors.secondary)
        .text_xs()
        .child(text)
}

/// A row of the shortcuts overlay: `keys` and what they do (`does`).
/// Plain text is not in the accessibility tree, so the row is one node
/// that says it all in words (`spoken`), the keys by name and not by
/// glyph. GPUI names a label node by its value, as it does its own text.
fn overlay_row(id: String, spoken: String, keys: Div, does: &'static str) -> Stateful<Div> {
    h_flex()
        .id(SharedString::from(id))
        .role(Role::Label)
        .aria_value(spoken)
        .gap_3()
        .items_center()
        .child(keys.w(px(120.)).flex_shrink_0())
        .child(does)
}

/// A line of text in the shortcuts overlay, given to assistive technology
/// as it reads.
fn overlay_text(id: &'static str, text: &'static str) -> Stateful<Div> {
    div().id(id).role(Role::Label).aria_value(text).child(text)
}

/// A round pad button, named `label` in its tooltip and to assistive
/// technology.
fn pad_button(id: &'static str, icon: IconName, label: String) -> Stateful<Div> {
    let label = SharedString::from(label);
    let tooltip = label.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .size(px(PAD_CELL))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(hsla(0., 0., 0., 0.5))
        .border_1()
        .border_color(hsla(0., 0., 1., 0.12))
        .text_color(hsla(0., 0., 1., 0.92))
        .cursor_pointer()
        .hover(|s| s.bg(hsla(0., 0., 0., 0.7)))
        .active(|s| s.bg(hsla(0., 0., 1., 0.28)))
        .child(Icon::new(icon).small())
}

impl Render for Preview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Colors::of(cx);
        let live = self.status == Status::Live;
        let interactive = self.keeper.motion().is_some() && !self.keeper.is_asleep();

        // Records where the video is (for click-to-aim) and listens for
        // releases and drag moves anywhere in the window (so a drag or pad
        // press always ends, even outside the video or with a modifier).
        let bounds_cell = self.input.video_bounds.clone();
        let weak = cx.weak_entity();
        let watcher = canvas(
            move |bounds, _, _| bounds_cell.set(bounds),
            move |_, (), window, _| {
                let up = weak.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = up.update(cx, |this, cx| this.on_release(event, window, cx));
                    }
                });
                let moved = weak.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = moved.update(cx, |this, cx| this.on_drag_move(event, window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();

        let origin = self.input.video_bounds.get().origin;
        let video = div()
            .id("video")
            .group("video")
            .relative()
            .flex_1()
            .overflow_hidden()
            .when(interactive, |this| this.cursor(CursorStyle::Crosshair))
            .child(watcher)
            .child(self.picture(colors))
            .children(self.input.marker.map(|at| {
                div()
                    .absolute()
                    .left(at.x - origin.x - px(14.))
                    .top(at.y - origin.y - px(14.))
                    .size(px(28.))
                    .rounded_full()
                    .border_2()
                    .border_color(hsla(0., 0., 1., 0.85))
            }))
            .when(interactive && !self.input.shortcuts, |this| {
                this.child(
                    div()
                        .absolute()
                        .right_3()
                        .bottom_3()
                        .opacity(0.0)
                        .group_hover("video", |s| s.opacity(1.0))
                        .child(self.pad(cx)),
                )
            })
            .when(self.input.shortcuts, |this| {
                this.child(Self::shortcuts(colors, cx))
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_video_down))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .on_pinch(cx.listener(Self::on_pinch));

        let bar = self.bar(colors, cx);

        v_flex()
            .size_full()
            .bg(gpui_kit::black())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers))
            .child(
                TitleBar::new().child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().size(px(7.)).rounded_full().bg(if live {
                            hsla(0.36, 0.7, 0.5, 1.)
                        } else {
                            colors.muted
                        }))
                        .child(self.device_name.clone()),
                ),
            )
            .child(video)
            .children(bar)
    }
}

#[cfg(test)]
mod tests {
    use camctl_core::motion::{Limits, PanDirection, Rig};

    use super::{degrees, shown_pan};

    fn rig() -> Rig {
        Rig {
            pan: -12.0,
            tilt: 4.0,
            zoom: 30.0,
            pan_limits: Limits::new(-130.0, 130.0),
            tilt_limits: Limits::new(-90.0, 90.0),
            zoom_limits: Limits::new(0.0, 100.0),
            pan_direction: PanDirection::LeftPositive,
        }
    }

    #[test]
    fn pan_shows_positive_towards_the_right_of_the_picture() {
        // Camera sign -1: pan -12 is 12 degrees to the camera's right,
        // which a mirrored picture shows on its left.
        assert_eq!(degrees(shown_pan(&rig(), false)), "12°");
        assert_eq!(degrees(shown_pan(&rig(), true)), "-12°");
    }

    #[test]
    fn degrees_never_show_minus_zero() {
        assert_eq!(degrees(-0.4), "0°");
        assert_eq!(degrees(0.0), "0°");
        assert_eq!(degrees(-1.6), "-2°");
        assert_eq!(degrees(12.5), "13°");
    }
}

#[cfg(test)]
mod status_tests {
    use super::super::Status;
    use super::{CAMERA_PRIVACY, settings_link};

    #[test]
    fn only_denied_access_offers_the_camera_privacy_settings() {
        assert_eq!(
            CAMERA_PRIVACY,
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Camera"
        );
        assert_eq!(
            settings_link(&Status::Denied),
            Some(("Open Privacy Settings", CAMERA_PRIVACY))
        );
        for status in [
            Status::AskingPermission,
            Status::NoCamera,
            Status::Starting,
            Status::Paused("why"),
            Status::Live,
            Status::Failed("stuck".into()),
        ] {
            assert_eq!(settings_link(&status), None, "{status:?}");
        }
    }
}
