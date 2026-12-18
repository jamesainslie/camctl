//! The menu bar icon. GPUI has no status item support, so this is a thin
//! AppKit layer: left click toggles the preview window, right click (or
//! control-click) opens a native menu, which also chooses the camera and
//! puts it to sleep or wakes it. Clicks become [`StatusEvent`]s on a
//! channel that the GPUI side drains on its own executor.
//!
//! The menu also handles a few things itself, needing nothing from the
//! GPUI side: Start at Login (the app's own login item, through
//! `SMAppService`), Open Log (the log folder in Finder) and the version.
//!
//! The icon is drawn in code as a template image (a gimbal webcam), so it
//! is crisp at any scale and follows the menu bar's light or dark look. The
//! lens fills in while the camera is streaming.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;

use block2::RcBlock;
use futures::channel::mpsc::UnboundedSender;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBezierPath, NSColor, NSControlStateValue, NSControlStateValueMixed,
    NSControlStateValueOff, NSControlStateValueOn, NSEventMask, NSEventModifierFlags, NSEventType,
    NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    NSWindingRule, NSWorkspace,
};
use objc2_foundation::{NSError, NSPoint, NSRect, NSSize, NSString, NSURL, ns_string};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use crate::cameras::Camera;
use crate::events;

/// What the user asked for from the menu bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusEvent {
    TogglePreview,
    ToggleSleep,
    /// Preview and control the camera with this AVFoundation unique ID.
    ChooseCamera(String),
    /// Close the camera and open it afresh, for when it has stopped
    /// answering.
    Reconnect,
    /// Show the preview with its keyboard shortcuts over the video.
    ShowShortcuts,
    Quit,
}

#[derive(Debug)]
struct Ivars {
    tx: UnboundedSender<StatusEvent>,
    item: OnceCell<Retained<NSStatusItem>>,
    menu: OnceCell<Retained<NSMenu>>,
    /// The Camera submenu, filled afresh each time the menu opens from
    /// `connected`.
    cameras: OnceCell<Retained<NSMenu>>,
    /// The cameras connected, as last listed. The app lists them off the
    /// main thread whenever they change, so opening the menu never waits
    /// on AVFoundation.
    connected: RefCell<Vec<Camera>>,
    /// Unique IDs of the cameras in the submenu, indexed by item tag.
    camera_ids: RefCell<Vec<String>>,
    /// The camera the preview shows, checked in the submenu.
    current: RefCell<Option<String>>,
    /// Start at Login, checked afresh each time the menu opens, since the
    /// user can change it in System Settings too.
    login: OnceCell<Retained<NSMenuItem>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The class is
    // MainThreadOnly, so its ivars (which are not Send) are only touched on
    // the main thread, where AppKit delivers the actions below.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CamctlStatusTarget"]
    #[ivars = Ivars]
    #[derive(Debug)]
    struct StatusTarget;

    // SAFETY: NSObjectProtocol has no requirements beyond being an NSObject.
    unsafe impl NSObjectProtocol for StatusTarget {}

    impl StatusTarget {
        // SAFETY: an action method: `void (id sender)`, matching the
        // selector the status bar button and menu items send.
        #[unsafe(method(statusClicked:))]
        fn status_clicked(&self, _sender: Option<&AnyObject>) {
            if self.is_menu_click() {
                self.show_menu();
            } else {
                self.send(StatusEvent::TogglePreview);
            }
        }

        // SAFETY: as above.
        #[unsafe(method(togglePreview:))]
        fn toggle_preview(&self, _sender: Option<&AnyObject>) {
            self.send(StatusEvent::TogglePreview);
        }

        // SAFETY: as above.
        #[unsafe(method(toggleSleep:))]
        fn toggle_sleep(&self, _sender: Option<&AnyObject>) {
            self.send(StatusEvent::ToggleSleep);
        }

        // SAFETY: as above.
        #[unsafe(method(chooseCamera:))]
        fn choose_camera(&self, sender: Option<&AnyObject>) {
            let Some(tag) = sender
                .and_then(AnyObject::downcast_ref::<NSMenuItem>)
                .and_then(|item| usize::try_from(item.tag()).ok())
            else {
                return;
            };
            let id = self.ivars().camera_ids.borrow().get(tag).cloned();
            if let Some(id) = id {
                self.send(StatusEvent::ChooseCamera(id));
            }
        }

