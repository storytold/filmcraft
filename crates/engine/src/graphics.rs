//! Graphics commands (`graphics.*`, `fonts.list`): graphic clips with text and shape layers.
//!
//! A graphic clip's layers are the `graphic_text` / `graphic_shape` effect instances on the clip
//! (see `filmcraft_project::graphic`). Commands address a clip by `clip` (default: the first
//! selected graphic clip, else the topmost graphic clip under the playhead) and a layer by
//! `layer` = index among the clip's graphic layers, 0 = back (default: the selected layer, else
//! the frontmost). Property values are keyframe-aware: on an animated property they set the value
//! at the playhead.

use filmcraft_geom::Vec2;
use filmcraft_project::graphic::{
    self, LayerContent, SHAPE_OPTS, ensure_layer_uids, eval_layer, layer_display_name, layer_indices, new_shape_layer, new_text_layer,
};
use filmcraft_project::{ClipId, EffectInstance, ItemId, ItemKind, Label, Param, ParamValue, Sequence, TrackKind};
use filmcraft_render::graphic_clip::{item_layer_specs, layer_local_bounds, layer_quad, text_layout};
use filmcraft_time::{Tick, TimeRange};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, bool_p, f64_p, has_seq, merge_key_p, str_p, time_p, u64_p};
use crate::{EngineError, Result, Session};

type Run = fn(&mut Session, &Value) -> Result<Value>;
type Enabled = fn(&Session) -> std::result::Result<(), String>;

fn spec(
    id: &'static str,
    label: &'static str,
    menu: &'static [&'static str],
    shortcut: Option<&'static str>,
    params: &'static str,
    enabled: Enabled,
    run: Run,
) -> CommandSpec {
    CommandSpec { id, label, menu, shortcut, params, enabled, run, journal: true, named: crate::commands::NamedKeys::NONE }
}
fn query(id: &'static str, label: &'static str, params: &'static str, run: Run) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal: false, named: crate::commands::NamedKeys::NONE }
}

/// Whether a track item is a graphic clip.
pub fn is_graphic(s: &Session, seq: &Sequence, c: ClipId) -> bool {
    seq.find_item(c).and_then(|(_, it)| s.project.item(it.item)).is_some_and(|p| matches!(p.kind, ItemKind::Graphic { .. }))
}

/// The graphic clip a command acts on: `clip`, else the first selected graphic clip, else the
/// topmost graphic clip under the playhead.
pub fn target_clip(s: &Session, p: &Value) -> Option<ClipId> {
    let seq = s.active_sequence()?;
    if let Some(c) = u64_p(p, "clip").map(ClipId) {
        return is_graphic(s, seq, c).then_some(c);
    }
    if let Some(c) = s.state.selection.iter().copied().find(|c| is_graphic(s, seq, *c)) {
        return Some(c);
    }
    let t = s.playhead();
    seq.video_tracks.iter().rev().filter_map(|tr| tr.item_at(t)).map(|it| it.id).find(|c| is_graphic(s, seq, *c))
}

fn has_graphic(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    target_clip(s, &Value::Null).map(|_| ()).ok_or_else(|| "select a graphic clip".into())
}

/// Effect index of graphic layer `layer` (or the selected / frontmost layer) of `clip`.
pub(crate) fn layer_effect_index(s: &Session, clip: ClipId, p: &Value) -> Result<(usize, usize)> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad("graphics", "no such clip"))?;
    let idx = layer_indices(&it.effects);
    if idx.is_empty() {
        return Err(bad("graphics", "the graphic has no layers"));
    }
    let l = match p.get("layer") {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) as usize,
        Some(Value::String(name)) => (0..idx.len())
            .find(|&i| layer_display_name(&it.effects[idx[i]], i).eq_ignore_ascii_case(name))
            .ok_or_else(|| bad("graphics", format!("no layer named `{name}`")))?,
        _ => s.state.graphic_layers.first().copied().filter(|l| *l < idx.len()).unwrap_or(idx.len() - 1),
    };
    let e = *idx.get(l).ok_or_else(|| bad("graphics", format!("no layer {l}")))?;
    Ok((l, e))
}

pub(crate) fn vec2_p(p: &Value, k: &str) -> Option<Vec2> {
    let a = p.get(k)?.as_array()?;
    Some(Vec2::new(a.first()?.as_f64()?, a.get(1)?.as_f64()?))
}

/// Find or create the graphic source item for the active sequence's frame size (source graphics
/// have their own items and are never reused here).
pub(crate) fn graphic_source(p: &mut filmcraft_project::Project, w: u32, h: u32, rate: filmcraft_time::FrameRate) -> ItemId {
    if let Some((id, _)) = p.items.iter().find(|(id, i)| {
        !p.source_graphics.contains_key(id) && matches!(i.kind, ItemKind::Graphic { width, height, rate: r } if width == w && height == h && r == rate)
    }) {
        return *id;
    }
    p.add_item("Graphic", Label::Rose, ItemKind::Graphic { width: w, height: h, rate }, None)
}

/// Place a new graphic clip holding `layer` at the playhead: on the first video track above the
/// topmost clip at the playhead that is free for the duration (a track is added if needed).
fn new_graphic_clip(s: &mut Session, cmd: &str, layer: filmcraft_project::EffectInstance, name: &str, p: &Value) -> Result<ClipId> {
    let seconds = f64_p(p, "seconds").unwrap_or(5.0).max(0.01);
    // Here `seconds` is duration, not the generic time parser's placement alias.
    let mut placement = p.clone();
    if let Some(params) = placement.as_object_mut() {
        params.remove("seconds");
    }
    place_video_clip(s, cmd, name, &placement, "New Graphic", vec![layer], move |pr, (w, h, rate)| {
        let src = graphic_source(pr, w, h, rate);
        (src, rate.snap_nearest(Tick::from_seconds_f64(seconds)).max(rate.frame_duration()))
    })
}

/// Place a video clip of the item `source` returns (with its duration) at the playhead (or
/// `time`), above the clips there, as one undo step; selects it. `cmd` is the command that asked,
/// for its errors.
pub(crate) fn place_video_clip(
    s: &mut Session,
    cmd: &str,
    name: &str,
    p: &Value,
    label: &str,
    extra: Vec<filmcraft_project::EffectInstance>,
    source: impl FnOnce(&mut filmcraft_project::Project, (u32, u32, filmcraft_time::FrameRate)) -> (ItemId, Tick),
) -> Result<ClipId> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let t = time_p(s, p, "").unwrap_or_else(|| s.playhead());
    let want_track = u64_p(p, "track").map(|v| v as usize);
    let name = name.to_string();
    s.edit(label, |pr, st| {
        let (w, h, rate) = {
            let q = pr.sequence(seq_id).ok_or(EngineError::NoSequence)?;
            (q.settings.width, q.settings.height, q.settings.frame_rate)
        };
        let (src, dur) = source(pr, (w, h, rate));
        // an imported picture (`graphics.newFromFile`) keeps its own size: centre its anchor in it
        let src_size = pr.source_size(src).unwrap_or((w, h));
        let t = rate.snap(t);
        let dur = dur.max(rate.frame_duration());
        let mut ti = pr.make_track_item(src, TrackKind::Video, t, TimeRange::new(Tick::ZERO, dur), rate).ok_or_else(|| bad(cmd, "bad item"))?;
        ti.name = name;
        ti.effects.extend(extra);
        // Every new graphic layer gets a stable uid; a new clip holds layers from `extra` plus
        // any source-graphic layers, so do it after both are in place (duplicates are repaired).
        ensure_layer_uids(&mut ti.effects);
        for e in &mut ti.effects {
            filmcraft_project::resolve_auto_points(e, (w, h), src_size);
        }
        let id = ti.id;
        let track_id = filmcraft_project::TrackId(pr.alloc_id());
        let q = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let range = TimeRange::new(t, dur);
        let free = |tr: &filmcraft_project::Track| !tr.items.iter().any(|i| i.range().overlaps(&range));
        let idx = match want_track {
            Some(i) if i < q.video_tracks.len() && free(&q.video_tracks[i]) => i,
            Some(i) if i < q.video_tracks.len() => return Err(bad(cmd, format!("V{} is not free here", i + 1))),
            _ => {
                let top = q.video_tracks.iter().rposition(|tr| tr.item_at(t).is_some()).map_or(0, |k| k + 1);
                match (top..q.video_tracks.len()).find(|&i| free(&q.video_tracks[i]) && !q.video_tracks[i].locked) {
                    Some(i) => i,
                    None => {
                        let n = q.video_tracks.len() + 1;
                        q.video_tracks.push(filmcraft_project::Track::new(track_id, TrackKind::Video, format!("Video {n}")));
                        q.video_tracks.len() - 1
                    }
                }
            }
        };
        q.video_tracks[idx].items.push(ti);
        q.video_tracks[idx].sort();
        q.check().map_err(EngineError::Other)?;
        st.selection = vec![id];
        st.graphic_layers = vec![0];
        Ok(id)
    })
}

/// Add a layer to an existing graphic clip; returns the new layer index.
fn add_layer(s: &mut Session, clip: ClipId, mut layer: filmcraft_project::EffectInstance) -> Result<usize> {
    let frame = s.active_sequence().map(|q| (q.settings.width, q.settings.height)).unwrap_or((1920, 1080));
    filmcraft_project::resolve_auto_points(&mut layer, frame, frame);
    s.edit_sequence("Add Graphic Layer", |q, _, st| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        // new layers go in front: after the last graphic layer
        let pos = layer_indices(&it.effects).last().map_or(it.effects.len(), |l| l + 1);
        it.effects.insert(pos, layer);
        // Assign a uid to the new layer (and lazily upgrade any uid-less legacy layers) inside
        // this undo step, so undo/redo keeps the same identities.
        ensure_layer_uids(&mut it.effects);
        let n = layer_indices(&it.effects).len() - 1;
        st.selection = vec![clip];
        st.graphic_layers = vec![n];
        Ok(n)
    })
}

