//! The header in the title bar under each frame the main window can open with: over a macOS full-size content view
//! (the inset frame) Home and the mode tabs start after the traffic lights' room, as production's header reserved it.
//! In a frame FilmCraft draws itself, the bar's Close button closes the window the way File ▸ Exit does.

use std::sync::{Arc, mpsc::channel};

use crate::support::{Drive, builder, demo_session, driver, painted_rects, start};
use craft::window::Layout;
use craft::window::desktop::{Desktop, DesktopKind};
use craft::window::policy::{CaptionFamily, Captions, Decision, Frame, MacInset};
use craft::window::system::NoWindows;
use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use filmcraft_ui_egui::{
    FilmcraftApp,
    framework::{HostServices, install_headless_framed},
};
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project in a main window the runtime was told was opened with `frame`, or with no decision.
    fn framed(frame: Option<Frame>) -> Self {
        let session = demo_session();
        let (tx, rx) = channel();
        let decision = frame.map(|frame| Decision {
            frame,
            overridden: None,
            desktop: Desktop { kind: DesktopKind::Other, ssd: None, gtk_theme: None, icon_theme: None },
        });
        let harness = builder().build_eframe(move |cc| {
            install_headless_framed(&cc.egui_ctx, Arc::new(NoWindows), HostServices::headless(), decision);
            FilmcraftApp::new(session, &cc.egui_ctx).with_control(rx)
        });
        start(Driver { harness, tx })
    }

    /// The left edges of Home and of the Import tab.
    fn starts(&mut self) -> (f64, f64) {
        (self.expect_rect("header.home")[0], self.expect_rect("header.mode.import")[0])
    }

    /// Clicks the title bar's Close button; whether the window was asked to close within a few frames.
    fn click_close(&mut self) -> bool {
        self.harness.get_by_role_and_label(Role::Button, "Close").click();
        (0..4).any(|_| {
            self.frames(1);
            self.sent(&egui::ViewportCommand::Close)
        })
    }

    /// The app sent `cmd` to the main window in the last frame.
    fn sent(&self, cmd: &egui::ViewportCommand) -> bool {
        self.harness.output().viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(cmd))
    }

    /// The modal scrim's painted colour at a point outside the centred dialog.
    fn backdrop_sample(&self, point: egui::Pos2) -> Option<egui::Color32> {
        painted_rects(&self.harness).iter().rev().find_map(|(rect, clip)| (clip.contains(point) && rect.rect.contains(point)).then_some(rect.fill))
    }
}

/// The traffic lights take the start of an inset frame's bar: Home and the Import tab begin after their room, not
/// under the lights (production: `header.rs` started at 104 points with `integrated_titlebar`, else at 14).
#[test]
fn the_header_starts_after_the_traffic_lights_of_an_inset_frame() {
    let lights = MacInset::default();
    let (home, import) = Driver::framed(Some(Frame::Inset(lights))).starts();
    assert!(home >= f64::from(lights.leading), "Home starts at {home}, under the traffic lights' {} points", lights.leading);
    assert!(import > home, "the Import tab ({import}) follows Home ({home})");
}

/// A window the OS frames (and a harness with no decision) has no lights over the bar: the header keeps only its
/// padding at the start, as production's did off macOS.
#[test]
fn the_header_starts_at_the_edge_without_the_inset_frame() {
    let leading = f64::from(MacInset::default().leading);
    for frame in [Some(Frame::Native), None] {
        let (home, _) = Driver::framed(frame.clone()).starts();
        assert!(home < leading, "Home starts at {home} under {frame:?}, as if traffic lights took the start");
    }
}

/// #5683: where FilmCraft draws the window's caption buttons (Windows, and Linux desktops that leave the frame to the
/// app), Close asks the window to close, and the close it asks for keeps the window open while unsaved changes ask.
#[test]
fn the_close_button_of_an_integrated_frame_closes_the_window_through_the_save_prompt() {
    let captions = Captions { family: CaptionFamily::Windows, layout: Layout::default() };
    let mut d = Driver::framed(Some(Frame::Integrated(captions)));
    assert!(d.click_close(), "Close asks the window to close");

    d.exec("markers.markIn", json!({"seconds": 1.0}));
    assert!(d.app().session.is_dirty());
    assert!(d.click_close(), "with unsaved changes too: the close is what asks about them");
    // the window system answers the command with its close request
    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(1);
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "the window stays open");
    d.frames(2);
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    assert!(dialogs.as_array().unwrap().iter().any(|dialog| dialog["key"] == "quit"), "the save prompt asks: {dialogs}");
}

/// A window-close save prompt dims the editor behind it without changing its accessible choices or Cancel behavior.
#[test]
#[expect(clippy::disallowed_methods, reason = "the test names the shade the dialog host paints, which no token of the app holds")]
fn the_quit_prompt_shades_the_workspace_and_cancel_restores_it() {
    let captions = Captions { family: CaptionFamily::Windows, layout: Layout::default() };
    let mut d = Driver::framed(Some(Frame::Integrated(captions)));
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    d.frames(2);
    let outside = egui::pos2(1570.0, 910.0);
    let before = d.backdrop_sample(outside);
    assert!(before.is_some(), "the workspace has a painted surface at the sample point");
    assert_ne!(before, Some(egui::Color32::from_black_alpha(100)));

    d.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    d.frames(1);
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "the dirty window stays open for the decision");
    d.frames(2);
    let dialogs = d.ok("ui.inspect", json!({}))["dialogs"].clone();
    assert!(dialogs.as_array().unwrap().iter().any(|dialog| dialog["key"] == "quit"), "the save prompt asks: {dialogs}");
    for label in ["Save", "Don't Save", "Cancel"] {
        d.harness.get_by_role_and_label(Role::Button, label);
    }
    d.frames(2);
    assert_eq!(
        d.backdrop_sample(outside),
        Some(egui::Color32::from_black_alpha(100)),
        "the quit prompt paints its scrim across the workspace outside the centered dialog"
    );

    d.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": "cancel"}));
    d.frames(3);
    assert!(d.app().session.is_dirty() && !d.app().quit_confirmed, "Cancel keeps the edited project open");
    assert!(!d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "quit"));
    assert_eq!(d.backdrop_sample(outside), before, "Cancel restores the same undimmed workspace sample");
}