        // SAFETY: as above.
        #[unsafe(method(reconnect:))]
        fn reconnect(&self, _sender: Option<&AnyObject>) {
            self.send(StatusEvent::Reconnect);
        }

        // SAFETY: as above.
        #[unsafe(method(showShortcuts:))]
        fn show_shortcuts(&self, _sender: Option<&AnyObject>) {
            self.send(StatusEvent::ShowShortcuts);
        }

        // SAFETY: as above.
        #[unsafe(method(toggleStartAtLogin:))]
        fn toggle_start_at_login(&self, _sender: Option<&AnyObject>) {
            toggle_login_item();
            self.refresh_login();
        }

        // SAFETY: as above.
        #[unsafe(method(openLog:))]
        fn open_log(&self, _sender: Option<&AnyObject>) {
            open_log_folder();
        }

        // SAFETY: as above.
        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            self.send(StatusEvent::Quit);
        }
    }
);

impl StatusTarget {
    fn new(mtm: MainThreadMarker, tx: UnboundedSender<StatusEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            tx,
            item: OnceCell::new(),
            menu: OnceCell::new(),
            cameras: OnceCell::new(),
            connected: RefCell::new(Vec::new()),
            camera_ids: RefCell::new(Vec::new()),
            current: RefCell::new(None),
            login: OnceCell::new(),
        });
        // SAFETY: NSObject's designated initializer, called once on a fresh
        // allocation.
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, event: StatusEvent) {
        // The receiver lives as long as the app; a send can only fail while
        // the app is shutting down, when there is nothing left to do.
        let _ = self.ivars().tx.unbounded_send(event);
    }

    /// Right click, or control-click, opens the menu.
    fn is_menu_click(&self) -> bool {
        let app = NSApplication::sharedApplication(self.mtm());
        app.currentEvent().is_some_and(|event| {
            event.r#type() == NSEventType::RightMouseUp
                || event
                    .modifierFlags()
                    .contains(NSEventModifierFlags::Control)
        })
    }

    fn show_menu(&self) {
        let (Some(item), Some(menu)) = (self.ivars().item.get(), self.ivars().menu.get()) else {
            return;
        };
        let Some(button) = item.button(self.mtm()) else {
            return;
        };
        self.fill_cameras();
        self.refresh_login();
        // Attach the menu only for this click, so a plain left click keeps
        // toggling the window instead of opening the menu.
        item.setMenu(Some(menu));
        // SAFETY: a nil sender is allowed; the button is alive (we hold it).
        unsafe { button.performClick(None) };
        item.setMenu(None);
    }

    /// Check Start at Login if camctl is registered to start at login.
    fn refresh_login(&self) {
        if let Some(item) = self.ivars().login.get() {
            item.setState(login_state(LoginItem::new().status()));
        }
    }

    /// List the connected cameras in the Camera submenu, the current one
    /// checked.
    fn fill_cameras(&self) {
        let Some(menu) = self.ivars().cameras.get() else {
            return;
        };
        let mtm = self.mtm();
        menu.removeAllItems();
        let devices = self.ivars().connected.borrow().clone();
        let names: Vec<&str> = devices.iter().map(|d| d.name.as_str()).collect();
        let current = self.ivars().current.borrow().clone();
        for (tag, (device, title)) in devices.iter().zip(camera_titles(&names)).enumerate() {
            let item = menu_item(
                mtm,
                &NSString::from_str(&title),
                sel!(chooseCamera:),
                ns_string!(""),
                self,
            );
            item.setTag(isize::try_from(tag).unwrap_or(isize::MAX));
            if current.as_deref() == Some(device.unique_id.as_str()) {
                item.setState(NSControlStateValueOn);
            }
            menu.addItem(&item);
        }
        if devices.is_empty() {
            // No action, so the menu shows it disabled.
            menu.addItem(&info_item(mtm, ns_string!("No Cameras Connected")));
        }
        *self.ivars().camera_ids.borrow_mut() = devices.into_iter().map(|d| d.unique_id).collect();
    }
}

/// Menu titles for cameras with these names, in order. Names shared by
/// several cameras (two of the same model, say) are numbered so each can
/// be told apart.
fn camera_titles(names: &[&str]) -> Vec<String> {
    let mut seen = HashMap::<&str, usize>::new();
    names
        .iter()
        .map(|&name| {
            if names.iter().filter(|&&n| n == name).count() == 1 {
                return name.to_owned();
            }
            let n = seen.entry(name).or_default();
            *n += 1;
            format!("{name} ({n})")
        })
        .collect()
}