/// Map friendly property names to parameter ids.
fn param_id(k: &str) -> &str {
    match k {
        "fontSize" => "size",
        "fontStyle" | "style" => "font_style",
        "fillColor" | "color" => "fill_color",
        "fillKind" => "fill_kind",
        "gradientStart" => "gradient_start",
        "gradientEnd" => "gradient_end",
        "gradientAngle" => "gradient_angle",
        "gradientOffset" => "gradient_offset",
        "strokeColor" => "stroke_color",
        "strokeWidth" => "stroke_width",
        "backgroundColor" => "background_color",
        "shadowColor" => "shadow_color",
        "baselineShift" => "baseline_shift",
        "fauxBold" => "faux_bold",
        "fauxItalic" => "faux_italic",
        "boxWidth" => "box_width",
        "boxHeight" => "box_height",
        "anchorPoint" => "anchor",
        "cornerRadius" => "corner_radius",
        other => other,
    }
}

/// JSON value for a property, accepting names for choices ("center", "small caps", "ellipse"…).
pub(crate) fn to_param(template: &ParamValue, id: &str, v: &Value) -> Option<ParamValue> {
    if let (ParamValue::Choice(_), Value::String(name)) = (template, v) {
        let opts: &[&str] = match id {
            "align" => graphic::ALIGN_OPTS,
            "caps" => graphic::CAPS_OPTS,
            "stroke_type" | "stroke2_type" => graphic::STROKE_OPTS,
            "fill_kind" => graphic::FILL_KIND_OPTS,
            "shape" => SHAPE_OPTS,
            _ => &[],
        };
        let n = name.to_ascii_lowercase().replace('_', " ");
        let n = if n == "centre" { "center".to_string() } else { n };
        return opts.iter().position(|o| o.to_ascii_lowercase() == n).map(|i| ParamValue::Choice(i as u32));
    }
    crate::commands::json_to_param(template, v)
}

/// Parameter `id` of a layer, created from the layer definition when the layer was saved before
/// the parameter existed.
fn param_entry<'a>(e: &'a mut EffectInstance, id: &str) -> Option<&'a mut Param> {
    if !e.params.contains_key(id) {
        let d = filmcraft_project::find_effect(&e.effect)?.param(id)?.default.clone();
        e.params.insert(id.to_string(), Param::new(d));
    }
    e.params.get_mut(id)
}

/// The media time a graphics or Motion edit of `it` uses: at the explicit timeline time `at` (held
/// inside the clip), else at the playhead `ph` held on one of the clip's frames. With it, on the
/// clip's last frame, the tail for [`crate::commands::move_tail_key_to`], so that a key saved on the
/// last tick is replaced rather than joined by a second one.
pub(crate) fn edit_time(it: &filmcraft_project::TrackItem, at: Option<Tick>, ph: Tick, rate: filmcraft_time::FrameRate) -> (Tick, Option<Tick>) {
    let t = match at {
        Some(t) => t.clamp(it.start, (it.end() - Tick(1)).max(it.start)),
        None => it.playhead_edit_time(ph, rate),
    };
    let tail = crate::commands::on_last_frame(it, at, t, rate).then(|| it.source_time_at(it.end() - Tick(1)));
    (it.source_time_at(t), tail)
}

/// Set properties `props` on layer `e` (keyframe-aware at media time `mt`; `tail` as
/// [`edit_time`] gives it). Changing the text keeps per-character styles on their characters.
///
/// With `keyframe`, each property gets a keyframe at `mt` (it becomes animated, the same as
/// `effects.setParam` with `keyframe: true`) instead of changing its static value when it is not
/// animated yet; the result lists each such property's keyframe count (#1877).
fn apply_props(e: &mut EffectInstance, props: &serde_json::Map<String, Value>, mt: Tick, tail: Option<Tick>, keyframe: bool) -> Result<Vec<(String, usize)>> {
    let mut counts = Vec::new();
    for (k, v) in props {
        if k == "enabled" {
            e.enabled = v.as_bool().unwrap_or(true);
            continue;
        }
        let id = param_id(k);
        if keyframe && filmcraft_project::find_effect(&e.effect).and_then(|d| d.param(id)).is_some_and(|d| !d.animatable) {
            return Err(bad("graphics.set", format!("`{k}` cannot be animated")));
        }
        let prm = param_entry(e, id).ok_or_else(|| bad("graphics.set", format!("no property `{k}`")))?;
        let pv = to_param(&prm.value, id, v).ok_or_else(|| bad("graphics.set", format!("`{k}`: value has the wrong type")))?;
        let old = prm.value_at(mt);
        crate::commands::move_tail_key_to(prm, mt, tail);
        if keyframe {
            prm.put_keyframe(mt, pv.clone());
            counts.push((k.clone(), prm.keyframes.len()));
        } else {
            prm.set_at(mt, pv.clone());
        }
        if let (ParamValue::Text(a), ParamValue::Text(b), "text") = (&old, &pv, id)
            && let Some(x) = e.layer.as_mut()
        {
            x.runs = filmcraft_project::graphic_design::adjust_runs(a, b, &x.runs);
        }
    }
    Ok(counts)
}

/// Set properties `props` on a layer (keyframe-aware at timeline time `at`, else at the playhead).
/// Changing the text keeps per-character styles on their characters. `merge` folds consecutive calls with the same key
/// into one undo step (a drag is one undoable change, like `effects.setParam`).
pub(crate) fn set_props(
    s: &mut Session,
    clip: ClipId,
    eidx: usize,
    props: &serde_json::Map<String, Value>,
    at: Option<Tick>,
    label: &str,
    merge: Option<&str>,
) -> Result<()> {
    set_props_keyed(s, clip, eidx, props, at, label, merge, false).map(|_| ())
}

/// [`set_props`] that can put a keyframe on each property (`keyframe`); returns the keyframe count
/// of each property it did that for.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_props_keyed(
    s: &mut Session,
    clip: ClipId,
    eidx: usize,
    props: &serde_json::Map<String, Value>,
    at: Option<Tick>,
    label: &str,
    merge: Option<&str>,
    keyframe: bool,
) -> Result<Vec<(String, usize)>> {
    set_props_on(s, &[(clip, eidx)], props, at, label, merge, keyframe)
}

/// [`set_props_keyed`] on several layers (each a clip and the effect index of one of its layers)
/// as one undo step: every layer gets the same values, each at its own clip's media time, and an
/// error on any of them changes none (#4625). Returns the first layer's keyframe counts.
fn set_props_on(
    s: &mut Session,
    targets: &[(ClipId, usize)],
    props: &serde_json::Map<String, Value>,
    at: Option<Tick>,
    label: &str,
    merge: Option<&str>,
    keyframe: bool,
) -> Result<Vec<(String, usize)>> {
    let ph = s.playhead();
    let props = props.clone();
    let mut counts = Vec::new();
    s.edit_sequence_as(label, merge, |q, _, _| {
        let rate = q.settings.frame_rate;
        for (i, &(clip, eidx)) in targets.iter().enumerate() {
            let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
            let (mt, tail) = edit_time(it, at, ph, rate);
            let e = it.effects.get_mut(eidx).ok_or_else(|| bad("graphics.set", "no such layer"))?;
            let c = apply_props(e, &props, mt, tail, keyframe)?;
            if i == 0 {
                counts = c;
            }
        }
        Ok(())
    })?;
    Ok(counts)
}

