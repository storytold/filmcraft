//! Saved text styles (`textStyle.*`): named looks stored in the project, linked from title text
//! layers and caption tracks.
//!
//! A linked text keeps its look in its own values (layer parameters, caption track style). When a
//! style changes, every linked text gets the new look with its local overrides (the values that
//! differed from the old look) kept on top, so the renderer and export read the resolved look
//! ([`filmcraft_project::resolved_look`]) without knowing about styles.
//!
//! Targets: `clip` (every text layer of a graphic clip; `from` reads the first one) or
//! `captionTrack` (an id or `"C1"`…). Without either, the first selected clip is used.

use std::path::Path;

use serde_json::{Value, json};

use filmcraft_project::graphic::{AXIS_PARAM_PREFIX, TEXT_LAYER, axis_param, is_layer};
use filmcraft_project::text_style::text_overrides as local_overrides;
use filmcraft_project::{CaptionAlign, CaptionStyle, CharStyle, ClipId, EffectInstance, ParamValue, Project, TextStyle, TextStyleFile, TextStyleId, TrackId};

use crate::commands::{CommandSpec, always, bad, str_p, u64_p};
use crate::{EngineError, Result, Session};

const FILE_VERSION: u32 = 1;
const MAX_NAME_CHARS: usize = 100;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_STYLES: usize = 500;

#[derive(Clone, Copy, Debug)]
enum Target {
    /// A graphic clip; with a layer index (as `graphics.*` count layers) only that layer.
    Clip(ClipId, Option<usize>),
    Track(TrackId),
}

fn target(s: &Session, p: &Value, id: &str) -> Result<Target> {
    if let Some(c) = u64_p(p, "clip") {
        return Ok(Target::Clip(ClipId(c), u64_p(p, "layer").map(|l| l as usize)));
    }
    if let Some(t) = p.get("captionTrack") {
        let tid = crate::captions::track_param(s, &json!({ "track": t })).ok_or_else(|| bad(id, "no such caption track"))?;
        return Ok(Target::Track(tid));
    }
    s.state.selection.first().map(|c| Target::Clip(*c, None)).ok_or_else(|| bad(id, "need `clip` or `captionTrack`"))
}

fn style_id(p: &Value, id: &str) -> Result<TextStyleId> {
    u64_p(p, "id").map(TextStyleId).ok_or_else(|| bad(id, "need the text style `id`"))
}

fn name_p(p: &Value, id: &str) -> Result<String> {
    let n = str_p(p, "name").map(str::trim).unwrap_or_default();
    if n.is_empty() || n.chars().count() > MAX_NAME_CHARS || n.chars().any(char::is_control) {
        return Err(bad(id, format!("name must be 1 to {MAX_NAME_CHARS} characters without control characters")));
    }
    Ok(n.to_string())
}

// ---- reading and writing a text's look ----

fn pv<'a>(e: &'a EffectInstance, k: &str) -> Option<&'a ParamValue> {
    e.param(k).map(|p| &p.value)
}
fn f32_of(e: &EffectInstance, k: &str) -> Option<f32> {
    match pv(e, k) {
        Some(ParamValue::Float(v)) => Some(*v as f32),
        _ => None,
    }
}
fn bool_of(e: &EffectInstance, k: &str) -> Option<bool> {
    match pv(e, k) {
        Some(ParamValue::Bool(v)) => Some(*v),
        _ => None,
    }
}
fn choice_of(e: &EffectInstance, k: &str) -> Option<u32> {
    match pv(e, k) {
        Some(ParamValue::Choice(v)) => Some(*v),
        _ => None,
    }
}
fn color_of(e: &EffectInstance, k: &str) -> Option<[f32; 4]> {
    match pv(e, k) {
        Some(ParamValue::Color(v)) => Some(*v),
        _ => None,
    }
}
fn text_of(e: &EffectInstance, k: &str) -> Option<String> {
    match pv(e, k) {
        Some(ParamValue::Text(v)) => Some(v.clone()),
        _ => None,
    }
}