/// camctl's own login item: the app bundle itself, started at login.
///
/// The `SMAppService` calls below take no arguments and exist from
/// macOS 13; camctl requires macOS 14, so each is sound to call. They are
/// made only from menu actions, on the main thread.
struct LoginItem(Retained<SMAppService>);

impl LoginItem {
    fn new() -> Self {
        // SAFETY: see the type's documentation.
        Self(unsafe { SMAppService::mainAppService() })
    }

    fn status(&self) -> SMAppServiceStatus {
        // SAFETY: see the type's documentation.
        unsafe { self.0.status() }
    }

    fn register(&self) -> Result<(), Retained<NSError>> {
        // SAFETY: see the type's documentation.
        unsafe { self.0.registerAndReturnError() }
    }

    fn unregister(&self) -> Result<(), Retained<NSError>> {
        // SAFETY: see the type's documentation.
        unsafe { self.0.unregisterAndReturnError() }
    }

    /// Open the Login Items pane, where the user approves login items.
    fn open_settings() {
        // SAFETY: see the type's documentation.
        unsafe { SMAppService::openSystemSettingsLoginItems() };
    }
}

/// What clicking Start at Login does, given the registration status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginAction {
    Register,
    Unregister,
    /// Registered, but the user turned it off in System Settings, where
    /// only they can turn it back on.
    OpenSettings,
}

fn login_action(status: SMAppServiceStatus) -> LoginAction {
    match status {
        SMAppServiceStatus::Enabled => LoginAction::Unregister,
        SMAppServiceStatus::RequiresApproval => LoginAction::OpenSettings,
        _ => LoginAction::Register,
    }
}

/// How Start at Login shows a registration status: checked when camctl
/// starts at login, mixed when it is registered but awaiting approval.
fn login_state(status: SMAppServiceStatus) -> NSControlStateValue {
    match status {
        SMAppServiceStatus::Enabled => NSControlStateValueOn,
        SMAppServiceStatus::RequiresApproval => NSControlStateValueMixed,
        _ => NSControlStateValueOff,
    }
}

/// Turn starting at login on or off. Failures (an unsigned or unbundled
/// build cannot register, for one) go to the log.
fn toggle_login_item() {
    let login = LoginItem::new();
    let result = match login_action(login.status()) {
        LoginAction::Register => login.register().map(|()| {
            events::record("registered to start at login");
            // macOS may want the user's approval before it takes effect.
            if login_action(login.status()) == LoginAction::OpenSettings {
                LoginItem::open_settings();
            }
        }),
        LoginAction::Unregister => login
            .unregister()
            .map(|()| events::record("no longer starting at login")),
        LoginAction::OpenSettings => {
            LoginItem::open_settings();
            Ok(())
        }
    };
    if let Err(error) = result {
        events::record(&format!(
            "could not change Start at Login: {}",
            error.localizedDescription()
        ));
    }
}

/// Show the log folder in Finder, creating it first if nothing has been
/// logged yet.
fn open_log_folder() {
    let Some(dir) = events::log_dir() else {
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&dir) {
        events::record(&format!("could not create the log folder: {error}"));
        return;
    }
    let opened = NSURL::from_directory_path(&dir)
        .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url));
    if !opened {
        events::record(&format!("could not open {}", dir.display()));
    }
}

/// The disabled item naming this build.
fn version_title() -> String {
    format!("camctl {}", env!("CARGO_PKG_VERSION"))
}

/// Size of the icon in points (the menu bar is 22 pt tall).
const ICON: f64 = 18.0;

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// The camctl glyph: a camera head on a gimbal stem and base, with the
/// lens cut out. `live` fills the lens centre. Coordinates are in points,
/// origin bottom-left.
fn draw_glyph(live: bool) {
    NSColor::blackColor().set();

    // Head with the lens cut out (even-odd fill leaves the ring empty).
    let head = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        rect(2.0, 6.0, 14.0, 10.0),
        3.4,
        3.4,
    );
    head.appendBezierPathWithOvalInRect(rect(5.2, 7.4, 7.6, 7.6));
    head.setWindingRule(NSWindingRule::EvenOdd);
    head.fill();

    // Lens: a small glint when idle, a filled centre while streaming.
    let lens = if live {
        rect(6.9, 9.1, 4.2, 4.2)
    } else {
        rect(9.6, 11.6, 1.6, 1.6)
    };
    NSBezierPath::bezierPathWithOvalInRect(lens).fill();

    // Gimbal stem and base.
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(8.1, 3.4, 1.8, 3.0), 0.6, 0.6)
        .fill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(4.5, 1.4, 9.0, 2.4), 1.2, 1.2)
        .fill();
}