/// Turn a text layer into point text (no box; the lines the box wrapped become real lines) or
/// paragraph text (a box fitted to the text). The text stays where it is: the layer's origin
/// moves between the first baseline and the box's top-left corner, and the anchor point is
/// renumbered to stay on the same spot.
fn set_text_type(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "graphics.setTextType";
    let clip = target_clip(s, p).ok_or_else(|| bad(ID, "no graphic clip"))?;
    let (layer, ei) = layer_effect_index(s, clip, p)?;
    let to_paragraph = match str_p(p, "type").map(str::to_ascii_lowercase).as_deref() {
        Some("paragraph" | "paragraph text") => true,
        Some("point" | "point text") => false,
        _ => return Err(bad(ID, "need `type`: point or paragraph")),
    };
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad(ID, "no such clip"))?;
    let size = match s.project.item(it.item).map(|p| &p.kind) {
        Some(ItemKind::Graphic { width, height, .. }) => (*width, *height),
        _ => (seq.settings.width, seq.settings.height),
    };
    let ph = s.playhead();
    let (mt, tail) = edit_time(it, None, ph, seq.settings.frame_rate);
    let spec = it.effects.get(ei).and_then(|e| eval_layer(e, mt, size)).ok_or_else(|| bad(ID, "no such layer"))?;
    let LayerContent::Text(tp) = &spec.content else { return Err(bad(ID, "not a text layer")) };
    if tp.vertical {
        return Err(bad(ID, "vertical text is always point text"));
    }
    let name = |paragraph: bool| if paragraph { "paragraph" } else { "point" };
    if (tp.box_width > 0.0) == to_paragraph {
        return Ok(json!({"clip": clip.0, "layer": layer, "type": name(to_paragraph), "changed": false}));
    }
    // where point text's origin (its alignment point on the first baseline) sits in a box `w` wide
    let origin_x = |w: f32| match tp.align {
        1 => w / 2.0,
        2 => w,
        _ => 0.0,
    };
    let mut props = serde_json::Map::new();
    // what to add to the anchor so that it stays on the same spot of the picture
    let shift = if to_paragraph {
        let widest = text_layout(tp).lines.iter().map(|l| l.width).fold(0.0, f32::max);
        // a little slack, so that no line wraps
        let w = (widest.ceil() + 1.0).clamp(1.0, 100_000.0);
        let boxed = text_layout(&graphic::TextProps { box_width: w, box_height: 0.0, ..tp.clone() });
        let h = (boxed.bounds[3].ceil() + 1.0).clamp(1.0, 100_000.0);
        props.insert("box_width".into(), json!(w));
        props.insert("box_height".into(), json!(h));
        (origin_x(w), boxed.lines.first().map_or(0.0, |l| l.baseline))
    } else {
        // every line, also those the box hides
        let all = text_layout(&graphic::TextProps { box_height: 0.0, ..tp.clone() });
        let mut text = String::with_capacity(tp.text.len());
        for (i, l) in all.lines.iter().enumerate() {
            let line = tp.text.get(l.range.clone()).unwrap_or_default();
            // a wrapped line ends where the next begins: its trailing space becomes the line break
            let wrapped = all.lines.get(i + 1).is_some_and(|n| n.range.start == l.range.end);
            text.push_str(if wrapped { line.trim_end() } else { line });
            if i + 1 < all.lines.len() {
                text.push('\n');
            }
        }
        props.insert("text".into(), json!(text));
        props.insert("box_width".into(), json!(0.0));
        props.insert("box_height".into(), json!(0.0));
        (-origin_x(tp.box_width), -all.lines.first().map_or(0.0, |l| l.baseline))
    };
    s.edit_sequence("Text Layer Type", |q, _, _| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let e = it.effects.get_mut(ei).ok_or_else(|| bad(ID, "no such layer"))?;
        apply_props(e, &props, mt, tail, false)?;
        if let Some(a) = param_entry(e, "anchor") {
            a.map_values(|v| match v.as_vec2() {
                Some(a) => ParamValue::Vec2(Vec2::new(a.x + shift.0 as f64, a.y + shift.1 as f64)),
                None => v,
            });
        }
        Ok(())
    })?;
    Ok(json!({"clip": clip.0, "layer": layer, "type": name(to_paragraph), "changed": true}))
}

/// Layers of a graphic clip with their evaluated bounds (sequence/canvas pixels).
fn list_layers(s: &Session, clip: ClipId) -> Result<Value> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad("graphics.list", "no such clip"))?;
    let size = match s.project.item(it.item).map(|p| &p.kind) {
        Some(ItemKind::Graphic { width, height, .. }) => (*width, *height),
        _ => (seq.settings.width, seq.settings.height),
    };
    let ph = s.playhead();
    let mt = it.source_time_at(it.playhead_edit_time(ph, seq.settings.frame_rate));
    let shown = item_layer_specs(it, mt, size);
    let layers: Vec<Value> = layer_indices(&it.effects)
        .iter()
        .enumerate()
        .filter_map(|(i, &ei)| {
            let e = &it.effects[ei];
            let sp = shown.iter().find(|(x, _)| *x == ei).map(|(_, s)| s.clone()).or_else(|| eval_layer(e, mt, size))?;
            let q = layer_quad(&sp);
            let extra = e.layer.as_deref();
            let (kind, text) = match &sp.content {
                LayerContent::Text(t) => ("text", Some(t.text.clone())),
                LayerContent::Shape(sh) => (SHAPE_OPTS.get(sh.shape as usize).copied().unwrap_or("Shape"), None),
            };
            // point text has no box; paragraph text wraps in one and hides what does not fit
            let (text_type, text_box, overflow) = match &sp.content {
                LayerContent::Text(t) if t.box_width > 0.0 && !t.vertical => {
                    (Some("paragraph"), Some([t.box_width, t.box_height]), Some(text_layout(t).overflow))
                }
                LayerContent::Text(_) => (Some("point"), None, None),
                LayerContent::Shape(_) => (None, None, None),
            };
            Some(json!({
                "layer": i,
                "effectIndex": ei,
                "name": layer_display_name(e, i),
                "kind": kind,
                "text": text,
                "enabled": e.enabled,
                "textType": text_type,
                "box": text_box,
                "overflow": overflow,
                "position": [sp.transform.position.x, sp.transform.position.y],
                "anchor": [sp.transform.anchor.x, sp.transform.anchor.y],
                "scale": sp.transform.scale.y * 100.0,
                "scaleWidth": sp.transform.scale.x * 100.0,
                "uid": extra.map_or(0, |x| x.uid),
                "pin": extra.and_then(|x| x.pin.as_ref()).map(|p| serde_json::to_value(p).unwrap_or_default()),
                "styles": extra.map(|x| serde_json::to_value(&x.runs).unwrap_or_default()).unwrap_or(json!([])),
                "localBounds": layer_local_bounds(&sp),
                "quad": q.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>(),
            }))
        })
        .collect();
    let meta = it.graphic.as_deref().map(|m| serde_json::to_value(m).unwrap_or_default());
    let source = s.project.source_graphics.contains_key(&it.item).then_some(it.item.0);
    Ok(
        json!({"clip": clip.0, "name": it.name, "start": it.start.0, "duration": it.duration.0, "canvas": [size.0, size.1], "layers": layers, "graphic": meta, "sourceGraphic": source}),
    )
}

fn quad_bounds(q: &[Vec2; 4]) -> [f64; 4] {
    let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for p in q {
        b = [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)];
    }
    b
}

/// Layer bounds of `layers` (layer indices) of `clip` at the playhead: (effect index, position, bounds).
fn layer_boxes(s: &Session, clip: ClipId, layers: &[usize]) -> Result<(Vec<(usize, Vec2, [f64; 4])>, (u32, u32))> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad("graphics.align", "no such clip"))?;
    let size = match s.project.item(it.item).map(|p| &p.kind) {
        Some(ItemKind::Graphic { width, height, .. }) => (*width, *height),
        _ => (seq.settings.width, seq.settings.height),
    };
    let mt = it.source_time_at(it.playhead_edit_time(s.playhead(), seq.settings.frame_rate));
    let idx = layer_indices(&it.effects);
    let shown = item_layer_specs(it, mt, size);
    let mut out = Vec::new();
    for &l in layers {
        let ei = *idx.get(l).ok_or_else(|| bad("graphics.align", format!("no layer {l}")))?;
        let sp = shown.iter().find(|(x, _)| *x == ei).map(|(_, s)| s.clone()).ok_or_else(|| bad("graphics.align", "bad layer"))?;
        // the position stored in the layer (what moving it changes)
        let own = eval_layer(&it.effects[ei], mt, size).map_or(sp.transform.position, |o| o.transform.position);
        // bounds where it is shown (after pins / roll); moving `own` by d moves those by d
        out.push((ei, own, quad_bounds(&layer_quad(&sp))));
    }
    Ok((out, size))
}

fn layers_p(s: &Session, clip: ClipId, p: &Value) -> Result<Vec<usize>> {
    if let Some(a) = p.get("layers").and_then(Value::as_array) {
        return Ok(a.iter().filter_map(Value::as_u64).map(|v| v as usize).collect());
    }
    if !s.state.graphic_layers.is_empty() {
        return Ok(s.state.graphic_layers.clone());
    }
    let (l, _) = layer_effect_index(s, clip, p)?;
    Ok(vec![l])
}

pub(crate) fn move_layers(s: &mut Session, clip: ClipId, moves: Vec<(usize, Vec2)>, label: &str) -> Result<()> {
    let tl = s.playhead();
    s.edit_sequence(label, |q, _, _| {
        let rate = q.settings.frame_rate;
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let (mt, tail) = edit_time(it, None, tl, rate);
        // how far each moving layer goes, by uid, before anything changes
        let deltas: Vec<(u64, f64, f64)> = moves
            .iter()
            .filter_map(|(ei, pos)| {
                let e = it.effects.get(*ei)?;
                let uid = e.layer.as_ref().map(|x| x.uid).filter(|&u| u != 0)?;
                let old = e.params.get("position")?.value_at(mt).as_vec2()?;
                Some((uid, pos.x - old.x, pos.y - old.y))
            })
            .collect();
        for (ei, pos) in &moves {
            let Some(e) = it.effects.get_mut(*ei) else { continue };
            let Some(prm) = e.params.get_mut("position") else { continue };
            let old = prm.value_at(mt).as_vec2().unwrap_or(*pos);
            crate::commands::move_tail_key_to(prm, mt, tail);
            prm.set_at(mt, ParamValue::Vec2(*pos));
            // a pinned layer keeps following its target from its new place: its offsets change
            // by how much further it moved than its target (when both move, by
            // the same delta (a drag) nothing changes; by different ones (Align, Distribute),
            // the difference)
            if let Some(pin) = e.layer.as_mut().and_then(|x| x.pin.as_mut()) {
                let (tx, ty) = match pin.to {
                    filmcraft_project::graphic_design::PinTarget::Layer(u) => deltas.iter().find(|d| d.0 == u).map_or((0.0, 0.0), |d| (d.1, d.2)),
                    filmcraft_project::graphic_design::PinTarget::Frame => (0.0, 0.0),
                };
                let (dx, dy) = (pos.x - old.x - tx, pos.y - old.y - ty);
                pin.offsets[0] += dx;
                pin.offsets[2] += dx;
                pin.offsets[1] += dy;
                pin.offsets[3] += dy;
            }
        }
        Ok(())
    })
}