/// A text layer's look (static parameter values; the registry default for unset ones).
fn read_layer(e: &EffectInstance) -> TextStyle {
    let def = filmcraft_project::find_effect(&e.effect).map(|d| d.instance());
    let get = |k: &str| e.param(k).or_else(|| def.as_ref().and_then(|d| d.param(k))).map(|p| p.value.clone());
    let axes: std::collections::BTreeMap<String, f32> = e
        .params
        .iter()
        .filter_map(|(k, p)| Some((k.strip_prefix(AXIS_PARAM_PREFIX)?.to_string(), p.value.as_f64()? as f32)))
        .filter(|(k, v)| !k.is_empty() && v.is_finite())
        .collect();
    let mut full = EffectInstance { params: Default::default(), ..e.clone() };
    for k in [
        "font",
        "font_style",
        "size",
        "fill",
        "fill_color",
        "stroke",
        "stroke_color",
        "stroke_width",
        "stroke_type",
        "stroke2",
        "stroke2_color",
        "stroke2_width",
        "stroke2_type",
        "faux_bold",
        "faux_italic",
        "underline",
        "strikethrough",
        "baseline_shift",
        "caps",
        "align",
        "tracking",
        "leading",
    ] {
        if let Some(v) = get(k) {
            full.params.insert(k.to_string(), filmcraft_project::Param::new(v));
        }
    }
    let e = &full;
    let look = CharStyle {
        font: text_of(e, "font"),
        font_style: text_of(e, "font_style"),
        size: f32_of(e, "size"),
        fill: if bool_of(e, "fill").unwrap_or(true) { color_of(e, "fill_color") } else { Some([0.0; 4]) },
        stroke: bool_of(e, "stroke"),
        stroke_color: color_of(e, "stroke_color"),
        stroke2_color: color_of(e, "stroke2_color"),
        stroke_width: f32_of(e, "stroke_width"),
        stroke_type: choice_of(e, "stroke_type"),
        stroke2: bool_of(e, "stroke2"),
        stroke2_width: f32_of(e, "stroke2_width"),
        stroke2_type: choice_of(e, "stroke2_type"),
        faux_bold: bool_of(e, "faux_bold"),
        faux_italic: bool_of(e, "faux_italic"),
        underline: bool_of(e, "underline"),
        strikethrough: bool_of(e, "strikethrough"),
        tracking: None,
        baseline_shift: f32_of(e, "baseline_shift"),
        caps: choice_of(e, "caps"),
        axes: None,
    };
    TextStyle { look, align: choice_of(e, "align"), tracking: f32_of(e, "tracking"), leading: f32_of(e, "leading"), axes, ..Default::default() }
}

