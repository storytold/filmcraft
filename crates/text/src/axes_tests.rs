//! Variable font axes: reporting, clamping, named instances and drawing at axis coordinates.

use std::collections::BTreeMap;

use crate::ParagraphStyle;
use crate::fonts::{self, VARIABLE_FAMILY};
use crate::layout::{TextStyle, layout_uncached};
use crate::render;

fn wght() -> fonts::FontAxis {
    fonts::axes(VARIABLE_FAMILY, "Regular").into_iter().find(|a| a.tag == "wght").expect("wght axis")
}

#[test]
fn bundled_variable_font_reports_wght_axis() {
    let a = wght();
    assert!(a.min < a.default && a.default < a.max, "{a:?}");
    assert!(!a.name.is_empty());
}

#[test]
fn static_font_has_no_axes() {
    assert!(fonts::axes(fonts::DEFAULT_FAMILY, "Regular").is_empty());
    assert!(fonts::named_instances(fonts::DEFAULT_FAMILY).is_empty());
}

#[test]
fn clamp_out_of_range() {
    let a = wght();
    let mut v = BTreeMap::from([("wght".to_string(), 5000.0)]);
    assert_eq!(fonts::clamp_axes(VARIABLE_FAMILY, "Regular", &v)["wght"], a.max);
    v.insert("wght".into(), f32::NAN);
    assert_eq!(fonts::clamp_axes(VARIABLE_FAMILY, "Regular", &v)["wght"], a.default);
    // tags the font lacks are dropped
    v.insert("zzzz".into(), 1.0);
    assert!(!fonts::clamp_axes(VARIABLE_FAMILY, "Regular", &v).contains_key("zzzz"));
}

fn ink(w: f32) -> usize {
    let st = TextStyle { family: VARIABLE_FAMILY.into(), size: 64.0, axes: BTreeMap::from([("wght".to_string(), w)]), ..Default::default() };
    let l = layout_uncached("Hi", &st, &ParagraphStyle::default());
    let (m, _, _) = render::rasterize(&l, &render::at(0.0, 0.0));
    m.a.iter().filter(|v| **v > 0.0).count()
}

#[test]
fn heavier_weight_draws_more_ink() {
    let a = wght();
    assert!(ink(a.max) > ink(a.min));
}

#[test]
fn named_instance_matches_coords() {
    let all = fonts::named_instances(VARIABLE_FAMILY);
    let w = |n: &str| all.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("{n} in {all:?}")).coords["wght"];
    assert!(w("Bold") > w("Regular"));
    // the instance's coordinates are inside the axis range
    let a = wght();
    assert!((a.min..=a.max).contains(&w("Bold")));
}

/// "Bold" on the variable font is emboldened synthetically only while no weight is given: with a
/// `wght` value the font draws that weight itself, without doubling it.
#[test]
fn weight_axis_replaces_synthetic_bold() {
    let bold = |axes: BTreeMap<String, f32>| {
        let st = TextStyle { family: VARIABLE_FAMILY.into(), style: "Bold".into(), size: 64.0, axes, ..Default::default() };
        layout_uncached("Hi", &st, &ParagraphStyle::default()).glyphs.iter().any(|g| g.synth_bold)
    };
    assert!(bold(BTreeMap::new()));
    assert!(!bold(BTreeMap::from([("wght".to_string(), wght().max)])));
}