#[derive(Clone, Copy, PartialEq)]
enum AlignTo {
    /// Each layer to the video frame.
    Frame,
    /// The layers' union to the video frame (they keep their relative positions).
    FrameGroup,
    /// Each layer to the union of the selection.
    Selection,
}

fn align_delta(how: &str, r: [f64; 4], b: [f64; 4]) -> Result<(f64, f64)> {
    Ok(match how {
        "left" => (r[0] - b[0], 0.0),
        "right" => (r[2] - b[2], 0.0),
        "hcenter" | "center" => ((r[0] + r[2]) / 2.0 - (b[0] + b[2]) / 2.0, 0.0),
        "top" => (0.0, r[1] - b[1]),
        "bottom" => (0.0, r[3] - b[3]),
        "vcenter" | "middle" => (0.0, (r[1] + r[3]) / 2.0 - (b[1] + b[3]) / 2.0),
        o => return Err(bad("graphics.align", format!("unknown alignment `{o}`"))),
    })
}

fn union_box(boxes: &[(usize, Vec2, [f64; 4])]) -> [f64; 4] {
    boxes.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |a, b| [a[0].min(b.2[0]), a[1].min(b.2[1]), a[2].max(b.2[2]), a[3].max(b.2[3])])
}

/// Video clips (not graphics) the align commands move by their Motion ▸ Position (#1081): `clip`,
/// else the selected ones. Empty when a graphic clip is named or selected: its layers align.
fn align_target_clips(s: &Session, p: &Value) -> Vec<ClipId> {
    let Some(seq) = s.active_sequence() else { return Vec::new() };
    let video = |c: &ClipId| seq.find_item(*c).is_some_and(|(t, _)| seq.track(t).is_some_and(|t| t.kind == TrackKind::Video)) && !is_graphic(s, seq, *c);
    match u64_p(p, "clip").map(ClipId) {
        Some(c) => [c].into_iter().filter(video).collect(),
        None if s.state.selection.iter().any(|c| is_graphic(s, seq, *c)) => Vec::new(),
        None => s.state.selection.iter().copied().filter(video).collect(),
    }
}

fn has_graphic_or_clip(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if align_target_clips(s, &Value::Null).is_empty() { has_graphic(s).map_err(|_| "select a graphic or video clip".into()) } else { Ok(()) }
}

/// Align video clips to the frame (each, as a group, or to their union) by moving Motion ▸
/// Position only, from the clip's scaled and rotated bounds at the playhead. Position gets a
/// keyframe there only when it is already animated, as typing a value would.
fn align_clips(s: &mut Session, clips: &[ClipId], how: &str, mode: AlignTo) -> Result<Value> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let t = s.playhead();
    let rate = seq.settings.frame_rate;
    let at = |it: &filmcraft_project::TrackItem| edit_time(it, None, t, rate);
    let frame = [0.0, 0.0, seq.settings.width as f64, seq.settings.height as f64];
    let mut boxes = Vec::new();
    for (i, &c) in clips.iter().enumerate() {
        let Some((_, it)) = seq.find_item(c) else { continue };
        let Some(src) = s.project.source_size(it.item) else { continue };
        let Some(motion) = it.effect("motion") else { continue };
        let (mt, _) = at(it);
        let m = filmcraft_render::motion_matrix(seq, it, src, s.project.source_par(it.item), mt);
        let (w, h) = (src.0 as f64, src.1 as f64);
        let corners = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| m.apply(Vec2::new(x, y)));
        let b = corners.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)]);
        let pos = motion.vec2_at("position", mt);
        let pos = if pos.x.is_nan() { Vec2::new(frame[2] / 2.0, frame[3] / 2.0) } else { pos };
        boxes.push((i, pos, b));
    }
    if boxes.is_empty() {
        return Err(bad("graphics.align", "the selected clips have no picture to align"));
    }
    let union = union_box(&boxes);
    let group = align_delta(how, frame, union)?;
    let mut moves = Vec::new();
    for (i, pos, b) in &boxes {
        let (dx, dy) = match mode {
            AlignTo::Frame => align_delta(how, frame, *b)?,
            AlignTo::FrameGroup => group,
            AlignTo::Selection => align_delta(how, union, *b)?,
        };
        moves.extend(clips.get(*i).map(|c| (*c, Vec2::new(pos.x + dx, pos.y + dy))));
    }
    s.edit_sequence("Align Clips", |q, _, _| {
        for (c, pos) in &moves {
            let Some((_, it)) = q.find_item_mut(*c) else { continue };
            let (mt, tail) = at(it);
            if let Some(prm) = it.effects.iter_mut().find(|e| e.effect == "motion").and_then(|e| e.params.get_mut("position")) {
                crate::commands::move_tail_key_to(prm, mt, tail);
                prm.set_at(mt, ParamValue::Vec2(*pos));
            }
        }
        Ok(())
    })?;
    Ok(json!({"clips": moves.iter().map(|(c, _)| c.0).collect::<Vec<_>>()}))
}

/// Graphics ▸ Align to Video Frame / Align to Video Frame as Group / Align to Selection. With video
/// clips selected instead of a graphic, the clips align (#1081).
fn align_layers(s: &mut Session, p: &Value, how: &str, mode: AlignTo) -> Result<Value> {
    let clips = align_target_clips(s, p);
    if !clips.is_empty() {
        return align_clips(s, &clips, how, mode);
    }
    let clip = target_clip(s, p).ok_or_else(|| bad("graphics.align", "no graphic clip"))?;
    let layers = layers_p(s, clip, p)?;
    let (boxes, size) = layer_boxes(s, clip, &layers)?;
    let frame = [0.0, 0.0, size.0 as f64, size.1 as f64];
    let mode = if mode == AlignTo::Selection && boxes.len() < 2 { AlignTo::Frame } else { mode };
    let union = union_box(&boxes);
    let group = align_delta(how, frame, union)?;
    let mut moves = Vec::new();
    for (ei, pos, b) in &boxes {
        let (dx, dy) = match mode {
            AlignTo::Frame => align_delta(how, frame, *b)?,
            AlignTo::FrameGroup => group,
            AlignTo::Selection => align_delta(how, union, *b)?,
        };
        moves.push((*ei, Vec2::new(pos.x + dx, pos.y + dy)));
    }
    move_layers(s, clip, moves, "Align Layers")?;
    Ok(json!({"clip": clip.0, "layers": layers}))
}

/// Graphics ▸ Distribute: equal centre spacing, or (`space`) equal gaps between the layers.
fn distribute_layers(s: &mut Session, p: &Value, vertical: bool, space: bool) -> Result<Value> {
    let clip = target_clip(s, p).ok_or_else(|| bad("graphics.distribute", "no graphic clip"))?;
    let layers = layers_p(s, clip, p)?;
    let (mut boxes, _) = layer_boxes(s, clip, &layers)?;
    if boxes.len() < 3 {
        return Err(bad("graphics.distribute", "select three or more layers"));
    }
    let (lo, hi) = if vertical { (1, 3) } else { (0, 2) };
    let c = |b: &[f64; 4]| (b[lo] + b[hi]) / 2.0;
    boxes.sort_by(|a, b| c(&a.2).total_cmp(&c(&b.2)));
    let n = boxes.len() - 1;
    let deltas: Vec<f64> = if space {
        let span = boxes[n].2[hi] - boxes[0].2[lo];
        let total: f64 = boxes.iter().map(|b| b.2[hi] - b.2[lo]).sum();
        let gap = (span - total) / n as f64;
        let mut at = boxes[0].2[lo];
        boxes
            .iter()
            .map(|b| {
                let d = at - b.2[lo];
                at += b.2[hi] - b.2[lo] + gap;
                d
            })
            .collect()
    } else {
        let (first, last) = (c(&boxes[0].2), c(&boxes[n].2));
        boxes.iter().enumerate().map(|(i, b)| first + (last - first) * i as f64 / n as f64 - c(&b.2)).collect()
    };
    let moves =
        boxes.iter().zip(deltas).map(|((ei, pos, _), d)| (*ei, if vertical { Vec2::new(pos.x, pos.y + d) } else { Vec2::new(pos.x + d, pos.y) })).collect();
    move_layers(s, clip, moves, "Distribute Layers")?;
    Ok(json!({"clip": clip.0, "layers": layers}))
}

/// Move a graphic layer in the paint order (`to`: front / back / forward / backward / index).
fn arrange_layer(s: &mut Session, p: &Value, to: Value) -> Result<Value> {
    let clip = target_clip(s, p).ok_or_else(|| bad("graphics.arrangeLayer", "no graphic clip"))?;
    let (l, _) = layer_effect_index(s, clip, p)?;
    let dest = s.edit_sequence("Arrange Graphic Layer", |q, _, st| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let idx = layer_indices(&it.effects);
        let last = idx.len() - 1;
        let dest = match &to {
            Value::Number(v) => (v.as_u64().unwrap_or(0) as usize).min(last),
            Value::String(w) => match w.as_str() {
                "front" => last,
                "back" => 0,
                "forward" => (l + 1).min(last),
                "backward" => l.saturating_sub(1),
                o => return Err(bad("graphics.arrangeLayer", format!("unknown `to` `{o}`"))),
            },
            _ => last,
        };
        let e = it.effects.remove(idx[l]);
        let mut idx2 = layer_indices(&it.effects);
        let insert_at = if dest >= idx2.len() { idx2.pop().map_or(idx[0], |x| x + 1) } else { idx2[dest] };
        it.effects.insert(insert_at, e);
        st.selection = vec![clip];
        st.graphic_layers = vec![dest];
        Ok(dest)
    })?;
    Ok(json!({"clip": clip.0, "layer": dest}))
}

