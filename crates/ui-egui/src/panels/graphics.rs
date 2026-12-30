//! Graphics UI (M10.2): the graphics tools and controls of the Program canvas for graphic clips,
//! and the graphic sections of the Properties / Essential Graphics panels.
//!
//! On the Program canvas (`canvas_controls`, then the tool `active_tool` hands to the canvas's
//! tool host, then `finish`, which runs what the tool asked for):
//! - **Selection tool:** a click selects a layer (Shift adds or removes it, ⌘/Ctrl removes it), a
//!   click on empty picture lets go of the layers; a drag moves the layer, or every selected layer
//!   when it is one of them, snapping as the Program monitor snaps. A double click on a text layer
//!   edits its text with all of it selected; on any other picture it selects that clip's Motion.
//! - **Selected layers** get a transform box: point text scales about its anchor point, a
//!   paragraph-text box is resized and its text re-wraps, a shape's Size follows the handle, and a
//!   path stretches. The anchor point moves alone. A rectangle also has a corner-radius widget that
//!   rounds all four corners. The layer whose text is being typed into is outlined in red.
//! - **Type tool (T):** click on empty picture → a new point-text layer (in the selected graphic
//!   clip under the playhead, else a new graphic clip) with a caret; drag on empty picture → a new
//!   paragraph-text layer whose box is the dragged rectangle; click on a text layer → caret at the
//!   click. **Vertical Type** makes vertical point text.
//! - **Rectangle / Ellipse tools:** drag out a shape. **Pen tool:** click corner points; click the
//!   first point (or press Enter) to close the path, which needs three points.
//!
//! All edits go through `graphics.*` commands; a box or corner drag is one undo step. Automation
//! ids: `program.layer.<clip>.<layer>` (every visible layer, and its box), the box's parts
//! `program.layer.<clip>.<layer>.<part>`, the corner widget's
//! `program.layer.<clip>.<layer>.corner.<part>`, `program.textEdit`, `graphics.*` in the panels.

use egui::{Pos2, Rect, pos2};
use filmcraft_engine::Session;
use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::graphic::{self, LayerContent, LayerSpec, eval_layer, layer_display_name, layer_indices};
use filmcraft_project::{ClipId, EffectInstance, ItemKind, ParamValue, TrackItem};
use filmcraft_render::graphic_clip::{layer_local_bounds, layer_matrix, text_layout};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::state::{GfxEdit, Tool};

mod canvas;
mod handles;
mod layer_identity;
mod overlay;
mod properties;
pub(crate) mod session;
pub(crate) mod text_properties;
mod tools;

pub use canvas::visible_layers;

pub(crate) use canvas::unscale;
use canvas::{screen_scale, sp};
pub(crate) use overlay::{canvas_controls, deselect_on_monitor};
pub use properties::properties;
pub(crate) use properties::{color_hex, property_section, section_rows};
pub(crate) use tools::{GraphicsTools, active_tool, finish, select_tool};

pub(super) fn text_of(spec: &LayerSpec) -> Option<&filmcraft_project::graphic::TextProps> {
    match &spec.content {
        LayerContent::Text(t) => Some(t),
        _ => None,
    }
}

/// A graphic layer visible at the playhead, with its layer→screen transform.
pub struct LayerView {
    pub clip: ClipId,
    pub layer: usize,
    pub spec: LayerSpec,
    pub to_screen: Affine,
    /// Graphic canvas → screen (the clip's Motion and the monitor fit).
    pub canvas_to_screen: Affine,
    pub local: [f32; 4],
    /// Its track is locked: the layer shows and takes no edit on the monitor.
    pub locked: bool,
}

impl LayerView {
    pub fn quad(&self) -> [Pos2; 4] {
        let b = self.local;
        [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])].map(|(x, y)| sp(&self.to_screen, x, y))
    }
    fn to_local(&self, p: Pos2) -> Option<(f32, f32)> {
        let v = self.to_screen.inverse()?.apply(Vec2::new(p.x as f64, p.y as f64));
        Some((v.x as f32, v.y as f32))
    }
    /// Whether `p` is on the layer's box grown by `pad`, both in the units `to_screen` maps to.
    fn within(&self, p: Pos2, pad: f32) -> bool {
        let pad = pad / screen_scale(&self.to_screen).max(1e-6);
        self.to_local(p).is_some_and(|(x, y)| x >= self.local[0] - pad && x <= self.local[2] + pad && y >= self.local[1] - pad && y <= self.local[3] + pad)
    }
    pub(crate) fn is_text(&self) -> bool {
        matches!(self.spec.content, LayerContent::Text(_))
    }
}

/// Whether a clip id is a graphic clip in the active sequence.
pub fn is_graphic_clip(app: &FilmcraftApp, c: ClipId) -> bool {
    app.session
        .active_sequence()
        .and_then(|q| q.find_item(c))
        .and_then(|(_, it)| app.session.project.item(it.item))
        .is_some_and(|p| matches!(p.kind, ItemKind::Graphic { .. }))
}

/// The selected graphic clip, if any.
pub fn selected_graphic(app: &FilmcraftApp) -> Option<(ClipId, TrackItem)> {
    let q = app.session.active_sequence()?;
    app.session.state.selection.iter().copied().find(|c| is_graphic_clip(app, *c)).and_then(|c| q.find_item(c).map(|(_, it)| (c, it.clone())))
}

/// Whether the Properties panel should show the graphic editor.
pub fn graphic_selected(app: &FilmcraftApp) -> bool {
    selected_graphic(app).is_some()
}
