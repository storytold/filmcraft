//! The header in the title bar under each frame the main window can open with: over a macOS full-size content view
//! (the inset frame) Home and the mode tabs start after the traffic lights' room, as production's header reserved it.
//! In a frame FilmCraft draws itself, the bar's Close button closes the window the way File ▸ Exit does.

use std::sync::{Arc, mpsc::channel};

use crate::support::{Drive, builder, demo_session, driver, start};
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