/// Write the fields `t` sets into a text layer's parameters. A parameter whose value already
/// equals the new one is left alone (keeping its keyframes); a changed one becomes a static value.
fn write_layer(e: &mut EffectInstance, t: &TextStyle) {
    let mut set = |k: &str, v: ParamValue| {
        if e.param(k).is_some_and(|p| p.value == v) {
            return;
        }
        e.params.insert(k.to_string(), filmcraft_project::Param::new(v));
    };
    let l = &t.look;
    if let Some(v) = &l.font {
        set("font", ParamValue::Text(v.clone()));
    }
    if let Some(v) = &l.font_style {
        set("font_style", ParamValue::Text(v.clone()));
    }
    if let Some(v) = l.size {
        set("size", ParamValue::Float(f64::from(v)));
    }
    if let Some(v) = l.fill {
        set("fill", ParamValue::Bool(v[3] > 0.0));
        if v[3] > 0.0 {
            set("fill_color", ParamValue::Color(v));
        }
    }
    let floats = [
        ("stroke_width", l.stroke_width),
        ("stroke2_width", l.stroke2_width),
        ("baseline_shift", l.baseline_shift),
        ("tracking", t.tracking),
        ("leading", t.leading),
    ];
    for (k, v) in floats {
        if let Some(v) = v {
            set(k, ParamValue::Float(f64::from(v)));
        }
    }
    let bools = [
        ("stroke", l.stroke),
        ("stroke2", l.stroke2),
        ("faux_bold", l.faux_bold),
        ("faux_italic", l.faux_italic),
        ("underline", l.underline),
        ("strikethrough", l.strikethrough),
    ];
    for (k, v) in bools {
        if let Some(v) = v {
            set(k, ParamValue::Bool(v));
        }
    }
    for (k, v) in [("stroke_type", l.stroke_type), ("stroke2_type", l.stroke2_type), ("caps", l.caps), ("align", t.align)] {
        if let Some(v) = v {
            set(k, ParamValue::Choice(v));
        }
    }
    for (k, v) in [("stroke_color", l.stroke_color), ("stroke2_color", l.stroke2_color)] {
        if let Some(v) = v {
            set(k, ParamValue::Color(v));
        }
    }
    for (tag, v) in &t.axes {
        set(&axis_param(tag), ParamValue::Float(f64::from(*v)));
    }
}

fn u8_to_f(c: [u8; 4]) -> [f32; 4] {
    c.map(|v| f32::from(v) / 255.0)
}
fn f_to_u8(c: [f32; 4]) -> [u8; 4] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn read_caption(c: &CaptionStyle) -> TextStyle {
    let look = CharStyle {
        font: Some(c.font.clone()),
        font_style: Some(c.font_style.clone()),
        size: Some(c.size),
        fill: Some(u8_to_f(c.color)),
        stroke: Some(c.outline > 0.0),
        stroke_color: Some(u8_to_f(c.outline_color)),
        stroke_width: Some(c.outline),
        ..Default::default()
    };
    let align = match c.align {
        CaptionAlign::Left => 0,
        CaptionAlign::Center => 1,
        CaptionAlign::Right => 2,
    };
    TextStyle { look, align: Some(align), axes: c.axes.clone(), ..Default::default() }
}

fn write_caption(c: &mut CaptionStyle, t: &TextStyle) {
    let l = &t.look;
    if let Some(v) = &l.font {
        c.font = v.clone();
    }
    if let Some(v) = &l.font_style {
        c.font_style = v.clone();
    }
    if let Some(v) = l.size {
        c.size = v.clamp(4.0, 400.0);
    }
    if let Some(v) = l.fill {
        c.color = f_to_u8(v);
    }
    if let Some(v) = l.stroke_color {
        c.outline_color = f_to_u8(v);
    }
    if let Some(v) = l.stroke_width {
        c.outline = v.clamp(0.0, 40.0);
    }
    if l.stroke == Some(false) {
        c.outline = 0.0;
    }
    c.axes.extend(t.axes.iter().map(|(k, v)| (k.clone(), *v)));
    match t.align {
        Some(0) => c.align = CaptionAlign::Left,
        Some(1) => c.align = CaptionAlign::Center,
        Some(2) => c.align = CaptionAlign::Right,
        _ => {}
    }
}

/// `t` as a caption track would store it: colours quantized to 0–255, size and outline clamped,
/// outline on/off following its width, and no alignment captions cannot show. Comparing a caption
/// track's look against this (not against `t`) keeps a freshly styled track unmodified.
fn caption_domain(t: &TextStyle) -> TextStyle {
    let mut t = t.clone();
    let l = &mut t.look;
    l.size = l.size.map(|v| v.clamp(4.0, 400.0));
    l.fill = l.fill.map(|c| u8_to_f(f_to_u8(c)));
    l.stroke_color = l.stroke_color.map(|c| u8_to_f(f_to_u8(c)));
    l.stroke_width = l.stroke_width.map(|v| v.clamp(0.0, 40.0));
    if l.stroke == Some(false) {
        l.stroke_width = Some(0.0);
    } else if let Some(w) = l.stroke_width {
        l.stroke = Some(w > 0.0);
    }
    if t.align.is_some_and(|a| a > 2) {
        t.align = None;
    }
    t
}