/// The effect indices of the layers a copy / duplicate acts on (`layers`, else the selected
/// layers, else the frontmost), back to front. A layer number that names no layer is an error.
fn chosen_layer_effects(s: &Session, clip: ClipId, p: &Value, cmd: &str) -> Result<Vec<usize>> {
    let layers = layers_p(s, clip, p)?;
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad(cmd, "no such clip"))?;
    let idx = layer_indices(&it.effects);
    let mut out = layers.iter().map(|&l| idx.get(l).copied().ok_or_else(|| bad(cmd, format!("no layer {l}")))).collect::<Result<Vec<usize>>>()?;
    out.sort_unstable();
    out.dedup();
    if out.is_empty() {
        return Err(bad(cmd, "select a graphic layer"));
    }
    Ok(out)
}

fn has_layer_clipboard(s: &Session) -> std::result::Result<(), String> {
    has_graphic(s)?;
    if s.state.layer_clipboard.is_empty() { Err("copy a graphic layer first".into()) } else { Ok(()) }
}

/// Make the layers just added at effect indices `added` real copies: each one that had a uid gets
/// a fresh one (pins and template controls find layers by uid, and two layers sharing one would
/// both answer), a pin to another copied layer follows that layer's copy, and a pin to a layer this
/// clip does not have is dropped instead of pointing at whatever later takes that uid.
fn adopt_layer_copies(effects: &mut [EffectInstance], added: &[usize], same_graphic: bool) {
    use filmcraft_project::graphic_design::PinTarget;
    use filmcraft_project::gtemplate::layer_uid;
    // the layers that were there before, read before the copies are renamed: a fresh uid can be
    // the very number a copied pin still names
    let present: Vec<u64> =
        layer_indices(effects).into_iter().filter(|i| !added.contains(i)).filter_map(|i| effects.get(i)).map(layer_uid).filter(|&u| u != 0).collect();
    let mut next = effects.iter().map(layer_uid).max().unwrap_or(0).saturating_add(1);
    let mut renamed: Vec<(u64, u64)> = Vec::new();
    for &e in added {
        let Some(extra) = effects.get_mut(e).and_then(|l| l.layer.as_mut()) else { continue };
        if extra.uid != 0 && next != u64::MAX {
            renamed.push((extra.uid, next));
            extra.uid = next;
            next += 1;
        }
    }
    for &e in added {
        let Some(extra) = effects.get_mut(e).and_then(|l| l.layer.as_mut()) else { continue };
        if let Some(PinTarget::Layer(u)) = extra.pin.as_ref().map(|p| p.to) {
            match renamed.iter().find(|(old, _)| *old == u) {
                Some(&(_, new)) => {
                    if let Some(pin) = extra.pin.as_mut() {
                        pin.to = PinTarget::Layer(new);
                    }
                }
                // a layer uid means something only in its own graphic: in another one the same
                // number is an unrelated layer (#2460 review)
                None if !same_graphic || !present.contains(&u) => extra.pin = None,
                None => {}
            }
        }
    }
}

/// Undo gives clip ids and layer uids back, so a graphic or a layer made afterwards can take the number the copied
/// layers' source or pin target had. Once the source graphic, or a layer a copied pin names, is gone, forget the source:
/// Paste then drops those pins instead of pinning to an unrelated layer (#2460 review).
pub(crate) fn drop_stale_layer_source(s: &mut Session) {
    use filmcraft_project::graphic_design::PinTarget;
    use filmcraft_project::gtemplate::layer_uid;
    let Some(clip) = s.state.layer_clipboard_clip else { return };
    let source = s.project.sequences().filter_map(|i| s.project.sequence(i.id)).find_map(|q| q.find_item(clip));
    let kept = source.is_some_and(|(_, it)| {
        let mut pins = s.state.layer_clipboard.iter().filter_map(|l| l.layer.as_ref()?.pin.as_ref()).map(|p| p.to);
        pins.all(|to| match to {
            PinTarget::Layer(u) => it.effects.iter().chain(&s.state.layer_clipboard).any(|e| layer_uid(e) == u),
            _ => true,
        })
    });
    if !kept {
        s.state.layer_clipboard_clip = None;
    }
}

/// `graphics.copyLayer`: copy graphic layers (text and shapes, with every property, keyframe and
/// mask) for `graphics.pasteLayer` (#2264, #2265).
fn copy_layers(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "graphics.copyLayer";
    let clip = target_clip(s, p).ok_or_else(|| bad(cmd, "no graphic clip"))?;
    let chosen = chosen_layer_effects(s, clip, p, cmd)?;
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad(cmd, "no such clip"))?;
    let copied: Vec<EffectInstance> = chosen.iter().filter_map(|&e| it.effects.get(e).cloned()).collect();
    let n = copied.len();
    s.state.layer_clipboard = copied;
    s.state.layer_clipboard_clip = Some(clip);
    Ok(json!({"clip": clip.0, "copied": n}))
}

/// `graphics.pasteLayer`: add the copied layers to a graphic clip (the one they came from or
/// another), in front of its layers and in their own order; selects them. The copies are
/// independent: editing one changes nothing else.
fn paste_layers(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "graphics.pasteLayer";
    if s.state.layer_clipboard.is_empty() {
        return Err(bad(cmd, "copy a graphic layer first"));
    }
    let clip = target_clip(s, p).ok_or_else(|| bad(cmd, "no graphic clip"))?;
    let layers = s.state.layer_clipboard.clone();
    let count = layers.len();
    let same_graphic = s.state.layer_clipboard_clip == Some(clip);
    let pasted = s.edit_sequence("Paste Graphic Layers", |q, _, st| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        // in front: after the last graphic layer, as a new layer goes
        let pos = layer_indices(&it.effects).last().map_or(it.effects.len(), |l| l + 1);
        for (k, l) in layers.into_iter().enumerate() {
            it.effects.insert(pos + k, l);
        }
        adopt_layer_copies(&mut it.effects, &(pos..pos + count).collect::<Vec<_>>(), same_graphic);
        let n = layer_indices(&it.effects).len();
        let pasted: Vec<usize> = (n.saturating_sub(count)..n).collect();
        st.selection = vec![clip];
        st.graphic_layers = pasted.clone();
        Ok(pasted)
    })?;
    Ok(json!({"clip": clip.0, "layers": pasted}))
}

/// `graphics.duplicateLayer`: copy graphic layers in place, each copy just in front of its
/// original; selects the copies. The layer clipboard is left alone.
fn duplicate_layers(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "graphics.duplicateLayer";
    let clip = target_clip(s, p).ok_or_else(|| bad(cmd, "no graphic clip"))?;
    let chosen = chosen_layer_effects(s, clip, p, cmd)?;
    let copies = s.edit_sequence("Duplicate Graphic Layers", |q, _, st| {
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        // back to front, so the effect indices still to be copied stay where they were
        for &e in chosen.iter().rev() {
            let Some(copy) = it.effects.get(e).cloned() else { continue };
            it.effects.insert(e + 1, copy);
        }
        let added: Vec<usize> = chosen.iter().enumerate().map(|(i, &e)| e + i + 1).collect();
        adopt_layer_copies(&mut it.effects, &added, true);
        // the i-th original moved up by the i copies inserted before it; its copy is just after it
        let idx = layer_indices(&it.effects);
        let copies: Vec<usize> = added.iter().filter_map(|a| idx.iter().position(|x| x == a)).collect();
        st.selection = vec![clip];
        st.graphic_layers = copies.clone();
        Ok(copies)
    })?;
    Ok(json!({"clip": clip.0, "layers": copies}))
}

/// Avoid looking up each clip id in the sequence again. Both navigation
/// commands ask whether a graphic exists on every input and menu pass.
fn graphic_positions<'a>(s: &'a Session, q: &'a Sequence) -> impl Iterator<Item = (Tick, usize, ClipId)> + 'a {
    q.video_tracks.iter().enumerate().flat_map(move |(ti, tr)| {
        tr.items.iter().filter_map(move |it| {
            let item = s.project.item(it.item)?;
            matches!(item.kind, ItemKind::Graphic { .. }).then_some((it.start, ti, it.id))
        })
    })
}

/// Graphic clips of the active sequence in timeline order (start, then track bottom → top).
fn graphic_clips(s: &Session) -> Vec<(Tick, usize, ClipId)> {
    let Some(q) = s.active_sequence() else { return Vec::new() };
    let mut v: Vec<_> = graphic_positions(s, q).collect();
    v.sort();
    v
}

/// Graphics ▸ Select ▸ Select Next / Previous Graphic.
fn select_graphic(s: &mut Session, forward: bool) -> Result<Value> {
    let all = graphic_clips(s);
    let cur = s.state.selection.iter().find_map(|c| all.iter().position(|g| g.2 == *c));
    let ph = s.playhead();
    let pick = match (cur, forward) {
        (Some(i), true) => all.get(i + 1),
        (Some(i), false) => i.checked_sub(1).and_then(|j| all.get(j)),
        (None, true) => all.iter().find(|g| g.0 >= ph).or(all.first()),
        (None, false) => all.iter().rev().find(|g| g.0 < ph).or(all.last()),
    };
    let (start, _, clip) = *pick.ok_or_else(|| bad("graphics.select", if forward { "no next graphic" } else { "no previous graphic" }))?;
    let dur = s.active_sequence().and_then(|q| q.find_item(clip)).map_or(Tick::ZERO, |(_, it)| it.duration);
    s.state.selection = vec![clip];
    s.state.graphic_layers.clear();
    if !(ph >= start && ph < start + dur) {
        s.set_playhead(start);
    }
    Ok(json!({"clip": clip.0}))
}

