//! Saved text styles: named looks stored in the project that title text layers and caption tracks
//! link to (`LayerExtra::style`, `CaptionStyle::style`).
//!
//! A linked text keeps its own values (the layer parameters or the caption track style). The
//! engine writes the style's look into every linked text when the style changes, keeping the
//! text's local overrides (the values that differ from the style) on top, so renderers and export
//! read the resolved look without knowing about styles. [`resolved_look`] and [`is_modified`]
//! give the same answer from the model.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Project;
use crate::graphic_design::CharStyle;

/// Id of a saved text style (allocated from `Project::next_id`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TextStyleId(pub u64);

/// A named text look.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TextStyle {
    pub id: TextStyleId,
    pub name: String,
    /// Character formatting: font, style, size, fill, strokes…
    pub look: CharStyle,
    /// Paragraph alignment (0 left, 1 center, 2 right, 3 justify).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub align: Option<u32>,
    /// Tracking in 1/1000 em.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracking: Option<f32>,
    /// Extra line spacing in px.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leading: Option<f32>,
    /// Variable-font axis values by axis tag (user units); a linked text takes them as its own.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub axes: BTreeMap<String, f32>,
}

/// The JSON file written by `textStyle.export` and read by `textStyle.import`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextStyleFile {
    pub version: u32,
    pub styles: Vec<TextStyle>,
}

impl Project {
    pub fn text_style(&self, id: TextStyleId) -> Option<&TextStyle> {
        self.text_styles.iter().find(|s| s.id == id)
    }
    pub fn text_style_mut(&mut self, id: TextStyleId) -> Option<&mut TextStyle> {
        self.text_styles.iter_mut().find(|s| s.id == id)
    }
}

/// The look of a text linked to `style`: the style's look with the text's own values (`own`) on
/// top. Without a style (or with one that no longer exists) it is `own`.
pub fn resolved_look(project: &Project, own: &CharStyle, style: Option<TextStyleId>) -> CharStyle {
    match style.and_then(|id| project.text_style(id)) {
        Some(s) => s.look.merged(own),
        None => own.clone(),
    }
}

/// The fields of `own` that set a value the style also sets, but differently.
pub fn overrides(look: &CharStyle, own: &CharStyle) -> CharStyle {
    fn d<T: Clone + PartialEq>(l: &Option<T>, o: &Option<T>) -> Option<T> {
        match (l, o) {
            (Some(l), Some(o)) if l != o => Some(o.clone()),
            _ => None,
        }
    }
    CharStyle {
        font: d(&look.font, &own.font),
        font_style: d(&look.font_style, &own.font_style),
        size: d(&look.size, &own.size),
        fill: d(&look.fill, &own.fill),
        stroke: d(&look.stroke, &own.stroke),
        stroke_color: d(&look.stroke_color, &own.stroke_color),
        stroke2_color: d(&look.stroke2_color, &own.stroke2_color),
        stroke_width: d(&look.stroke_width, &own.stroke_width),
        stroke_type: d(&look.stroke_type, &own.stroke_type),
        stroke2: d(&look.stroke2, &own.stroke2),
        stroke2_width: d(&look.stroke2_width, &own.stroke2_width),
        stroke2_type: d(&look.stroke2_type, &own.stroke2_type),
        faux_bold: d(&look.faux_bold, &own.faux_bold),
        faux_italic: d(&look.faux_italic, &own.faux_italic),
        underline: d(&look.underline, &own.underline),
        strikethrough: d(&look.strikethrough, &own.strikethrough),
        tracking: d(&look.tracking, &own.tracking),
        baseline_shift: d(&look.baseline_shift, &own.baseline_shift),
        caps: d(&look.caps, &own.caps),
        axes: d(&look.axes, &own.axes),
    }
}

/// The values of `own` that differ from what `style` sets: look and paragraph fields (align,
/// tracking, leading).
pub fn text_overrides(style: &TextStyle, own: &TextStyle) -> TextStyle {
    fn d<T: PartialEq + Copy>(l: Option<T>, o: Option<T>) -> Option<T> {
        match (l, o) {
            (Some(l), Some(o)) if l != o => Some(o),
            _ => None,
        }
    }
    TextStyle {
        look: overrides(&style.look, &own.look),
        align: d(style.align, own.align),
        tracking: d(style.tracking, own.tracking),
        leading: d(style.leading, own.leading),
        axes: axis_overrides(&style.axes, &own.axes),
        ..Default::default()
    }
}

/// The axis values of `own` that `style` also sets, but differently.
pub fn axis_overrides(style: &BTreeMap<String, f32>, own: &BTreeMap<String, f32>) -> BTreeMap<String, f32> {
    own.iter().filter(|(k, v)| style.get(*k).is_some_and(|s| s != *v)).map(|(k, v)| (k.clone(), *v)).collect()
}

impl TextStyle {
    /// True when no look or paragraph field is set.
    pub fn sets_nothing(&self) -> bool {
        self.look.is_empty() && self.align.is_none() && self.tracking.is_none() && self.leading.is_none() && self.axes.is_empty()
    }
}

/// True when a text linked to `style` sets a value (look or paragraph field) the style sets
/// differently (a local edit). False for unlinked texts and links to missing styles. `own` must be
/// in the text's stored domain (for caption tracks use the engine's caption check, which quantizes
/// the style the way caption tracks store it).
pub fn is_modified(project: &Project, own: &TextStyle, style: Option<TextStyleId>) -> bool {
    style.and_then(|id| project.text_style(id)).is_some_and(|s| !text_overrides(s, own).sets_nothing())
}