/// True when a caption track linked to a style has a local edit (a value the style sets
/// differently, compared the way the track stores it). False when unlinked.
pub fn caption_track_is_modified(project: &Project, c: &CaptionStyle) -> bool {
    c.style.and_then(|id| project.text_style(id)).is_some_and(|s| !local_overrides(&caption_domain(s), &read_caption(c)).sets_nothing())
}

/// True when a title text layer linked to a style has a local edit (look or paragraph field).
/// False when unlinked or not a text layer.
pub fn text_layer_is_modified(project: &Project, e: &EffectInstance) -> bool {
    is_text_layer(e) && filmcraft_project::is_modified(project, &read_layer(e), e.layer.as_ref().and_then(|x| x.style))
}

/// `style` with `over` on top.
fn with_overrides(style: &TextStyle, over: &TextStyle) -> TextStyle {
    TextStyle {
        look: style.look.merged(&over.look),
        align: over.align.or(style.align),
        tracking: over.tracking.or(style.tracking),
        leading: over.leading.or(style.leading),
        axes: style.axes.iter().chain(&over.axes).map(|(k, v)| (k.clone(), *v)).collect(),
        ..Default::default()
    }
}

fn is_text_layer(e: &EffectInstance) -> bool {
    is_layer(e) && e.effect == TEXT_LAYER
}

/// The text's own look (from `from`).
fn read_target(s: &Session, t: Target, id: &str) -> Result<TextStyle> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    match t {
        Target::Clip(c, layer) => {
            let (_, it) = q.find_item(c).ok_or_else(|| bad(id, "no such clip"))?;
            let only = layer.map(|l| filmcraft_project::graphic::layer_indices(&it.effects).get(l).copied());
            it.effects
                .iter()
                .enumerate()
                .filter(|(i, _)| only.is_none_or(|o| o == Some(*i)))
                .map(|(_, e)| e)
                .find(|e| is_text_layer(e))
                .map(read_layer)
                .ok_or_else(|| bad(id, "the clip has no text layer"))
        }
        Target::Track(tid) => q.caption_track(tid).map(|t| read_caption(&t.style)).ok_or_else(|| bad(id, "no such caption track")),
    }
}

/// Run `f` on every text the target names with its link and own look; `f` may change the link
/// and returns the look to write, if any.
fn for_target(
    pr: &mut Project,
    seq: filmcraft_project::ItemId,
    t: Target,
    id: &str,
    mut f: impl FnMut(&mut Option<TextStyleId>, &TextStyle) -> Option<TextStyle>,
) -> Result<()> {
    let q = pr.sequence_mut(seq).ok_or(EngineError::NoSequence)?;
    match t {
        Target::Clip(c, layer) => {
            let (_, it) = q.find_item_mut(c).ok_or_else(|| bad(id, "no such clip"))?;
            let only = layer.map(|l| filmcraft_project::graphic::layer_indices(&it.effects).get(l).copied());
            let mut any = false;
            for (_, e) in it.effects.iter_mut().enumerate().filter(|(i, e)| only.is_none_or(|o| o == Some(*i)) && is_text_layer(e)) {
                any = true;
                let mut link = e.layer.as_ref().and_then(|x| x.style);
                if let Some(new) = f(&mut link, &read_layer(e)) {
                    write_layer(e, &new);
                }
                if link.is_some() || e.layer.is_some() {
                    e.layer.get_or_insert_with(Default::default).style = link;
                }
            }
            if !any {
                return Err(bad(id, "the clip has no text layer"));
            }
        }
        Target::Track(tid) => {
            let tr = q.caption_track_mut(tid).ok_or_else(|| bad(id, "no such caption track"))?;
            let mut link = tr.style.style;
            if let Some(new) = f(&mut link, &read_caption(&tr.style)) {
                write_caption(&mut tr.style, &new);
            }
            tr.style.style = link;
        }
    }
    Ok(())
}