/// Graphics ▸ Select ▸ Select Next / Previous Layer (cycles through the clip's layers).
fn select_layer_step(s: &mut Session, forward: bool) -> Result<Value> {
    let clip = target_clip(s, &Value::Null).ok_or_else(|| bad("graphics.selectLayer", "no graphic clip"))?;
    let n = s.active_sequence().and_then(|q| q.find_item(clip)).map_or(0, |(_, it)| layer_indices(&it.effects).len());
    if n == 0 {
        return Err(bad("graphics.selectLayer", "the graphic has no layers"));
    }
    let l = match (s.state.graphic_layers.first().copied().filter(|l| *l < n), forward) {
        (Some(l), true) => (l + 1) % n,
        (Some(l), false) => (l + n - 1) % n,
        (None, true) => 0,
        (None, false) => n - 1,
    };
    s.state.selection = vec![clip];
    s.state.graphic_layers = vec![l];
    Ok(json!({"clip": clip.0, "layer": l}))
}

fn has_two_layers(s: &Session) -> std::result::Result<(), String> {
    has_graphic(s)?;
    if s.state.graphic_layers.len() < 2 { Err("select two or more graphic layers".into()) } else { Ok(()) }
}

fn has_three_layers(s: &Session) -> std::result::Result<(), String> {
    has_graphic(s)?;
    if s.state.graphic_layers.len() < 3 { Err("select three or more graphic layers".into()) } else { Ok(()) }
}

fn has_graphics_in_seq(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.active_sequence().is_some_and(|q| graphic_positions(s, q).next().is_some()) { Ok(()) } else { Err("the sequence has no graphics".into()) }
}

const ALIGN_PARAMS: &str = r#"{"clip":id?,"layers":[n]? (default: the selected layers; selected video clips move by Motion Position)}"#;

macro_rules! align_cmd {
    ($id:literal, $label:literal, $menu:expr, $how:literal, $mode:expr, $en:expr) => {
        spec($id, $label, &["Graphics", $menu], None, ALIGN_PARAMS, $en, |s, p| align_layers(s, p, $how, $mode))
    };
}

