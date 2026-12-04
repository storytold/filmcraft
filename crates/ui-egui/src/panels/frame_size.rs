//! Frame Size panel: one click sets the sequence picture size for vertical short-form, portrait,
//! square or landscape video, and says what happens to the clips already on the timeline: leave
//! them, fit them (whole picture visible) or fill the frame (picture cropped). It only runs
//! `sequence.setFrameSize`.
//!
//! The panel also starts cropping: its Crop button (`clip.crop`) adds the Crop effect to the
//! selected clip and shows drag handles on the Program monitor (`crop_handles`).
//!
//! Automation ids: `framesize.<preset>`, `framesize.clips.<keep|fit|fill>` and `framesize.crop`.

use egui::{Rect, vec2};
use filmcraft_engine::frame_size::PRESETS;
use serde_json::json;

use crate::FilmcraftApp;

/// What to do with the clips already placed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ClipMode {
    Keep,
    #[default]
    Fit,
    Fill,
}

impl ClipMode {
    fn id(self) -> &'static str {
        match self {
            ClipMode::Keep => "keep",
            ClipMode::Fit => "fit",
            ClipMode::Fill => "fill",
        }
    }
    fn label(self) -> &'static str {
        match self {
            ClipMode::Keep => tl!("Leave clips as they are"),
            ClipMode::Fit => tl!("Fit clips (whole picture, bars if shapes differ)"),
            ClipMode::Fill => tl!("Fill the frame (crop the picture)"),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FrameSizeDraft {
    pub clips: ClipMode,
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    let current = app.session.active_sequence().map(|q| (q.settings.width, q.settings.height));
    let enabled = app.session.is_enabled("sequence.setFrameSize");
    let mut chosen: Option<&'static str> = None;
    let mut crop = false;
    let can_crop = app.session.is_enabled("clip.crop");
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 6.0))).id_salt("frame-size-body"));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut child, |ui| {
        ui.set_max_width(ui.available_width() - 6.0);
        ui.add_space(6.0);
        let line = match current {
            Some((w, h)) => tlf!("Sequence size: {w} × {h}", w = w, h = h),
            None => tl!("Open a sequence to set its frame size.").to_string(),
        };
        ui.label(egui::RichText::new(line).color(t.text).size(12.5).strong());

        ui.add_space(8.0);
        ui.label(egui::RichText::new(tl!("Clips already on the timeline")).color(t.text).size(12.0));
        for mode in [ClipMode::Keep, ClipMode::Fit, ClipMode::Fill] {
            let r = ui.radio(app.ui.frame_size.clips == mode, mode.label());
            app.auto.add_response(&format!("framesize.clips.{}", mode.id()), &r, mode.label());
            if r.clicked() {
                app.ui.frame_size.clips = mode;
            }
        }

        ui.add_space(8.0);
        ui.label(egui::RichText::new(tl!("Crop the selected clip")).color(t.text).size(12.0));
        ui.label(egui::RichText::new(tl!("Drag the handles on the Program monitor to cut the picture.")).color(t.text_dim).size(11.5));
        let b = ui.add_enabled(can_crop, egui::Button::new(tl!("Crop")));
        app.auto.add_response("framesize.crop", &b, tl!("Crop"));
        crop = b.clicked();

        ui.add_space(8.0);
        ui.label(egui::RichText::new(tl!("Frame size")).color(t.text).size(12.0));
        for p in &PRESETS {
            let on = current == Some((p.width, p.height));
            let text = format!("{}  {}×{}  ·  {}", crate::i18n::t(p.label), p.width, p.height, crate::i18n::t(p.note));
            let b = ui.add_enabled(enabled, egui::Button::new(text.as_str()).selected(on).min_size(vec2(ui.available_width(), 0.0)));
            app.auto.add_response(&format!("framesize.{}", p.id), &b, &text);
            if b.clicked() {
                chosen = Some(p.id);
            }
        }
    });
    if crop && let Err(e) = app.session.execute("clip.crop", json!({})) {
        app.ui.status = e.to_string();
    }
    if let Some(preset) = chosen {
        let clips = app.ui.frame_size.clips.id();
        match app.session.execute("sequence.setFrameSize", json!({"preset": preset, "clips": clips})) {
            Ok(r) => app.ui.status = tlf!("Frame size set to {w} × {h}", w = r["width"].as_u64().unwrap_or(0), h = r["height"].as_u64().unwrap_or(0)),
            Err(e) => app.ui.status = e.to_string(),
        }
    }
}