/// Every text in the project linked to `id`: rewrite its look with `f(own) -> new`, and its link
/// with `relink`.
/// `f(own, caption)` gets `caption` true for caption tracks.
fn for_linked(pr: &mut Project, id: TextStyleId, mut f: impl FnMut(&TextStyle, bool) -> TextStyle, relink: Option<TextStyleId>) {
    for item in pr.items.values_mut() {
        let Some(q) = item.as_sequence_mut() else { continue };
        for tr in q.all_tracks_mut() {
            for it in &mut tr.items {
                for e in it.effects.iter_mut().filter(|e| is_text_layer(e)) {
                    if e.layer.as_ref().and_then(|x| x.style) == Some(id) {
                        let new = f(&read_layer(e), false);
                        write_layer(e, &new);
                        if let Some(x) = e.layer.as_mut() {
                            x.style = relink;
                        }
                    }
                }
            }
        }
        for tr in &mut q.caption_tracks {
            if tr.style.style == Some(id) {
                let new = f(&read_caption(&tr.style), true);
                write_caption(&mut tr.style, &new);
                tr.style.style = relink;
            }
        }
    }
}

fn existing(s: &Session, id: TextStyleId, cmd: &str) -> Result<TextStyle> {
    s.project.text_style(id).cloned().ok_or_else(|| bad(cmd, "no such text style"))
}

/// Change a style to `new` and carry the change to every linked text (keeping its overrides).
fn restyle(pr: &mut Project, old: &TextStyle, new: TextStyle) {
    let id = old.id;
    let old_caption = caption_domain(old);
    for_linked(
        pr,
        id,
        |own, caption| {
            let old = if caption { &old_caption } else { old };
            with_overrides(&new, &local_overrides(old, own))
        },
        Some(id),
    );
    if let Some(s) = pr.text_style_mut(id) {
        *s = new;
    }
}

/// Apply look fields given as parameters (`font`, `fontStyle`, `size`, `fill`, `align`…).
fn look_from_params(base: &TextStyle, p: &Value, cmd: &str) -> Result<TextStyle> {
    let mut t = base.clone();
    if let Some(look) = p.get("look") {
        let over: CharStyle = serde_json::from_value(look.clone()).map_err(|e| bad(cmd, format!("bad `look`: {e}")))?;
        t.look = t.look.merged(&over);
    }
    let f = |k: &str| p.get(k).and_then(Value::as_f64).map(|v| v as f32);
    if let Some(v) = str_p(p, "font") {
        t.look.font = Some(v.to_string());
    }
    if let Some(v) = str_p(p, "fontStyle") {
        t.look.font_style = Some(v.to_string());
    }
    if let Some(v) = f("size") {
        if !(v.is_finite() && v > 0.0) {
            return Err(bad(cmd, "size must be positive"));
        }
        t.look.size = Some(v);
    }
    if let Some(v) = p.get("fill") {
        let c: [f32; 4] = serde_json::from_value(v.clone()).map_err(|_| bad(cmd, "fill is [r,g,b,a] in 0..1"))?;
        t.look.fill = Some(c);
    }
    if let Some(v) = u64_p(p, "align") {
        t.align = Some(v.min(3) as u32);
    }
    if let Some(v) = f("tracking") {
        t.tracking = Some(v);
    }
    if let Some(v) = f("leading") {
        t.leading = Some(v);
    }
    Ok(t)
}