macro_rules! arrange_cmd {
    ($id:literal, $label:literal, $sc:literal, $to:literal) => {
        spec($id, $label, &["Graphics", "Arrange"], Some($sc), r#"{"clip":id?,"layer":n?}"#, has_graphic, |s, p| arrange_layer(s, p, json!($to)))
    };
}

fn new_shape_cmd(s: &mut Session, p: &Value, shape: &str) -> Result<Value> {
    let mut q = p.clone();
    q["shape"] = json!(shape);
    (find_spec("graphics.newShape")?.run)(s, &q)
}

fn find_spec(id: &str) -> Result<CommandSpec> {
    commands().into_iter().find(|c| c.id == id).ok_or_else(|| EngineError::UnknownCommand(id.to_string()))
}

/// Graphics menu commands (New Layer shapes, Align/Distribute/Arrange/Select submenus, resets).
fn menu_commands() -> Vec<CommandSpec> {
    const F: &str = "Align to Video Frame";
    const G: &str = "Align to Video Frame as Group";
    const S: &str = "Align to Selection";
    const D: &[&str] = &["Graphics", "Distribute"];
    const SEL: &[&str] = &["Graphics", "Select"];
    vec![
        spec(
            "graphics.newVerticalText",
            "Vertical Text",
            &["Graphics", "New Layer"],
            None,
            r#"{"text":str="New Text","position":[x,y]?,"clip":id?,"size":px=100,"seconds":f64=5,"time":ticks?}"#,
            has_seq,
            |s, p| {
                let mut p = if p.is_object() { p.clone() } else { json!({}) };
                p["vertical"] = json!(true);
                (find_spec("graphics.newText")?.run)(s, &p)
            },
        ),
        spec(
            "graphics.newRectangle",
            "Rectangle",
            &["Graphics", "New Layer"],
            Some("Cmd+Alt+R"),
            r#"{"position":[x,y]?,"size":[w,h]=[400,200],"clip":id?,"seconds":f64=5,"track":index?,"time":ticks?}"#,
            has_seq,
            |s, p| new_shape_cmd(s, p, "rectangle"),
        ),
        spec(
            "graphics.newEllipse",
            "Ellipse",
            &["Graphics", "New Layer"],
            Some("Cmd+Alt+E"),
            r#"{"position":[x,y]?,"size":[w,h]=[400,200],"clip":id?,"seconds":f64=5,"track":index?,"time":ticks?}"#,
            has_seq,
            |s, p| new_shape_cmd(s, p, "ellipse"),
        ),
        spec(
            "graphics.newPolygon",
            "Polygon",
            &["Graphics", "New Layer"],
            None,
            r#"{"position":[x,y]?,"size":[w,h]=[300,300],"sides":n=6,"clip":id?,"seconds":f64=5,"track":index?,"time":ticks?}"#,
            has_seq,
            |s, p| {
                let mut q = if p.is_object() { p.clone() } else { json!({}) };
                if q.get("size").is_none() {
                    q["size"] = json!([300, 300]);
                }
                new_shape_cmd(s, &q, "polygon")
            },
        ),
        spec(
            "graphics.newFromFile",
            "From file…",
            &["Graphics", "New Layer"],
            None,
            r#"{"path":str,"time":ticks?,"track":index?} (imports the image or video and places it above the clips at the playhead)"#,
            has_seq,
            |s, p| {
                let path = str_p(p, "path").ok_or_else(|| bad("graphics.newFromFile", "need `path`"))?.to_string();
                if crate::project_import::is_project_file(&path) {
                    return Err(bad("graphics.newFromFile", format!("{path}: choose an image or video file")));
                }
                let r = s.execute("file.import", json!({"paths": [path]}))?;
                let item = r["items"].as_array().and_then(|a| a.first()).and_then(Value::as_u64).map(ItemId).ok_or_else(|| {
                    bad(
                        "graphics.newFromFile",
                        r["errors"].as_array().and_then(|e| e.first()).and_then(Value::as_str).unwrap_or("nothing imported").to_string(),
                    )
                })?;
                let pi = s.project.item(item).ok_or_else(|| bad("graphics.newFromFile", "no such item"))?;
                if matches!(&pi.kind, ItemKind::Media(m) if m.info.video.is_none()) {
                    return Err(bad("graphics.newFromFile", "the file has no picture"));
                }
                let (name, dur) = (pi.name.clone(), pi.duration());
                let clip = place_video_clip(s, "graphics.newFromFile", &name, p, "New Layer from File", Vec::new(), move |_, _| (item, dur))?;
                s.state.graphic_layers.clear();
                Ok(json!({"clip": clip.0, "item": item.0}))
            },
        ),
        align_cmd!("graphics.alignFrame.left", "Left", F, "left", AlignTo::Frame, has_graphic_or_clip),
        align_cmd!("graphics.alignFrame.hcenter", "Center Horizontally", F, "hcenter", AlignTo::Frame, has_graphic_or_clip),
        align_cmd!("graphics.alignFrame.right", "Right", F, "right", AlignTo::Frame, has_graphic_or_clip),
        align_cmd!("graphics.alignFrame.top", "Top", F, "top", AlignTo::Frame, has_graphic_or_clip),
        align_cmd!("graphics.alignFrame.vcenter", "Center Vertically", F, "vcenter", AlignTo::Frame, has_graphic_or_clip),
        align_cmd!("graphics.alignFrame.bottom", "Bottom", F, "bottom", AlignTo::Frame, has_graphic_or_clip),
        align_cmd!("graphics.alignGroup.left", "Left", G, "left", AlignTo::FrameGroup, has_two_layers),
        align_cmd!("graphics.alignGroup.hcenter", "Center Horizontally", G, "hcenter", AlignTo::FrameGroup, has_two_layers),
        align_cmd!("graphics.alignGroup.right", "Right", G, "right", AlignTo::FrameGroup, has_two_layers),
        align_cmd!("graphics.alignGroup.top", "Top", G, "top", AlignTo::FrameGroup, has_two_layers),
        align_cmd!("graphics.alignGroup.vcenter", "Center Vertically", G, "vcenter", AlignTo::FrameGroup, has_two_layers),
        align_cmd!("graphics.alignGroup.bottom", "Bottom", G, "bottom", AlignTo::FrameGroup, has_two_layers),
        align_cmd!("graphics.alignSelection.left", "Left", S, "left", AlignTo::Selection, has_two_layers),
        align_cmd!("graphics.alignSelection.hcenter", "Center Horizontally", S, "hcenter", AlignTo::Selection, has_two_layers),
        align_cmd!("graphics.alignSelection.right", "Right", S, "right", AlignTo::Selection, has_two_layers),
        align_cmd!("graphics.alignSelection.top", "Top", S, "top", AlignTo::Selection, has_two_layers),
        align_cmd!("graphics.alignSelection.vcenter", "Center Vertically", S, "vcenter", AlignTo::Selection, has_two_layers),
        align_cmd!("graphics.alignSelection.bottom", "Bottom", S, "bottom", AlignTo::Selection, has_two_layers),
        spec("graphics.distributeVertically", "Distribute Vertically", D, None, ALIGN_PARAMS, has_three_layers, |s, p| distribute_layers(s, p, true, false)),
        spec("graphics.distributeSpaceVertically", "Distribute Space Vertically", D, None, ALIGN_PARAMS, has_three_layers, |s, p| {
            distribute_layers(s, p, true, true)
        }),
        spec("graphics.distributeHorizontally", "Distribute Horizontally", D, None, ALIGN_PARAMS, has_three_layers, |s, p| {
            distribute_layers(s, p, false, false)
        }),
        spec("graphics.distributeSpaceHorizontally", "Distribute Space Horizontally", D, None, ALIGN_PARAMS, has_three_layers, |s, p| {
            distribute_layers(s, p, false, true)
        }),
        arrange_cmd!("graphics.bringToFront", "Bring to Front", "Cmd+Shift+]", "front"),
        arrange_cmd!("graphics.bringForward", "Bring Forward", "Cmd+]", "forward"),
        arrange_cmd!("graphics.sendBackward", "Send Backward", "Cmd+[", "backward"),
        arrange_cmd!("graphics.sendToBack", "Send to Back", "Cmd+Shift+[", "back"),
        spec("graphics.selectNextGraphic", "Select Next Graphic", SEL, None, "{}", has_graphics_in_seq, |s, _| select_graphic(s, true)),
        spec("graphics.selectPreviousGraphic", "Select Previous Graphic", SEL, None, "{}", has_graphics_in_seq, |s, _| select_graphic(s, false)),
        spec("graphics.selectNextLayer", "Select Next Layer", SEL, Some("Cmd+Alt+]"), "{}", has_graphic, |s, _| select_layer_step(s, true)),
        spec("graphics.selectPreviousLayer", "Select Previous Layer", SEL, Some("Cmd+Alt+["), "{}", has_graphic, |s, _| select_layer_step(s, false)),
        spec(
            "graphics.resetAllParameters",
            "Reset All Parameters",
            &["Graphics"],
            None,
            r#"{"clip":id?,"layers":[n]? (default: the selected layers, else all)}"#,
            has_graphic,
            |s, p| {
                let clip = target_clip(s, p).ok_or_else(|| bad("graphics.resetAllParameters", "no graphic clip"))?;
                let frame = s.active_sequence().map(|q| (q.settings.width, q.settings.height)).unwrap_or((1920, 1080));
                let want: Vec<usize> = match p.get("layers").and_then(Value::as_array) {
                    Some(a) => a.iter().filter_map(Value::as_u64).map(|v| v as usize).collect(),
                    None => s.state.graphic_layers.clone(),
                };
                let n = s.edit_sequence("Reset All Parameters", |q, _, _| {
                    let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
                    let mut n = 0;
                    for (l, ei) in layer_indices(&it.effects).into_iter().enumerate() {
                        if want.is_empty() || want.contains(&l) {
                            graphic::reset_layer_params(&mut it.effects[ei]);
                            filmcraft_project::resolve_auto_points(&mut it.effects[ei], frame, frame);
                            n += 1;
                        }
                    }
                    Ok(n)
                })?;
                Ok(json!({"clip": clip.0, "reset": n}))
            },
        ),
        spec(
            "graphics.resetDuration",
            "Reset Duration",
            &["Graphics"],
            None,
            r#"{"clip":id?,"seconds":f64=5 (the default graphic duration; limited by the next clip on the track)}"#,
            has_graphic,
            |s, p| {
                let clip = target_clip(s, p).ok_or_else(|| bad("graphics.resetDuration", "no graphic clip"))?;
                let seconds = f64_p(p, "seconds").unwrap_or(5.0).max(0.01);
                let d = s.edit_sequence("Reset Duration", |q, _, _| {
                    let rate = q.settings.frame_rate;
                    let want = rate.snap_nearest(Tick::from_seconds_f64(seconds)).max(rate.frame_duration());
                    let tr = q.video_tracks.iter_mut().find(|tr| tr.items.iter().any(|i| i.id == clip)).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
                    let i = tr.items.iter().position(|i| i.id == clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
                    let start = tr.items[i].start;
                    let limit = tr.items.get(i + 1).map_or(want, |n| n.start - start);
                    let d = want.min(limit).max(rate.frame_duration());
                    tr.items[i].duration = d;
                    Ok(d)
                })?;
                Ok(json!({"clip": clip.0, "duration": d.0}))
            },
        ),
    ]
}

pub fn commands() -> Vec<CommandSpec> {
    let mut v = vec![
        spec(
            "graphics.newText",
            "Text",
            &["Graphics", "New Layer"],
            Some("Cmd+T"),
            r#"{"text":str="New Text","position":[x,y]? (point text: its alignment point on the first baseline; with `box`: the box's top-left corner),"box":[w,h]? (paragraph text wrapped in a box this size),"clip":id?,"newClip":bool?,"vertical":bool=false,"size":px=100,"font":str?,"fontStyle":str?,"seconds":f64=5,"track":index?,"time":ticks?}"#,
            has_seq,
            |s, p| {
                let text = str_p(p, "text").unwrap_or("New Text").to_string();
                // Settings ▸ Graphics ▸ Text: smart quotes, ligatures, default font
                let gp = s.prefs.graphics.clone();
                let text = if gp.smart_quotes { crate::settings::smart_quotes(&text) } else { text };
                let (w, h) = s.active_sequence().map(|q| (q.settings.width, q.settings.height)).unwrap_or((1920, 1080));
                let pos = vec2_p(p, "position").unwrap_or(Vec2::new(w as f64 / 2.0, h as f64 / 2.0));
                let size = f64_p(p, "size").unwrap_or(100.0);
                let vertical = p.get("vertical").and_then(Value::as_bool) == Some(true);
                let mut layer = if vertical { graphic::new_vertical_text_layer(&text, pos, size) } else { new_text_layer(&text, pos, size) };
                if let Some(b) = vec2_p(p, "box").filter(|_| !vertical) {
                    for (id, v) in [("box_width", b.x), ("box_height", b.y)] {
                        layer.params.insert(id.into(), Param::new(ParamValue::Float(v.clamp(1.0, 100_000.0))));
                    }
                }
                layer.params.insert("ligatures".into(), Param::new(ParamValue::Bool(gp.ligatures)));
                if !gp.default_font.trim().is_empty() {
                    layer.params.insert("font".into(), Param::new(ParamValue::Text(gp.default_font.trim().into())));
                }
                for (k, id) in [("font", "font"), ("fontStyle", "font_style")] {
                    if let Some(v) = str_p(p, k) {
                        layer.params.insert(id.into(), Param::new(ParamValue::Text(v.into())));
                    }
                }
                let into = if p.get("newClip").and_then(Value::as_bool) == Some(true) { None } else { u64_p(p, "clip").map(ClipId) };
                let into = into.filter(|c| s.active_sequence().is_some_and(|q| is_graphic(s, q, *c)));
                let (clip, layer_i) = match into {
                    Some(c) => (c, add_layer(s, c, layer)?),
                    None => {
                        let name = text.lines().next().filter(|l| !l.trim().is_empty()).unwrap_or("Graphic").to_string();
                        (new_graphic_clip(s, "graphics.newText", layer, &name, p)?, 0)
                    }
                };
                Ok(json!({"clip": clip.0, "layer": layer_i}))
            },
        ),
        spec(
            "graphics.newShape",
            "Shape",
            &[],
            None,
            r#"{"shape":"rectangle|ellipse|polygon|path","position":[x,y]? (the shape's centre),"size":[w,h]=[400,200],"points":[[x,y],…]?,"sides":n=6 (of a polygon),"clip":id? (add the shape to this graphic),"seconds":f64=5,"track":index?,"time":ticks?}"#,
            has_seq,
            |s, p| {
                let shape = str_p(p, "shape").unwrap_or("rectangle").to_ascii_lowercase();
                let k = SHAPE_OPTS
                    .iter()
                    .position(|o| o.to_ascii_lowercase() == shape)
                    .ok_or_else(|| bad("graphics.newShape", format!("unknown shape `{shape}`")))? as u32;
                let (w, h) = s.active_sequence().map(|q| (q.settings.width, q.settings.height)).unwrap_or((1920, 1080));
                let pos = vec2_p(p, "position").unwrap_or(Vec2::new(w as f64 / 2.0, h as f64 / 2.0));
                let size = vec2_p(p, "size").unwrap_or(Vec2::new(400.0, 200.0));
                let points: Vec<[f32; 2]> = p
                    .get("points")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|q| Some([q.get(0)?.as_f64()? as f32, q.get(1)?.as_f64()? as f32])).collect())
                    .unwrap_or_default();
                if k == 3 && points.len() < 3 {
                    return Err(bad("graphics.newShape", "a path needs at least 3 points"));
                }
                let mut layer = new_shape_layer(k, pos, size, points);
                if shape == "polygon"
                    && let Some(n) = f64_p(p, "sides")
                {
                    apply_props(&mut layer, &serde_json::Map::from_iter([("sides".into(), json!(n))]), Tick::ZERO, None, false)?;
                }
                let into = u64_p(p, "clip").map(ClipId).filter(|c| s.active_sequence().is_some_and(|q| is_graphic(s, q, *c)));
                let (clip, layer_i) = match into {
                    Some(c) => (c, add_layer(s, c, layer)?),
                    None => (new_graphic_clip(s, "graphics.newShape", layer, "Shape", p)?, 0),
                };
                Ok(json!({"clip": clip.0, "layer": layer_i}))
            },
        ),
        spec("graphics.setText", "Edit Text", &[], None, r#"{"clip":id?,"layer":n|name?,"text":str,"merge":bool|key?,"begin":bool?}"#, has_graphic, |s, p| {
            let clip = target_clip(s, p).ok_or_else(|| bad("graphics.setText", "no graphic clip"))?;
            let (layer, ei) = layer_effect_index(s, clip, p)?;
            let text = str_p(p, "text").ok_or_else(|| bad("graphics.setText", "need `text`"))?.to_string();
            // A key names one gesture. Without one, a typing session is a change with `merge: false`
            // (or none) followed by changes with `merge: true`: all of it is one undo step.
            let merge = match p.get("merge") {
                Some(Value::String(key)) => format!("graphics.setText:{}:{key}", clip.0),
                _ => format!("graphics.setText:{}:{layer}", clip.0),
            };
            if bool_p(p, "begin").unwrap_or(false) || !matches!(p.get("merge"), Some(Value::String(_) | Value::Bool(true))) {
                s.history.merge_key = None;
            }
            let mut props = serde_json::Map::new();
            props.insert("text".into(), Value::String(text));
            set_props(s, clip, ei, &props, None, "Edit Text", Some(merge.as_str()))?;
            Ok(Value::Null)
        }),
        spec(
            "graphics.set",
            "Set Graphic Properties",
            &[],
            None,
            r##"{"clip":id?,"clips":[id]? (instead of `clip`: the same props on that layer of each listed graphic clip, as one undo step),"layer":n|name?,"props":{"font":"Inter","font_style":"Bold","size":120,"align":"center","tracking":50,"leading":0,"fill_color":"#ffcc00","stroke":true,"stroke_width":6,"background":true,"shadow":true,"position":[x,y],"scale":100,"rotation":0,"opacity":100,…},"time":ticks? (timeline time, default the playhead: a property that is already animated gets or changes a keyframe there, any other changes its fixed value),"keyframe":bool? (true: every property in `props` gets a keyframe at `time` and becomes animated; the result lists each one's keyframe count),"merge":bool?,"begin":bool?}"##,
            has_graphic,
            |s, p| {
                // `clips`: several selected text clips take a property change together (#4625)
                let clips = if p.get("clips").is_some() {
                    let mut clips = crate::commands::target_clips_p(s, p, "graphics.set")?.unwrap_or_default();
                    let mut seen = std::collections::HashSet::new();
                    clips.retain(|c| seen.insert(*c));
                    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
                    if let Some(c) = clips.iter().find(|c| !is_graphic(s, seq, **c)) {
                        return Err(bad("graphics.set", format!("clip {} is not a graphic clip", c.0)));
                    }
                    clips
                } else {
                    vec![target_clip(s, p).ok_or_else(|| bad("graphics.set", "no graphic clip"))?]
                };
                let targets = clips.iter().map(|&c| layer_effect_index(s, c, p).map(|(_, ei)| (c, ei))).collect::<Result<Vec<_>>>()?;
                let props = p.get("props").and_then(Value::as_object).ok_or_else(|| bad("graphics.set", "need `props`"))?.clone();
                let at = time_p(s, p, "");
                // `merge`: a drag of a property is one undo step; `begin` starts a new one (#201)
                let key = targets.iter().map(|(c, ei)| format!("{}:{ei}", c.0)).collect::<Vec<_>>().join(",");
                let merge = merge_key_p(p, || format!("graphics.set:{key}"));
                if bool_p(p, "begin").unwrap_or(false) {
                    s.history.merge_key = None;
                }
                let keyframe = bool_p(p, "keyframe").unwrap_or(false);
                let counts = set_props_on(s, &targets, &props, at, "Change Graphic Property", merge.as_deref(), keyframe)?;
                // unchanged for a call without `keyframe`: nothing to report
                if keyframe {
                    Ok(json!({"keyframes": counts.into_iter().map(|(k, n)| (k, json!(n))).collect::<serde_json::Map<_, _>>()}))
                } else {
                    Ok(Value::Null)
                }
            },
        ),
        spec(
            "graphics.setTextType",
            "Text Layer Type",
            &[],
            None,
            r#"{"clip":id?,"layer":n|name?,"type":"point|paragraph" (point: no box, handles scale the text; paragraph: the text wraps in a box that handles resize)}"#,
            has_graphic,
            set_text_type,
        ),
        spec(
            "graphics.moveLayers",
            "Move Graphic Layers",
            &[],
            None,
            r#"{"clip":id?,"layers":[n]? (default: the selected layers),"delta":[dx,dy] (graphic pixels)}"#,
            has_graphic,
            |s, p| {
                // #2186: several selected layers dragged together on the Program monitor move as one
                // undo step, each keeping its place relative to the others (pinned layers keep
                // following their targets from the new place, as with Align)
                let clip = target_clip(s, p).ok_or_else(|| bad("graphics.moveLayers", "no graphic clip"))?;
                let mut layers = layers_p(s, clip, p)?;
                layers.sort_unstable();
                layers.dedup();
                let d =
                    vec2_p(p, "delta").filter(|d| d.x.is_finite() && d.y.is_finite()).ok_or_else(|| bad("graphics.moveLayers", "need `delta`: [dx, dy]"))?;
                let (boxes, _) = layer_boxes(s, clip, &layers)?;
                let moves = boxes.into_iter().map(|(ei, own, _)| (ei, Vec2::new(own.x + d.x, own.y + d.y))).collect();
                move_layers(s, clip, moves, "Move Graphic Layers")?;
                Ok(json!({"clip": clip.0, "layers": layers}))
            },
        ),
        spec("graphics.selectLayer", "Select Graphic Layer", &[], None, r#"{"clip":id?,"layers":[n]}"#, has_graphic, |s, p| {
            let clip = target_clip(s, p).ok_or_else(|| bad("graphics.selectLayer", "no graphic clip"))?;
            let layers: Vec<usize> =
                p.get("layers").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(|v| v as usize).collect()).unwrap_or_default();
            s.state.selection = vec![clip];
            s.state.graphic_layers = layers;
            Ok(Value::Null)
        }),
        spec(
            "graphics.copyLayer",
            "Copy Graphic Layers",
            &[],
            None,
            r#"{"clip":id?,"layers":[n]? (default: the selected layers, else the frontmost)}"#,
            has_graphic,
            copy_layers,
        ),
        spec("graphics.pasteLayer", "Paste Graphic Layers", &[], None, r#"{"clip":id? (default: the selected graphic)}"#, has_layer_clipboard, paste_layers),
        spec(
            "graphics.duplicateLayer",
            "Duplicate Graphic Layers",
            &[],
            None,
            r#"{"clip":id?,"layers":[n]? (default: the selected layers, else the frontmost)}"#,
            has_graphic,
            duplicate_layers,
        ),
        spec("graphics.deleteLayer", "Delete Graphic Layer", &[], None, r#"{"clip":id?,"layer":n?}"#, has_graphic, |s, p| {
            let clip = target_clip(s, p).ok_or_else(|| bad("graphics.deleteLayer", "no graphic clip"))?;
            let (_, ei) = layer_effect_index(s, clip, p)?;
            s.edit_sequence("Delete Graphic Layer", |q, _, st| {
                let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
                it.effects.remove(ei);
                st.graphic_layers.clear();
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        spec(
            "graphics.arrangeLayer",
            "Arrange Graphic Layer",
            &[],
            None,
            r#"{"clip":id?,"layer":n?,"to":"front|back|forward|backward"|index}"#,
            has_graphic,
            |s, p| {
                let to = p.get("to").cloned().unwrap_or(json!("front"));
                arrange_layer(s, p, to)
            },
        ),
        spec(
            "graphics.align",
            "Align Layers",
            &[],
            None,
            r#"{"clip":id?,"layers":[n]?,"align":"left|hcenter|right|top|vcenter|bottom","to":"frame|group|selection"="frame" (frame: each layer; group: the layers' union; one layer always aligns to the frame)}"#,
            has_graphic,
            |s, p| {
                let how = str_p(p, "align").ok_or_else(|| bad("graphics.align", "need `align`"))?.to_string();
                let mode = match str_p(p, "to") {
                    Some("selection") => AlignTo::Selection,
                    Some("group") => AlignTo::FrameGroup,
                    _ => AlignTo::Frame,
                };
                align_layers(s, p, &how, mode)
            },
        ),
        spec(
            "graphics.distribute",
            "Distribute Layers",
            &[],
            None,
            r#"{"clip":id?,"layers":[n] (3 or more)?,"axis":"horizontal|vertical","space":bool=false (equal gaps instead of equal centre spacing)}"#,
            has_graphic,
            |s, p| {
                let vertical = str_p(p, "axis") == Some("vertical");
                let space = p.get("space").and_then(Value::as_bool).unwrap_or(false);
                distribute_layers(s, p, vertical, space)
            },
        ),
        query("graphics.list", "List Graphic Layers", r#"{"clip":id?}"#, |s, p| {
            let clip = target_clip(s, p).ok_or_else(|| bad("graphics.list", "no graphic clip"))?;
            list_layers(s, clip)
        }),
        query("fonts.list", "List Fonts", r#"{"system":bool=true (scan the system font folders)}"#, |_, p| {
            if p.get("system").and_then(Value::as_bool).unwrap_or(true) {
                filmcraft_text::fonts::scan_system();
            }
            Ok(json!(filmcraft_text::families().into_iter().map(|(f, st)| json!({"family": f, "styles": st})).collect::<Vec<_>>()))
        }),
    ];
    v.extend(menu_commands());
    v
}

#[cfg(test)]
mod tests;
