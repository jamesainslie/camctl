//! The guided app checks: what the tester does, what to expect, and the
//! evidence that judges it. Groups run in the order listed, so physical
//! setups come together (unplugging, a second camera, the screen reader) and the
//! camera permission reset comes last; the steps are listed in that
//! order too.
//!
//! Log patterns are the messages `crates/app/src` records through
//! `events::record` (a test checks each still appears there). `*` stands
//! for any text, and `|` separates alternatives.

use crate::hardware::{Group, Judge, Pose, Probe, Step};

/// The groups, in the order they run.
pub const GROUPS: &[Group] = &[
    Group {
        id: "launch",
        title: "Launch and relaunch",
        needs: "the Tiny 2 Lite plugged in; you will quit and relaunch camctl.app several times",
    },
    Group {
        id: "preview",
        title: "Preview, keys and gestures",
        needs: "the preview shown and streaming with the camera awake; a trackpad and a mouse with a wheel",
    },
    Group {
        id: "sleep",
        title: "Sleep and wake",
        needs: "the preview shown and streaming; you will put the Mac to sleep once",
    },
    Group {
        id: "stall",
        title: "Stalled streams",
        needs: "another app that can hold the camera exclusively, such as OBSBOT Center or a video-call app",
    },
    Group {
        id: "unplug",
        title: "Unplugging and replugging",
        needs: "your hand on the camera's USB cable; two steps also need a second camera, such as the Mac's built-in one",
    },
    Group {
        id: "cameras",
        title: "Two cameras",
        needs: "a second camera, such as the Mac's built-in one, listed in the Camera submenu",
    },
    Group {
        id: "voiceover",
        title: "VoiceOver",
        needs: "VoiceOver on (Command-F5); turn it off again after the group",
    },
    Group {
        id: "signed",
        title: "Installed signed build",
        needs: "camctl.app installed from a signed build (the Homebrew cask, or cargo xtask dist) and running from /Applications",
    },
    Group {
        id: "permission",
        title: "Camera permission",
        needs: "permission to reset camctl's camera access; this changes System Settings, so it comes last",
    },
];

/// Pan and tilt within 2 degrees of centre, zoomed all the way out.
pub fn at_home(p: &Pose) -> bool {
    let near = |v: Option<f64>| v.is_some_and(|v| v.abs() <= 2.0);
    near(p.right) && near(p.up) && near(p.zoom)
}

/// Not facing the desk: a sleeping Tiny 2 Lite sits at about -84 degrees.
pub fn above_floor(p: &Pose) -> bool {
    p.up.is_some_and(|up| up > -60.0)
}

const BASE: Step = Step {
    id: "",
    group: "launch",
    title: "",
    covers: &[],
    setup: None,
    action: "",
    expect: "",
    judge: Judge::Tester,
    probes: &[],
};

const QUIT_APP: &str = "Quit camctl.app (right-click the menu bar icon, Quit camctl).";