/// A template image of the glyph, drawn at whatever scale it is shown.
fn icon(live: bool) -> Retained<NSImage> {
    let handler = RcBlock::new(move |_: NSRect| -> Bool {
        draw_glyph(live);
        Bool::YES
    });
    let image =
        NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(ICON, ICON), false, &handler);
    image.setTemplate(true);
    image.setAccessibilityDescription(Some(if live {
        ns_string!("camctl, camera on")
    } else {
        ns_string!("camctl")
    }));
    image
}

/// Keeps the status item and its target alive; dropping it removes the icon.
#[derive(Debug)]
pub struct StatusItem {
    mtm: MainThreadMarker,
    item: Retained<NSStatusItem>,
    idle: Retained<NSImage>,
    live: Retained<NSImage>,
    preview: Retained<NSMenuItem>,
    sleep: Retained<NSMenuItem>,
    target: Retained<StatusTarget>,
}

impl StatusItem {
    /// Show whether the camera is streaming.
    pub fn set_live(&self, live: bool) {
        if let Some(button) = self.item.button(self.mtm) {
            button.setImage(Some(if live { &self.live } else { &self.idle }));
        }
    }

    /// Offer to wake the camera while it sleeps, and to sleep otherwise.
    pub fn set_asleep(&self, asleep: bool) {
        self.sleep.setTitle(sleep_title(asleep));
    }

    /// Offer to hide the preview while it can be seen, and to show it
    /// otherwise.
    pub fn set_preview_shown(&self, shown: bool) {
        self.preview.setTitle(preview_title(shown));
    }

    /// The cameras connected now, for the Camera submenu.
    pub fn set_cameras(&self, cameras: Vec<Camera>) {
        *self.target.ivars().connected.borrow_mut() = cameras;
    }

    /// The camera the preview shows, by unique ID, to check in the menu.
    pub fn set_camera(&self, unique_id: Option<&str>) {
        *self.target.ivars().current.borrow_mut() = unique_id.map(str::to_owned);
    }
}

fn preview_title(shown: bool) -> &'static NSString {
    if shown {
        ns_string!("Hide Preview")
    } else {
        ns_string!("Show Preview")
    }
}

fn sleep_title(asleep: bool) -> &'static NSString {
    if asleep {
        ns_string!("Wake Camera")
    } else {
        ns_string!("Sleep Camera")
    }
}

impl Drop for StatusItem {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &NSString,
    action: objc2::runtime::Sel,
    key: &NSString,
    target: &StatusTarget,
) -> Retained<NSMenuItem> {
    // SAFETY: the selectors are action methods defined on StatusTarget
    // above. A menu item does not retain its target, so the target must
    // outlive the item: every item ends up in a menu held in the target's
    // own ivars (the main menu or the Camera submenu), and StatusItem
    // keeps the target alive for the life of the app.
    unsafe {
        let item = NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            title,
            Some(action),
            key,
        );
        item.setTarget(Some(target));
        item
    }
}

/// A menu item with no action: shown disabled, unless it opens a submenu.
fn info_item(mtm: MainThreadMarker, title: &NSString) -> Retained<NSMenuItem> {
    // SAFETY: a plain item with no action or target.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            title,
            None,
            ns_string!(""),
        )
    }
}

