//! Reusable graphic styles and linked colour palettes stored with a project.
//!
//! A [`GraphicStyle`] is a named set of layer parameters (appearance, typography and shape
//! settings, never the layer's content or layout) that can be applied to another layer of the same
//! kind. A [`ColorPalette`] is a named list of colours; a layer colour parameter can link to one
//! palette slot ([`PaletteLink`], kept on the layer's extra data), so changing the palette updates
//! every layer that uses it. Both are optional project fields: older builds ignore them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Parameter ids a graphic style may carry: appearance, typography, shape corner styling and
/// opacity/scale/rotation, but not content (`text`, `name`), position or pinning.
pub const STYLE_PARAMS: &[&str] = &[
    // appearance
    "fill",
    "fill_color",
    "fill_kind",
    "gradient_start",
    "gradient_end",
    "gradient_angle",
    "gradient_offset",
    "stroke",
    "stroke_color",
    "stroke_width",
    "stroke_type",
    "stroke2",
    "stroke2_color",
    "stroke2_width",
    "stroke2_type",
    "background",
    "background_color",
    "background_opacity",
    "background_size",
    "background_radius",
    "shadow",
    "shadow_color",
    "shadow_opacity",
    "shadow_angle",
    "shadow_distance",
    "shadow_size",
    "shadow_blur",
    // transform (not position / anchor)
    "opacity",
    "scale",
    "scale_width",
    "uniform_scale",
    "rotation",
    // text typography
    "font",
    "font_style",
    "size",
    "align",
    "tracking",
    "kerning",
    "ligatures",
    "leading",
    "baseline_shift",
    "faux_bold",
    "faux_italic",
    "caps",
    "underline",
    "strikethrough",
    "box_width",
    "box_height",
    "vertical",
    // shape styling
    "sides",
    "corner_radius",
];

/// Whether `param` is a styleable layer parameter.
pub fn is_style_param(param: &str) -> bool {
    STYLE_PARAMS.contains(&param)
}

/// A reusable graphic style saved in a project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphicStyle {
    /// Stable id, unique in the project.
    pub id: String,
    /// Name shown to the user.
    pub name: String,
    /// `text` or `shape`: the kind of layer the style was made for.
    pub kind: String,
    /// Parameter id -> value, in the JSON shape `graphics.set` accepts.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Value>,
}

/// One colour of a palette, in sRGB straight RGBA.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaletteColor {
    /// Stable id, unique in its palette.
    pub id: String,
    /// Name shown to the user.
    pub name: String,
    pub color: [f32; 4],
}

/// A named colour palette that layers can link to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorPalette {
    /// Stable id, unique in the project.
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub colors: Vec<PaletteColor>,
}

/// A layer colour parameter linked to one slot of a palette.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaletteLink {
    pub palette: String,
    pub slot: String,
}

/// Parse `#rrggbb` or `#rrggbbaa` into sRGB straight RGBA (none on a malformed colour).
pub fn parse_hex_color(s: &str) -> Option<[f32; 4]> {
    filmcraft_color::parse_hex(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_params_cover_appearance_but_not_content() {
        assert!(is_style_param("fill_color"));
        assert!(is_style_param("shadow_opacity"));
        assert!(is_style_param("corner_radius"));
        assert!(!is_style_param("text"));
        assert!(!is_style_param("position"));
        assert!(!is_style_param("points"));
    }

    #[test]
    fn project_data_round_trips() {
        let style = GraphicStyle {
            id: "s1".into(),
            name: "Clean".into(),
            kind: "text".into(),
            params: BTreeMap::from([("fill_color".into(), serde_json::json!("#ffffff"))]),
        };
        let palette = ColorPalette {
            id: "p1".into(),
            name: "Brand".into(),
            colors: vec![PaletteColor { id: "ink".into(), name: "Ink".into(), color: [0.1, 0.2, 0.3, 1.0] }],
        };
        assert_eq!(serde_json::from_str::<GraphicStyle>(&serde_json::to_string(&style).unwrap()).unwrap(), style);
        assert_eq!(serde_json::from_str::<ColorPalette>(&serde_json::to_string(&palette).unwrap()).unwrap(), palette);
    }
}