fn create(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.create";
    let name = name_p(p, cmd)?;
    let from = target(s, p.get("from").unwrap_or(p), cmd)?;
    let own = read_target(s, from, cmd)?;
    let seq = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let id = s.edit("New Text Style", |pr, _| {
        if pr.text_styles.len() >= MAX_STYLES {
            return Err(bad(cmd, format!("a project holds at most {MAX_STYLES} text styles")));
        }
        let id = TextStyleId(pr.alloc_id());
        pr.text_styles.push(TextStyle { id, name, ..own });
        // the text it was made from is linked to it
        for_target(pr, seq, from, cmd, |link, _| {
            *link = Some(id);
            None
        })?;
        Ok(id)
    })?;
    Ok(json!({"id": id.0}))
}

fn apply(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.apply";
    let id = style_id(p, cmd)?;
    let style = existing(s, id, cmd)?;
    let t = target(s, p, cmd)?;
    let seq = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    s.edit("Apply Text Style", |pr, _| {
        for_target(pr, seq, t, cmd, |link, _| {
            *link = Some(id);
            Some(style.clone())
        })
    })?;
    Ok(json!({"id": id.0}))
}

fn update(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.update";
    let id = style_id(p, cmd)?;
    let old = existing(s, id, cmd)?;
    let new = look_from_params(&old, p, cmd)?;
    s.edit("Edit Text Style", |pr, _| {
        restyle(pr, &old, new);
        Ok(())
    })?;
    Ok(json!({"id": id.0}))
}

fn redefine(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.redefine";
    let id = style_id(p, cmd)?;
    let old = existing(s, id, cmd)?;
    let from = target(s, p.get("from").ok_or_else(|| bad(cmd, "need `from`"))?, cmd)?;
    let own = read_target(s, from, cmd)?;
    let new = TextStyle { id, name: old.name.clone(), ..own };
    s.edit("Redefine Text Style", |pr, _| {
        // the source text matches the new definition, so it is no longer modified
        restyle(pr, &old, new);
        Ok(())
    })?;
    Ok(json!({"id": id.0}))
}

fn reset(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.reset";
    let t = target(s, p, cmd)?;
    let seq = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    s.edit("Reset to Text Style", |pr, _| {
        let styles = pr.text_styles.clone();
        for_target(pr, seq, t, cmd, |link, _| link.and_then(|id| styles.iter().find(|x| x.id == id)).cloned())
    })?;
    Ok(Value::Null)
}

fn unlink(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.unlink";
    let t = target(s, p, cmd)?;
    let seq = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    s.edit("Unlink Text Style", |pr, _| for_target(pr, seq, t, cmd, |link, _| link.take().and(None)))?;
    Ok(Value::Null)
}

fn rename(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.rename";
    let id = style_id(p, cmd)?;
    existing(s, id, cmd)?;
    let name = name_p(p, cmd)?;
    s.edit("Rename Text Style", |pr, _| {
        if let Some(st) = pr.text_style_mut(id) {
            st.name = name;
        }
        Ok(())
    })?;
    Ok(json!({"id": id.0}))
}

fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.duplicate";
    let id = style_id(p, cmd)?;
    let old = existing(s, id, cmd)?;
    let new = s.edit("Duplicate Text Style", |pr, _| {
        if pr.text_styles.len() >= MAX_STYLES {
            return Err(bad(cmd, format!("a project holds at most {MAX_STYLES} text styles")));
        }
        let new = TextStyleId(pr.alloc_id());
        let name: String = format!("{} copy", old.name).chars().take(MAX_NAME_CHARS).collect();
        pr.text_styles.push(TextStyle { id: new, name, ..old });
        Ok(new)
    })?;
    Ok(json!({"id": new.0}))
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.delete";
    let id = style_id(p, cmd)?;
    existing(s, id, cmd)?;
    s.edit("Delete Text Style", |pr, _| {
        // linked texts already carry the resolved look in their own values: keep it, drop the link
        for_linked(pr, id, |own, _| own.clone(), None);
        pr.text_styles.retain(|x| x.id != id);
        Ok(())
    })?;
    Ok(Value::Null)
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.export";
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "need `path`"))?;
    let ids: Vec<TextStyleId> = match p.get("ids").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(Value::as_u64).map(TextStyleId).collect(),
        None => s.project.text_styles.iter().map(|x| x.id).collect(),
    };
    let mut styles = Vec::new();
    for id in &ids {
        styles.push(existing(s, *id, cmd)?);
    }
    let file = TextStyleFile { version: FILE_VERSION, styles };
    let bytes = serde_json::to_vec_pretty(&file).map_err(|e| bad(cmd, e.to_string()))?;
    std::fs::write(Path::new(path), bytes).map_err(|e| bad(cmd, format!("cannot write `{path}`: {e}")))?;
    Ok(json!({"count": file.styles.len()}))
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "textStyle.import";
    let path = str_p(p, "path").ok_or_else(|| bad(cmd, "need `path`"))?;
    let meta = std::fs::metadata(path).map_err(|e| bad(cmd, format!("cannot read `{path}`: {e}")))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(bad(cmd, "the text style file is too large"));
    }
    let bytes = std::fs::read(path).map_err(|e| bad(cmd, format!("cannot read `{path}`: {e}")))?;
    let file: TextStyleFile = serde_json::from_slice(&bytes).map_err(|e| bad(cmd, format!("not a text style file: {e}")))?;
    if file.version != FILE_VERSION {
        return Err(bad(cmd, format!("unsupported text style file version {}", file.version)));
    }
    let ids = s.edit("Import Text Styles", |pr, _| {
        if pr.text_styles.len() + file.styles.len() > MAX_STYLES {
            return Err(bad(cmd, format!("a project holds at most {MAX_STYLES} text styles")));
        }
        let mut ids = Vec::new();
        for mut st in file.styles {
            st.id = TextStyleId(pr.alloc_id());
            st.name = st.name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME_CHARS).collect();
            if st.name.is_empty() {
                st.name = "Imported style".into();
            }
            ids.push(st.id.0);
            pr.text_styles.push(st);
        }
        Ok(ids)
    })?;
    Ok(json!({"ids": ids}))
}

macro_rules! spec {
    ($id:literal, $label:literal, $params:literal, $run:expr) => {
        CommandSpec {
            id: $id,
            label: $label,
            menu: &[],
            shortcut: None,
            params: $params,
            enabled: always,
            run: $run,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        }
    };
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec!("textStyle.create", "New Text Style", r#"{"name":str,"from":{"clip":id,"layer":int?}|{"captionTrack":id|"C1"}}"#, create),
        spec!("textStyle.apply", "Apply Text Style", r#"{"id":id,"clip":id?,"layer":int?,"captionTrack":id|"C1"?}"#, apply),
        spec!(
            "textStyle.update",
            "Edit Text Style",
            r#"{"id":id,"font":str?,"fontStyle":str?,"size":f32?,"fill":[r,g,b,a]?,"align":0..3?,"tracking":f32?,"leading":f32?,"look":CharStyle?}"#,
            update
        ),
        spec!("textStyle.redefine", "Redefine Text Style", r#"{"id":id,"from":{"clip":id,"layer":int?}|{"captionTrack":id|"C1"}}"#, redefine),
        spec!("textStyle.reset", "Reset to Text Style", r#"{"clip":id?,"layer":int?,"captionTrack":id|"C1"?}"#, reset),
        spec!("textStyle.unlink", "Unlink Text Style", r#"{"clip":id?,"layer":int?,"captionTrack":id|"C1"?}"#, unlink),
        spec!("textStyle.rename", "Rename Text Style", r#"{"id":id,"name":str}"#, rename),
        spec!("textStyle.duplicate", "Duplicate Text Style", r#"{"id":id}"#, duplicate),
        spec!("textStyle.delete", "Delete Text Style", r#"{"id":id}"#, delete),
        spec!("textStyle.export", "Export Text Styles", r#"{"ids":[id]?,"path":str}"#, export),
        spec!("textStyle.import", "Import Text Styles", r#"{"path":str}"#, import),
    ]
}