/// Put the camctl icon in the menu bar. Main thread only.
pub fn install(mtm: MainThreadMarker, tx: UnboundedSender<StatusEvent>) -> StatusItem {
    let target = StatusTarget::new(mtm, tx);
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    let (idle, live) = (icon(false), icon(true));

    if let Some(button) = item.button(mtm) {
        button.setImage(Some(&idle));
        // SAFETY: statusClicked: is defined on StatusTarget, which StatusItem
        // keeps alive for as long as the button exists.
        unsafe {
            button.setTarget(Some(&target));
            button.setAction(Some(sel!(statusClicked:)));
        }
        button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        button.setToolTip(Some(ns_string!(
            "camctl: click to show or hide the preview"
        )));
    }

    let menu = NSMenu::new(mtm);
    // The key equivalents work while the menu is open.
    let preview = menu_item(
        mtm,
        preview_title(false),
        sel!(togglePreview:),
        ns_string!("p"),
        &target,
    );
    menu.addItem(&preview);
    let cameras = NSMenu::new(mtm);
    let camera = info_item(mtm, ns_string!("Camera"));
    camera.setSubmenu(Some(&cameras));
    menu.addItem(&camera);
    let sleep = menu_item(
        mtm,
        sleep_title(false),
        sel!(toggleSleep:),
        ns_string!("s"),
        &target,
    );
    menu.addItem(&sleep);
    menu.addItem(&menu_item(
        mtm,
        ns_string!("Reconnect Camera"),
        sel!(reconnect:),
        ns_string!("r"),
        &target,
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let login = menu_item(
        mtm,
        ns_string!("Start at Login"),
        sel!(toggleStartAtLogin:),
        ns_string!(""),
        &target,
    );
    menu.addItem(&login);
    menu.addItem(&menu_item(
        mtm,
        ns_string!("Keyboard Shortcuts"),
        sel!(showShortcuts:),
        ns_string!("?"),
        &target,
    ));
    menu.addItem(&menu_item(
        mtm,
        ns_string!("Open Log\u{2026}"),
        sel!(openLog:),
        ns_string!("l"),
        &target,
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&info_item(mtm, &NSString::from_str(&version_title())));
    menu.addItem(&menu_item(
        mtm,
        ns_string!("Quit camctl"),
        sel!(quit:),
        ns_string!("q"),
        &target,
    ));

    // `set` fails only on a cell that is already full, and these were
    // created empty in `StatusTarget::new` and are filled only here, once.
    let _ = target.ivars().item.set(item.clone());
    let _ = target.ivars().menu.set(menu);
    let _ = target.ivars().cameras.set(cameras);
    let _ = target.ivars().login.set(login);
    StatusItem {
        mtm,
        item,
        idle,
        live,
        preview,
        sleep,
        target,
    }
}

#[cfg(test)]
mod tests {
    use objc2_app_kit::{NSControlStateValueMixed, NSControlStateValueOff, NSControlStateValueOn};
    use objc2_service_management::SMAppServiceStatus;

    use super::{
        LoginAction, camera_titles, login_action, login_state, preview_title, version_title,
    };

    #[test]
    fn the_preview_item_offers_the_opposite_of_what_is_shown() {
        assert_eq!(preview_title(true).to_string(), "Hide Preview");
        assert_eq!(preview_title(false).to_string(), "Show Preview");
    }

    #[test]
    fn the_version_item_names_this_build() {
        assert_eq!(
            version_title(),
            format!("camctl {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn start_at_login_is_checked_only_once_enabled() {
        assert_eq!(
            login_state(SMAppServiceStatus::Enabled),
            NSControlStateValueOn
        );
        assert_eq!(
            login_state(SMAppServiceStatus::RequiresApproval),
            NSControlStateValueMixed
        );
        assert_eq!(
            login_state(SMAppServiceStatus::NotRegistered),
            NSControlStateValueOff
        );
        assert_eq!(
            login_state(SMAppServiceStatus::NotFound),
            NSControlStateValueOff
        );
    }

    #[test]
    fn start_at_login_toggles_the_registration() {
        assert_eq!(
            login_action(SMAppServiceStatus::Enabled),
            LoginAction::Unregister
        );
        assert_eq!(
            login_action(SMAppServiceStatus::NotRegistered),
            LoginAction::Register
        );
        assert_eq!(
            login_action(SMAppServiceStatus::NotFound),
            LoginAction::Register
        );
        // Registered but not approved: only System Settings can approve it.
        assert_eq!(
            login_action(SMAppServiceStatus::RequiresApproval),
            LoginAction::OpenSettings
        );
    }

    #[test]
    fn distinct_names_stay_as_they_are() {
        assert_eq!(
            camera_titles(&["OBSBOT Tiny 2 Lite", "FaceTime HD Camera"]),
            ["OBSBOT Tiny 2 Lite", "FaceTime HD Camera"]
        );
    }

    #[test]
    fn repeated_names_are_numbered_in_order() {
        assert_eq!(
            camera_titles(&[
                "OBSBOT Tiny 2 Lite",
                "FaceTime HD Camera",
                "OBSBOT Tiny 2 Lite"
            ]),
            [
                "OBSBOT Tiny 2 Lite (1)",
                "FaceTime HD Camera",
                "OBSBOT Tiny 2 Lite (2)"
            ]
        );
    }
}
