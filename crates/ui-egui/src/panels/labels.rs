//! Label colours as the Project panel and the Timeline show them.

#![allow(dead_code)] // P3(project-w3): pj.A1, no reader yet

use craft_theme::color::Srgba;
use filmcraft_engine::settings::LabelPrefs;
use filmcraft_project::{HexColor, Label};

/// The colour of `label`, or of `custom` when it overrides the label's own.
pub(crate) fn rgba(labels: &LabelPrefs, label: Label, custom: Option<HexColor>) -> Srgba {
    // owed by project-w4: pj.A1, neutral until project-w4 writes it (the label's or the custom colour, opaque)
    let [r, g, b] = custom.map_or_else(|| labels.rgb(label), |c| c.0);
    Srgba::rgb(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0)
}

/// The name of `label` (`custom` marks a custom colour) as a translated label.
pub(crate) fn name(labels: &LabelPrefs, label: Label, custom: Option<HexColor>) -> craft_ui::runtime::env::Label {
    let _ = (labels, label, custom);
    todo!("pj.A1")
}