/// Every step, in the order it runs.
pub const STEPS: &[Step] = &[
    // Launch and relaunch.
    Step {
        id: "launch-stream",
        title: "The preview opens and streams, without delay",
        covers: &["app-preview 1", "capture-fixes 3"],
        setup: Some(QUIT_APP),
        action: "Launch camctl.app, show the preview, and wait for the picture.",
        expect: "The preview streams the camera (opened through Session::open) with its name and a green dot in the title bar, as quickly as before: one format configure per open adds no visible delay.",
        judge: Judge::Evidence,
        probes: &[
            Probe::Log("camera * [*]"),
            Probe::Log("streaming *|keeping the current format"),
            Probe::LogGap {
                from: "open_camera",
                to: "first frame",
                within: 3.0,
            },
            Probe::NoLog("a capture session arrived off the main thread; dropped"),
            Probe::App { running: true },
        ],
        ..BASE
    },
    Step {
        id: "launch-menu-at-once",
        title: "The Camera submenu right after launch",
        covers: &["shell-fixes 1"],
        setup: Some(QUIT_APP),
        action: "Launch camctl.app and right-click its menu bar icon at once. Open the Camera submenu, close the menu, wait for the picture, then open the Camera submenu again.",
        expect: "The submenu lists the connected cameras straight away, and once the preview has picked one, the shown camera is checked.",
        probes: &[Probe::Log("camera * [*]")],
        ..BASE
    },
    Step {
        id: "launch-restore-pose",
        title: "A relaunch restores the remembered pose",
        covers: &["shell-fixes 6", "app-preview 4"],
        setup: Some(
            "With the preview streaming, aim the camera well away from centre (say 20 degrees right and 10 up) and zoom in a little, then wait 3 s so camctl saves the pose.",
        ),
        action: "Quit camctl.app, launch it again, and wait for the picture to settle.",
        expect: "The log says 'restoring pan ... tilt ... zoom ...' and the camera returns to where it was.",
        judge: Judge::Evidence,
        probes: &[Probe::Log("restoring pan * tilt * zoom *"), Probe::PoseKept],
        ..BASE
    },
    Step {
        id: "launch-asleep-arrow",
        title: "A refused write before the first frame is not remembered",
        covers: &["preview-fixes 5"],
        setup: Some(
            "Quit camctl.app. Run `camctl sleep` and wait about 30 s, until the Tiny 2 Lite has tipped down into its own sleep.",
        ),
        action: "Launch camctl.app and, before the first picture appears, press an arrow key in the preview, then quit at once (Command-Q). Launch camctl.app again and wait for the picture.",
        expect: "The second launch does not restore the floor pose: the camera aims where it pointed before it slept.",
        judge: Judge::Evidence,
        probes: &[
            Probe::Log("first frame"),
            Probe::PoseAfter {
                what: "above the floor pose (up above -60)",
                ok: above_floor,
            },
        ],
        ..BASE
    },
    // Preview, keys and gestures.
    Step {
        id: "preview-overlay",
        group: "preview",
        title: "The ? overlay",
        covers: &["ux 1"],
        action: "Click the preview to focus it and press ?. Read the overlay. Close it with ?, then open it and close it with Esc, then open it and click the dimmed area. Open it again, click inside the panel, and click and scroll over the overlay. Close it.",
        expect: "The overlay lists the arrows, Shift, + and -, H and 0, ? and Esc, and the gestures. ?, Esc and a click on the dimmed area close it; a click inside the panel does not. Clicking or scrolling over the overlay neither aims nor zooms.",
        probes: &[Probe::PoseKept],
        ..BASE
    },
    Step {
        id: "preview-overlay-held-arrow",
        group: "preview",
        title: "Opening the overlay stops a held move, and keys do nothing under it",
        covers: &["app-final 3"],
        action: "Hold the Right arrow so the camera pans, and press ? while still holding it. With the overlay open, press the arrows, +, - and H. Close the overlay with ?, open it again and close it with Esc.",
        expect: "The camera stops when the overlay opens. With it open, the arrows, +, - and H do nothing, while ? and Esc close it.",
        probes: &[Probe::Pose],
        ..BASE
    },
    Step {
        id: "preview-menu-shortcuts",
        group: "preview",
        title: "Keyboard Shortcuts from the menu",
        covers: &["ux 2", "preview-fixes 7"],
        action: "Hide the preview (Command-H), choose Keyboard Shortcuts from the menu bar menu, then press Esc. With the preview shown, choose Keyboard Shortcuts again and press Esc. Click another app so it has focus, choose Keyboard Shortcuts once more and press Esc.",
        expect: "Each time, the preview comes forward with the overlay open, and Esc closes it.",
        ..BASE
    },
    Step {
        id: "preview-tooltips",
        group: "preview",
        title: "Pad tooltips",
        covers: &["ux 3"],
        action: "Hover the video so the pad shows, then hover each pad button.",
        expect: "Each tooltip names the action and its key, such as 'Pan left (Left arrow)'.",
        ..BASE
    },
    Step {
        id: "preview-trackpad",
        group: "preview",
        title: "Trackpad swipes and pinches",
        covers: &["ux 5"],
        action: "On a trackpad over the video: swipe two fingers sideways, then left; swipe vertically; swipe sideways with Shift held; pinch in and out.",
        expect: "A sideways swipe pans, and moving the fingers left brings in what is to the right of the mirrored picture. A vertical swipe zooms. Shift makes panning finer. A pinch zooms, and the slider follows.",
        probes: &[Probe::Pose],
        ..BASE
    },
    Step {
        id: "preview-mouse-wheel",
        group: "preview",
        title: "Shift with a mouse wheel",
        covers: &["ux 6"],
        action: "With a mouse wheel over the video, scroll with Shift held.",
        expect: "The camera pans slowly (AppKit reports Shift with a wheel as sideways scrolling), and it feels right.",
        probes: &[Probe::Pose],
        ..BASE
    },
    Step {
        id: "preview-narrow-bar",
        group: "preview",
        title: "The bar at the narrowest window",
        covers: &["ux 7"],
        action: "Drag the preview window to its narrowest (320 pt).",
        expect: "The zoom slider, the pose readout and the Sleep button stay whole, without clipping or overlap. The hint, which starts with '? for shortcuts', is cut short with an ellipsis or gives way entirely.",
        ..BASE
    },
    Step {
        id: "preview-refused-write",
        group: "preview",
        title: "A refused write snaps the readout back",
        covers: &["app-preview 6"],
        action: "Hold the Up arrow until the camera reaches its upper limit and keep holding for 2 s, then release. Do the same with + at full zoom.",
        expect: "When the camera refuses a write, the readout snaps back to where the camera is, promptly, and the controls stay connected.",
        probes: &[Probe::NoLog("USB control lost (*"), Probe::Pose],
        ..BASE
    },
    Step {
        id: "preview-menu-keys",
        group: "preview",
        title: "Menu key equivalents while the menu is open",
        covers: &["docs 2"],
        action: "Open the menu bar menu and, with it open, press Command-P; reopen it and press Command-P again. Then, each with the menu open: Command-S twice (sleep, then wake), Command-R, Command-?, Command-L. Last, open the menu, press Command-Q, and once camctl has quit, launch it again.",
        expect: "Each key acts while the menu is open: P hides and shows the preview, S sleeps and wakes, R reconnects, ? shows the shortcuts, L opens the log folder, Q quits.",
        probes: &[
            Probe::Log("camera asleep"),
            Probe::Log("camera awake"),
            Probe::Log("reconnect asked for from the menu"),
            Probe::Log("quitting"),
        ],
        ..BASE
    },
    Step {
        id: "preview-close-window",
        group: "preview",
        title: "Closing the window directly",
        covers: &["app-preview 8"],
        action: "Close the preview with its window's close button, if it has one, then show it again from the menu bar icon.",
        expect: "The window closes without a stall or a spinning cursor, and comes back streaming.",
        probes: &[
            Probe::Log("paused: *"),
            Probe::Log("first frame"),
            Probe::App { running: true },
        ],
        ..BASE
    },
    Step {
        id: "preview-hidden-wakeups",
        group: "preview",
        title: "No 2-second wakeups while hidden",
        covers: &["app-preview 7"],
        action: "Hide the preview (Command-H, or Hide Preview in the menu) and leave it hidden while camctl samples the app for about 10 s.",
        expect: "The camera light goes off and the app stops waking every 2 s: at most a couple of idle wakeups in 10 s.",
        judge: Judge::Evidence,
        probes: &[Probe::Log("paused: *hidden or covered."), Probe::Wakeups],
        ..BASE
    },
    // Sleep and wake.
    Step {
        id: "sleep-camera",
        group: "sleep",
        title: "Sleep Camera, then Wake Camera",
        covers: &["shell-fixes 6", "app-preview 4"],
        setup: Some("Show the preview, aim the camera away from centre, and wait 3 s."),
        action: "Choose Sleep Camera from the menu bar menu and wait until the lens faces down. Then choose Wake Camera and wait for the picture.",
        expect: "The lens parks facing down. On waking, the log says 'aiming again now the camera is awake' with the first frame, and the camera returns to its pose.",
        judge: Judge::Evidence,
        probes: &[
            Probe::Log("camera asleep"),
            Probe::Log("camera awake"),
            Probe::Log("aiming again now the camera is awake"),
            Probe::PoseKept,
        ],
    },
    Step {
        id: "sleep-cli",
        group: "sleep",
        title: "camctl sleep, then camctl wake",
        covers: &["cli 5"],
        setup: Some(
            "Show the preview, aim the camera away from centre, and wait 3 s so camctl.app saves the pose. Then quit camctl.app, so only camctl aims the camera.",
        ),
        action: "Run `camctl sleep` and wait until the lens faces down and the camera falls into its own sleep. Open Photo Booth so the camera wakes, then run `camctl wake` and wait for the camera to stop. Leave Photo Booth open.",
        expect: "`camctl wake` turns the camera back to the pose camctl.app saved. A Tiny 2 Lite in its own sleep ignores it until Photo Booth opens the video.",
        judge: Judge::Evidence,
        probes: &[Probe::PoseKept],
    },
    Step {
        id: "sleep-mac",
        group: "sleep",
        title: "The Mac sleeps and wakes",
        covers: &["app-preview 4"],
        setup: Some(
            "Quit Photo Booth if it is open, launch camctl.app, show the preview, aim the camera away from centre, and wait 3 s.",
        ),
        action: "Put the Mac to sleep (Apple menu, Sleep), wait 15 s, wake it and log in, then wait for the picture.",
        expect: "After the Mac wakes, the camera comes back to its pose, and the lens parks and unparks as it did before PoseKeeper.",
        probes: &[Probe::Log("the Mac woke"), Probe::PoseKept],
        ..BASE
    },
    // Stalled streams.
    Step {
        id: "stall-rebuild",
        group: "stall",
        title: "A stalled stream restarts and rebuilds",
        covers: &["preview-fixes 1", "capture-fixes 2"],
        action: "With the preview streaming, start the other app on the camera so camctl's frames stop. Watch the menu bar icon and the window for about 15 s while camctl restarts and rebuilds. Hide the preview and show it again. Then quit the other app.",
        expect: "While the reopen is in flight the menu bar icon stops showing live and the frozen frame goes away. Hidden, the window shows Paused; shown again, the camera starting. Once the other app quits, the rebuilt session streams in the same window.",
        probes: &[
            Probe::Log("no frames for *s; restart *"),
            Probe::Log("first frame"),
        ],
        ..BASE
    },
    Step {
        id: "stall-give-up",
        group: "stall",
        title: "A stream that stays stalled is given up",
        covers: &["app-preview 2"],
        action: "Make camctl's frames stop again (the other app, or pull the cable mid-stream and put it back) and keep them stopped for about 30 s, until camctl gives up. Then release the camera and choose Reconnect Camera.",
        expect: "camctl restarts, then rebuilds through Session::open_unique_id, then says 'The camera sends no video...'. The menu bar live dot clears when it gives up. Reconnect Camera brings the picture back.",
        probes: &[
            Probe::Log("no frames for *s; restart *"),
            Probe::Log("no frames after restarting; giving up"),
            Probe::Log("reconnect asked for from the menu"),
            Probe::Log("first frame"),
        ],
        ..BASE
    },
    Step {
        id: "stall-open-timeout",
        group: "stall",
        title: "An open that never completes",
        covers: &["preview-fixes 2", "capture-fixes 2"],
        action: "If you can make an open hang (for example, have the other app hold the camera, then choose Reconnect Camera), wait 12 s. Then release the camera and choose Reconnect Camera. Skip this step if the open does not hang.",
        expect: "After 10 s the preview says 'The camera did not open...' and the Camera menu unchecks the camera. Reconnect Camera recovers it, and the stuck-session path releases the preview whose open hung.",
        probes: &[
            Probe::Log("the camera did not open within *s; giving up"),
            Probe::Log("reconnect asked for from the menu"),
            Probe::Log("first frame"),
        ],
        ..BASE
    },
    // Unplugging and replugging.
    Step {
        id: "unplug-replug-menu",
        group: "unplug",
        title: "Unplug and replug, menu at once",
        covers: &["shell-fixes 2", "app-preview 4"],
        setup: Some("Show the preview, aim the camera away from centre, and wait 3 s."),
        action: "Unplug the camera, plug it back in, and open the menu bar menu's Camera submenu within a second. Wait for the picture.",
        expect: "The submenu already reflects the unplug and the replug. After about a second of settling, the preview reopens as before and the camera returns to its pose.",
        probes: &[
            Probe::Log("camera disconnected [*]"),
            Probe::Log("camera connected [*]"),
            Probe::Log("cameras changed (*"),
            Probe::Log("first frame"),
            Probe::PoseKept,
        ],
        ..BASE
    },
    Step {
        id: "unplug-during-open",
        group: "unplug",
        title: "Unplug during the open",
        covers: &["preview-fixes 3"],
        action: "Choose Reconnect Camera and, while the camera is still opening (within a second), unplug it and plug it back in. Wait for the picture.",
        expect: "The open fails, the Camera menu unchecks the camera, and camctl reopens the preview about 1 s later.",
        probes: &[
            Probe::Log(
                "camera no longer connected|capture session failed: *|camera open cancelled",
            ),
            Probe::Log("first frame"),
        ],
        ..BASE
    },
    Step {
        id: "unplug-chosen-camera",
        group: "unplug",
        title: "Choosing a camera that was just unplugged",
        covers: &["shell-fixes 3"],
        action: "Open the Camera submenu, unplug the camera while the menu is open, then choose it. Plug it back in.",
        expect: "camctl logs that the camera went away before the switch, and switches to nothing.",
        judge: Judge::Evidence,
        probes: &[Probe::Log("camera [*] went away before the switch")],
        ..BASE
    },
    Step {
        id: "unplug-hide-while-opening",
        group: "unplug",
        title: "Hiding the preview while the camera opens",
        covers: &["capture-fixes 1", "app-preview 3"],
        action: "Unplug the camera and plug it back in, and as soon as the preview starts opening it, hide the preview (Command-H). Show it again after a few seconds.",
        expect: "Hiding is not held up and the camera light goes off. The abandoned open leaves the camera's format alone, and showing the preview again streams in the usual format.",
        probes: &[
            Probe::Log("camera open cancelled|paused: *|resumed while the camera opens"),
            Probe::Log("streaming *|keeping the current format"),
        ],
        ..BASE
    },
    Step {
        id: "unplug-quit-while-opening",
        group: "unplug",
        title: "Quitting while the camera opens",
        covers: &["app-preview 3"],
        action: "Unplug the camera and plug it back in, and as soon as the preview starts opening it, choose Quit camctl. Once it has quit, press Enter, then launch camctl.app again.",
        expect: "camctl quits at once, within about 2 s, and the camera light goes off.",
        probes: &[
            Probe::Log("quitting"),
            Probe::NoLog("a camera has not stopped; quitting without it"),
            Probe::App { running: false },
        ],
        ..BASE
    },
    Step {
        id: "unplug-preferred-after-launch",
        group: "unplug",
        title: "The preferred camera plugged in while the preview picks",
        covers: &["app-final 5"],
        setup: Some(
            "Make the Tiny 2 Lite the checked camera in the Camera submenu (choose it if not). Quit camctl.app and unplug the Tiny. A second camera, such as the built-in one, stays connected.",
        ),
        action: "Launch camctl.app and plug the Tiny in at once, while the preview is still picking a camera. Wait about 5 s.",
        expect: "About a second after the pick, the preview switches to the Tiny 2 Lite.",
        probes: &[Probe::Log("cameras changed (*"), Probe::Log("first frame")],
        ..BASE
    },
    Step {
        id: "unplug-controls-give-up",
        group: "unplug",
        title: "USB control that fails 8 times",
        covers: &["app-preview 5"],
        action: "Make the camera's USB control open fail 8 times if you can (for example, a hub that keeps the video but drops control transfers); otherwise skip. Wait about 30 s, then restore control and choose Reconnect Camera.",
        expect: "The bar says 'no camera controls: ... · choose Reconnect Camera in the menu', and Reconnect Camera recovers the controls.",
        probes: &[
            Probe::Log("giving up on USB control after * tries"),
            Probe::Log("reconnect asked for from the menu"),
            Probe::Log("controls ready"),
        ],
        ..BASE
    },
    // Two cameras.
    Step {
        id: "cameras-switch",
        group: "cameras",
        title: "Switching cameras from the menu",
        covers: &["shell-fixes 3"],
        action: "Choose the other camera from the Camera submenu and wait for its picture, then choose the Tiny 2 Lite again.",
        expect: "Each choice switches the preview, and the menu checks the camera shown.",
        judge: Judge::Evidence,
        probes: &[
            Probe::Log("switching to camera [*]"),
            Probe::Log("first frame"),
        ],
        ..BASE
    },
    Step {
        id: "cameras-home-then-switch",
        group: "cameras",
        title: "Home, then an immediate switch",
        covers: &["preview-fixes 6"],
        setup: Some("Show the Tiny 2 Lite, aim it well away from centre and zoom in."),
        action: "Press H (Home) in the preview and at once choose the other camera from the Camera submenu. Wait 5 s.",
        expect: "The Tiny 2 Lite finishes both the pan and tilt and the zoom of Home: it points at centre, zoomed out.",
        judge: Judge::Evidence,
        probes: &[
            Probe::Log("switching to camera [*]"),
            Probe::PoseAfter {
                what: "home (pan and tilt within 2 degrees of 0, zoom within 2 of 0)",
                ok: at_home,
            },
        ],
    },
    Step {
        id: "cameras-a-then-b",
        group: "cameras",
        title: "Two quick choices",
        covers: &["app-final 4"],
        action: "Choose camera A and then camera B from the Camera submenu as fast as you can, reopening the menu at once. It shows best if camera discovery is slow, for example right after plugging a camera in.",
        expect: "The preview ends on B, and the menu checks B.",
        probes: &[Probe::Log(
            "switching to camera [*]|a later choice replaced camera [*]; not switching to it",
        )],
        ..BASE
    },
    Step {
        id: "cameras-wedged",
        group: "cameras",
        title: "Switching away from a camera whose open wedged",
        covers: &["capture-final 1", "capture-fixes 1"],
        action: "Have another app hold one camera exclusively and choose that camera, so its open wedges. Then choose the other camera.",
        expect: "The preview opens the other camera instead of staying on 'Starting the camera', and the abandoned open does not change the first camera's format.",
        probes: &[
            Probe::Log("switching to camera [*]"),
            Probe::Log("first frame"),
        ],
        ..BASE
    },
    Step {
        id: "cameras-quit-mid-switch",
        group: "cameras",
        title: "Quit during a switch",
        covers: &["shell-fixes 4"],
        action: "Choose the other camera and at once choose Quit camctl; before it exits, try Reconnect Camera and Sleep Camera from the menu. Once it has quit, press Enter, then launch camctl.app again.",
        expect: "Nothing acts on the closing preview, no new preview window opens, and camctl quits.",
        probes: &[
            Probe::Log("switching to camera [*]"),
            Probe::Log("quitting"),
            Probe::NoLog("reconnect asked for from the menu"),
            Probe::NoLog("camera asleep"),
            Probe::App { running: false },
        ],
        ..BASE
    },
    // VoiceOver.
    Step {
        id: "voiceover-pad-labels",
        group: "voiceover",
        title: "Pad buttons are announced",
        covers: &["ux 3"],
        action: "With VoiceOver on, hover the video so the pad shows, and move the VoiceOver cursor over each pad button.",
        expect: "Each button is announced by its label.",
        ..BASE
    },
    Step {
        id: "voiceover-pad-press",
        group: "voiceover",
        title: "Pad buttons with VO-Space",
        covers: &["app-final 1"],
        action: "With VoiceOver on, move to the Pan left button and press VO-Space. Do the same for Up, Down, Zoom in and Zoom out. Then hold each button with the mouse.",
        expect: "Each VO-Space moves one small step (Pan left pans left on the mirrored picture). Holding a button with the mouse still moves continuously.",
        probes: &[Probe::Pose],
        ..BASE
    },
    Step {
        id: "voiceover-shortcuts",
        group: "voiceover",
        title: "The shortcuts overlay with VoiceOver",
        covers: &["app-final 2"],
        action: "With VoiceOver on, press ? and explore the Keyboard Shortcuts dialog.",
        expect: "Each row reads in words, such as 'Left arrow: Pan left' and 'Escape: Hide these shortcuts', followed by the gesture rows, the 'Mouse and Trackpad' heading and 'Press ? or Esc to close'.",
        ..BASE
    },
    // Installed signed build.
    Step {
        id: "signed-start-at-login",
        group: "signed",
        title: "Start at Login",
        covers: &["docs 3"],
        action: "Choose Start at Login from the menu and look at the menu item while macOS waits for your approval. Choose it again, approve camctl in Login Items, then turn Start at Login off.",
        expect: "While macOS waits for approval the menu item shows a dash, and choosing it opens System Settings, General, Login Items.",
        probes: &[Probe::Log(
            "registered to start at login|could not change Start at Login: *",
        )],
        ..BASE
    },
    // Camera permission, last.
    Step {
        id: "permission-denied",
        group: "permission",
        title: "Camera access turned off",
        covers: &["ux 4"],
        action: "Open System Settings, Privacy & Security, Camera, and turn camctl off. Relaunch camctl.app, show the preview, and click Open Privacy Settings.",
        expect: "The window says camctl has no camera access, and the button opens Privacy & Security, Camera.",
        probes: &[Probe::Log("authorization")],
        ..BASE
    },
    Step {
        id: "permission-grant",
        group: "permission",
        title: "Granting camera access",
        covers: &["shell-fixes 5", "preview-fixes 4"],
        setup: Some(
            "Quit camctl.app and reset its camera permission: tccutil reset Camera us.ainslies.camctl",
        ),
        action: "Launch camctl.app, show the preview, and grant camera access when macOS asks. Wait for the picture.",
        expect: "After the grant the window goes straight to the camera starting (it does not stay on 'Camera access'), then picks and opens the camera.",
        probes: &[
            Probe::Log("ask_permission"),
            Probe::Log("camera * [*]"),
            Probe::Log("first frame"),
        ],
        ..BASE
    },
];

#[cfg(test)]
#[path = "hardware_steps_tests.rs"]
mod tests;
