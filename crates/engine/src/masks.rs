//! Effect masks: `masks.*` commands (add / remove / edit / select / list).
//!
//! A mask lives on an effect instance of a video clip (`effect`: index or id; Opacity masks cut
//! out the clip itself). Commands address it with `clip` (default: the selected mask's clip, else
//! the first selected video clip), `effect` (default: the selected mask's effect, else `opacity`)
//! and `mask` (index, default: the selected mask). Path geometry is in clip pixels. Edits at the
//! playhead add/replace a keyframe when animated, except segment splits which subdivide all keys;
//! keyframe commands (`effects.addKeyframe`, `effects.toggleAnimation`, …) take `"mask": n` to
//! address `path` / `feather` / `opacity` / `expansion`. Every edit is one undo step (`merge`: a
//! key folds a continuous drag into one step).

use filmcraft_geom::{Affine, Vec2};
use filmcraft_project::{ClipId, EffectInstance, Mask, MaskMode, MaskPath, MaskVertex, ParamValue, TrackKind, TrackMethod};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use crate::commands::{CommandSpec, bad, bool_p, clip_p, f64_p, has_seq, str_p, time_p, u64_p};
use crate::{EngineError, Result, Session};

type Run = fn(&mut Session, &Value) -> Result<Value>;

/// The mask selected for on-monitor editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskSel {
    pub clip: ClipId,
    pub effect: usize,
    pub mask: usize,
}

fn spec(id: &'static str, label: &'static str, params: &'static str, run: Run) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: has_seq, run, journal: true, named: crate::commands::NamedKeys::NONE }
}

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "masks.add",
            "Create Mask",
            r#"{"clip":id?,"effect":index|id?="opacity","shape":"ellipse"|"polygon"|"rectangle"|"bezier","path":[[x,y]…]|{vertices}?,"center":[x,y]?,"size":[w,h]?,"cornerRadius":px?}"#,
            add,
        ),
        spec("masks.remove", "Delete Mask", r#"{"clip":id?,"effect":index|id?,"mask":n?}"#, remove),
        spec(
            "masks.set",
            "Change Mask",
            r#"{"clip":id?,"effect":index|id?,"mask":n?,"name":str?,"inverted":bool?,"mode":"none|add|subtract|intersect|lighten|darken|difference"?,"trackMethod":"position|positionRotation|positionScaleRotation"?,"feather":px?,"opacity":pct?,"expansion":px?,"path":path?,"time":ticks?,"merge":key?}"#,
            set,
        ),
        spec(
            "masks.moveVertex",
            "Move Mask Vertex",
            r#"{"clip":id?,"effect":index|id?,"mask":n?,"vertex":n|"vertices":[n],"handle":"point"|"in"|"out"?,"to":[x,y]?|"delta":[dx,dy]?,"breakHandles":bool?,"merge":key?}"#,
            move_vertex,
        ),
        spec("masks.translate", "Move Mask", r#"{"clip":id?,"effect":index|id?,"mask":n?,"delta":[dx,dy],"merge":key?}"#, translate),
        spec("masks.addVertex", "Add Mask Vertex", r#"{"clip":id?,"effect":index|id?,"mask":n?,"after":n,"at":[x,y] | "split":t}"#, add_vertex),
        spec("masks.removeVertex", "Delete Mask Vertex", r#"{"clip":id?,"effect":index|id?,"mask":n?,"vertex":n}"#, remove_vertex),
        spec(
            "masks.track",
            "Track Selected Mask",
            r#"{"clip":id?,"effect":index|id?,"mask":n?,"direction":"forward"|"backward"?,"frames":n?,"method":"position|positionRotation|positionScaleRotation"?,"wait":bool?}"#,
            track,
        ),
        spec("masks.toggleVertexSmooth", "Convert Mask Vertex", r#"{"clip":id?,"effect":index|id?,"mask":n?,"vertex":n}"#, toggle_smooth),
        spec("masks.roundCorners", "Round Mask Corners", r#"{"clip":id?,"effect":index|id?,"mask":n?,"radius":px,"vertices":[n]?}"#, round_corners),
        CommandSpec {
            id: "masks.select",
            label: "Select Mask",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id,"effect":index|id,"mask":n}|{"none":true}"#,
            enabled: has_seq,
            run: select,
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: "masks.list",
            label: "List Masks",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id?,"time":ticks?}"#,
            enabled: has_seq,
            run: list,
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}

/// A mask path from JSON: the serialized [`MaskPath`] object, an array of vertices
/// (`{"p":[x,y],"in":[x,y]?,"out":[x,y]?}`), or an array of `[x, y]` / `{"x","y"}` points.
pub fn path_from_json(v: &Value) -> Option<MaskPath> {
    // The vertex forms first: serde also accepts `{"p","in","out"}` vertices (the `masks.list` /
    // `masks.add` form) but silently drops the unknown `in` / `out` tangents.
    vertex_path(v).or_else(|| serde_json::from_value::<MaskPath>(v.clone()).ok())
}

fn vertex_path(v: &Value) -> Option<MaskPath> {
    let arr = v.as_array().or_else(|| v.get("vertices").and_then(Value::as_array))?;
    let closed = v.get("closed").and_then(Value::as_bool).unwrap_or(true);
    let mut vertices = Vec::new();
    for e in arr {
        if let Some(p) = e.get("p") {
            let t_in = e.get("in").or_else(|| e.get("t_in")).and_then(pt).unwrap_or_default();
            let t_out = e.get("out").or_else(|| e.get("t_out")).and_then(pt).unwrap_or_default();
            vertices.push(MaskVertex { p: pt(p)?, t_in, t_out });
        } else {
            vertices.push(MaskVertex::corner(pt(e)?));
        }
    }
    Some(MaskPath { vertices, closed })
}

fn pt(v: &Value) -> Option<Vec2> {
    if let Some(a) = v.as_array() {
        return Some(Vec2::new(a.first()?.as_f64()?, a.get(1)?.as_f64()?));
    }
    Some(Vec2::new(v.get("x")?.as_f64()?, v.get("y")?.as_f64()?))
}

pub fn path_to_json(p: &MaskPath) -> Value {
    json!({
        "closed": p.closed,
        "vertices": p.vertices.iter().map(|v| json!({"p": [v.p.x, v.p.y], "in": [v.t_in.x, v.t_in.y], "out": [v.t_out.x, v.t_out.y]})).collect::<Vec<_>>(),
    })
}

/// Resolve the target clip (and its source size in pixels).
fn target_clip(s: &Session, p: &Value) -> Result<ClipId> {
    if let Some(c) = clip_p(p, "clip") {
        return Ok(c);
    }
    if let Some(sel) = s.state.selected_mask {
        return Ok(sel.clip);
    }
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    s.state
        .selection
        .iter()
        .copied()
        .find(|c| seq.find_item(*c).and_then(|(t, _)| seq.track(t)).is_some_and(|t| t.kind == TrackKind::Video))
        .ok_or_else(|| bad("masks", "select a video clip (or pass `clip`)"))
}

fn effect_index(effects: &[EffectInstance], v: Option<&Value>, sel: Option<MaskSel>, clip: ClipId) -> Option<usize> {
    match v {
        Some(Value::Number(n)) => n.as_u64().map(|n| n as usize).filter(|i| *i < effects.len()),
        Some(Value::String(id)) => effects.iter().position(|e| &e.effect == id),
        _ => match sel {
            Some(s) if s.clip == clip && s.effect < effects.len() => Some(s.effect),
            _ => effects.iter().position(|e| e.effect == "opacity"),
        },
    }
}

/// Clip pixel size of a track item's source ([`filmcraft_project::Project::source_size`], a subclip
/// its media's through any chain of subclips); the sequence's frame when it shows no picture.
fn source_size(s: &Session, clip: ClipId) -> (f64, f64) {
    let seq = s.active_sequence();
    let it = seq.and_then(|q| q.find_item(clip)).map(|(_, i)| i);
    let dims = it.and_then(|i| s.project.source_size(i.item));
    let (w, h) = dims.or_else(|| seq.map(|q| (q.settings.width, q.settings.height))).unwrap_or((1920, 1080));
    (w as f64, h as f64)
}

/// Run `f` on the addressed mask as one undoable edit. `f` gets the mask and the clip (media) time
/// of the edit.
fn edit_mask<R>(s: &mut Session, p: &Value, label: &str, f: impl FnOnce(&mut Mask, Tick) -> Result<R>) -> Result<R> {
    let clip = target_clip(s, p)?;
    let sel = s.state.selected_mask;
    let (at, ph) = (time_p(s, p, ""), s.playhead());
    let eff = p.get("effect").cloned();
    let mask_i = u64_p(p, "mask").map(|m| m as usize).or(sel.filter(|x| x.clip == clip).map(|x| x.mask));
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let body = move |pr: &mut filmcraft_project::Project, _: &mut crate::EditorState| -> Result<R> {
        let q = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let rate = q.settings.frame_rate;
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let t = mask_time(it, at, ph, rate);
        let (mt, tail) = (it.effect_time_at(t), crate::commands::tail_end_time(it, at, t, rate));
        let ei = effect_index(&it.effects, eff.as_ref(), sel, clip).ok_or_else(|| bad(label, "no such effect on clip"))?;
        let e = &mut it.effects[ei];
        let mi = mask_i.ok_or_else(|| bad(label, "need `mask`"))?;
        let m = e.masks.get_mut(mi).ok_or_else(|| bad(label, format!("no mask {mi}")))?;
        let had_key = MASK_PARAMS.map(|id| m.param_mut(id).is_some_and(|prm| prm.keyframes.iter().any(|k| k.time == mt)));
        let out = f(m, mt)?;
        // a parameter the edit gave a new key on the last frame takes over from one saved on the last tick
        for (id, had) in MASK_PARAMS.into_iter().zip(had_key) {
            if !had && let Some(prm) = m.param_mut(id) {
                replace_tail_key(prm, mt, tail);
            }
        }
        Ok(out)
    };
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    match str_p(p, "merge") {
        Some(k) => {
            let key = format!("mask:{k}");
            s.edit_merged(label, &key, body)
        }
        None => s.edit(label, body),
    }
}

/// The parameters of a mask that can be animated ([`Mask::param_mut`]).
const MASK_PARAMS: [&str; 4] = ["path", "feather", "opacity", "expansion"];

/// The timeline time a mask edit or read uses on `it`: the explicit time `at` (held inside the
/// clip), else the playhead `ph` held on one of the clip's frames, where the stopwatch keys.
fn mask_time(it: &filmcraft_project::TrackItem, at: Option<Tick>, ph: Tick, rate: filmcraft_time::FrameRate) -> Tick {
    match at {
        Some(t) => t.clamp(it.start, (it.end() - Tick(1)).max(it.start)),
        None => it.playhead_edit_time(ph, rate),
    }
}

/// When there is a key at `mt` and another between it and `tail` (saved on the clip's last tick, see
/// [`crate::commands::tail_end_time`]), the key at `mt` takes that one's place and interpolation.
fn replace_tail_key(prm: &mut filmcraft_project::Param, mt: Tick, tail: Option<Tick>) {
    let Some(tail) = tail else { return };
    let (lo, hi) = if mt <= tail { (mt, tail) } else { (tail, mt) };
    if !prm.keyframes.iter().any(|k| k.time == mt) {
        return;
    }
    let Some(i) = prm.keyframes.iter().position(|k| k.time != mt && (lo..=hi).contains(&k.time)) else { return };
    let mut saved = prm.keyframes.remove(i);
    if let Some(k) = prm.keyframes.iter_mut().find(|k| k.time == mt) {
        saved.time = mt;
        std::mem::swap(&mut saved.value, &mut k.value);
        *k = saved;
    }
}

fn set_path_at(m: &mut Mask, t: Tick, path: MaskPath) {
    m.path.set_at(t, ParamValue::Path(path));
}

fn add(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = target_clip(s, p)?;
    let (w, h) = source_size(s, clip);
    let shape = str_p(p, "shape").unwrap_or("ellipse").to_ascii_lowercase();
    let center = p.get("center").and_then(pt).unwrap_or(Vec2::new(w / 2.0, h / 2.0));
    let r = w.min(h) * 0.2;
    let size = p.get("size").and_then(pt).unwrap_or(Vec2::new(r * 2.0, r * 2.0));
    let path = match p.get("path") {
        Some(v) => path_from_json(v).ok_or_else(|| bad("masks.add", "bad `path`"))?,
        None => match shape.as_str() {
            "ellipse" => MaskPath::ellipse(center, size * 0.5),
            "polygon" | "rectangle" | "rect" | "4-point" => {
                let (x0, y0, x1, y1) = (center.x - size.x / 2.0, center.y - size.y / 2.0, center.x + size.x / 2.0, center.y + size.y / 2.0);
                match f64_p(p, "cornerRadius") {
                    Some(r) if !r.is_finite() || r < 0.0 => return Err(bad("masks.add", "`cornerRadius` is pixels ≥ 0")),
                    Some(r) => MaskPath::rounded_rect(x0, y0, x1, y1, r),
                    None => MaskPath::rect(x0, y0, x1, y1),
                }
            }
            _ => return Err(bad("masks.add", "a bezier mask needs `path` (pen points)")),
        },
    };
    if path.len() < 3 && path.closed {
        return Err(bad("masks.add", "a mask needs at least 3 vertices"));
    }
    let eff = p.get("effect").cloned();
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let (ei, mi, name) = s.edit("Create Mask", move |pr, st| {
        let q = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let ei = effect_index(&it.effects, eff.as_ref(), None, clip).ok_or_else(|| bad("masks.add", "no such effect on clip"))?;
        let e = &mut it.effects[ei];
        if e.def().is_none_or(|d| d.kind != filmcraft_project::EffectKind::Video) {
            return Err(bad("masks.add", "masks apply to video effects"));
        }
        if e.effect == "motion" {
            return Err(bad("masks.add", "Motion has no masks"));
        }
        let n = e.masks.iter().filter_map(|m| m.name.strip_prefix("Mask (")?.strip_suffix(')')?.parse::<usize>().ok()).max().unwrap_or(0) + 1;
        let name = format!("Mask ({n})");
        e.masks.push(Mask::new(name.clone(), path));
        let mi = e.masks.len() - 1;
        st.selected_mask = Some(MaskSel { clip, effect: ei, mask: mi });
        st.selected_effect = None;
        Ok((ei, mi, name))
    })?;
    Ok(json!({"clip": clip.0, "effect": ei, "mask": mi, "name": name}))
}

fn remove(s: &mut Session, p: &Value) -> Result<Value> {
    // a mask that is named must be readable: an unreadable name never deletes the selected mask
    if p.get("clip").is_some_and(|v| !v.is_u64()) {
        return Err(bad("masks.remove", "`clip` must be an integer clip id"));
    }
    if p.get("effect").is_some_and(|v| !v.is_u64() && !v.is_string()) {
        return Err(bad("masks.remove", "`effect` must be an effect index or id"));
    }
    if p.get("mask").is_some_and(|v| !v.is_u64()) {
        return Err(bad("masks.remove", "`mask` must be a mask index"));
    }
    let clip = target_clip(s, p)?;
    let sel = s.state.selected_mask;
    let eff = p.get("effect").cloned();
    let mask_i = u64_p(p, "mask").map(|m| m as usize).or(sel.filter(|x| x.clip == clip).map(|x| x.mask)).ok_or_else(|| bad("masks.remove", "need `mask`"))?;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    s.edit("Delete Mask", move |pr, st| {
        let q = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
        let ei = effect_index(&it.effects, eff.as_ref(), sel, clip).ok_or_else(|| bad("masks.remove", "no such effect on clip"))?;
        let e = &mut it.effects[ei];
        if mask_i >= e.masks.len() {
            return Err(bad("masks.remove", format!("no mask {mask_i}")));
        }
        e.masks.remove(mask_i);
        if st.selected_mask.is_some_and(|x| x.clip == clip && x.effect == ei) {
            st.selected_mask = None;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn set(s: &mut Session, p: &Value) -> Result<Value> {
    let path = match p.get("path") {
        Some(v) => Some(path_from_json(v).ok_or_else(|| bad("masks.set", "bad `path`"))?),
        None => None,
    };
    let mode = match str_p(p, "mode") {
        Some(m) => Some(MaskMode::from_name(m).ok_or_else(|| bad("masks.set", format!("unknown mode `{m}`")))?),
        None => None,
    };
    let method = match str_p(p, "trackMethod") {
        Some(m) => Some(TrackMethod::from_name(m).ok_or_else(|| bad("masks.set", format!("unknown tracking method `{m}`")))?),
        None => None,
    };
    let name = str_p(p, "name").map(str::to_string);
    let inverted = bool_p(p, "inverted");
    let nums: Vec<(&str, f64)> = ["feather", "opacity", "expansion"].into_iter().filter_map(|k| f64_p(p, k).map(|v| (k, v))).collect();
    edit_mask(s, p, "Change Mask", move |m, t| {
        if let Some(n) = name {
            m.name = n;
        }
        if let Some(i) = inverted {
            m.inverted = i;
        }
        if let Some(md) = mode {
            m.mode = md;
        }
        if let Some(me) = method {
            m.track_method = me;
        }
        for (k, v) in nums {
            let v = match k {
                "feather" => v.max(0.0),
                "opacity" => v.clamp(0.0, 100.0),
                _ => v,
            };
            if let Some(prm) = m.param_mut(k) {
                prm.set_at(t, ParamValue::Float(v));
            }
        }
        if let Some(path) = path {
            set_path_at(m, t, path);
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn move_vertex(s: &mut Session, p: &Value) -> Result<Value> {
    if p.get("vertices").is_some_and(|v| !v.is_null()) {
        return move_vertices(s, p);
    }
    let vi = u64_p(p, "vertex").ok_or_else(|| bad("masks.moveVertex", "need `vertex`"))? as usize;
    let handle = str_p(p, "handle").unwrap_or("point").to_string();
    let to = p.get("to").and_then(pt);
    let delta = p.get("delta").and_then(pt);
    let broken = bool_p(p, "breakHandles").unwrap_or(false);
    if to.is_none() && delta.is_none() {
        return Err(bad("masks.moveVertex", "need `to` or `delta`"));
    }
    edit_mask(s, p, "Move Mask Vertex", move |m, t| {
        let mut path = m.path_at(t);
        let v = path.vertices.get_mut(vi).ok_or_else(|| bad("masks.moveVertex", format!("no vertex {vi}")))?;
        match handle.as_str() {
            "in" | "out" => {
                let cur = if handle == "in" { v.p + v.t_in } else { v.p + v.t_out };
                let target = to.unwrap_or_else(|| cur + delta.unwrap_or_default());
                let tan = target - v.p;
                if handle == "in" {
                    v.t_in = tan;
                    if !broken {
                        v.t_out = tan * -1.0;
                    }
                } else {
                    v.t_out = tan;
                    if !broken {
                        v.t_in = tan * -1.0;
                    }
                }
            }
            _ => {
                v.p = to.unwrap_or_else(|| v.p + delta.unwrap_or_default());
            }
        }
        set_path_at(m, t, path);
        Ok(())
    })?;
    Ok(Value::Null)
}

/// `masks.moveVertex` with `vertices`: the listed points move by `delta` together, in one edit
/// (the multi-vertex drag on the Program monitor). Any index past the path moves nothing.
fn move_vertices(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "masks.moveVertex";
    let list = p.get("vertices").and_then(Value::as_array).ok_or_else(|| bad(ID, "`vertices` is a list of vertex indices"))?;
    let mut only = list
        .iter()
        .map(|i| i.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(ID, "`vertices` is a list of vertex indices")))
        .collect::<Result<Vec<_>>>()?;
    only.sort_unstable();
    only.dedup();
    if str_p(p, "handle").is_some_and(|h| h != "point") || p.get("to").is_some() {
        return Err(bad(ID, "`vertices` moves points by `delta`"));
    }
    let d = p.get("delta").and_then(pt).ok_or_else(|| bad(ID, "need `delta`"))?;
    edit_mask(s, p, "Move Mask Vertex", move |m, t| {
        let mut path = m.path_at(t);
        for &vi in &only {
            let v = path.vertices.get_mut(vi).ok_or_else(|| bad(ID, format!("no vertex {vi}")))?;
            v.p = v.p + d;
        }
        set_path_at(m, t, path);
        Ok(())
    })?;
    Ok(Value::Null)
}

fn translate(s: &mut Session, p: &Value) -> Result<Value> {
    let d = p.get("delta").and_then(pt).ok_or_else(|| bad("masks.translate", "need `delta`"))?;
    edit_mask(s, p, "Move Mask", move |m, t| {
        let path = m.path_at(t).transformed(&Affine::translate(d.x, d.y));
        set_path_at(m, t, path);
        Ok(())
    })?;
    Ok(Value::Null)
}

/// Split in clip space at the overlay's curve parameter. Applying the same linear
/// construction to every key preserves interpolated curves without adding a key.
fn split_segment(value: &mut ParamValue, after: usize, t: f64, animated: bool) -> Result<()> {
    let ParamValue::Path(path) = value else {
        return Err(bad("masks.addVertex", "expected a mask path"));
    };
    let n = path.vertices.len();
    if n < 2 || after >= n || (!path.closed && after == n - 1) {
        return Err(bad("masks.addVertex", "no such mask segment"));
    }
    let next = (after + 1) % n;
    let (a, b) = (path.vertices[after], path.vertices[next]);
    let (p, q) = (a.p + a.t_out, b.p + b.t_in);
    // Keep unanimated polygon edges handle-free. Animated edges may be curved at
    // another key, so their controls must interpolate with the same subdivision.
    let vertex = if !animated && a.t_out == Vec2::ZERO && b.t_in == Vec2::ZERO {
        MaskVertex::corner(filmcraft_project::mask::cubic(a.p, p, q, b.p, t))
    } else {
        let (ab, bc, cd) = (a.p.lerp(p, t), p.lerp(q, t), q.lerp(b.p, t));
        let (left, right) = (ab.lerp(bc, t), bc.lerp(cd, t));
        let point = left.lerp(right, t);
        path.vertices[after].t_out = ab - a.p;
        path.vertices[next].t_in = cd - b.p;
        MaskVertex { p: point, t_in: left - point, t_out: right - point }
    };
    path.vertices.insert(after + 1, vertex);
    Ok(())
}

fn add_vertex(s: &mut Session, p: &Value) -> Result<Value> {
    let after = u64_p(p, "after").and_then(|n| usize::try_from(n).ok()).ok_or_else(|| bad("masks.addVertex", "need `after`"))?;
    if let Some(split) = p.get("split") {
        let t = split.as_f64().filter(|t| *t > 0.0 && *t < 1.0).ok_or_else(|| bad("masks.addVertex", "need 0 < split < 1"))?;
        if p.get("at").is_some() {
            return Err(bad("masks.addVertex", "specify either at or split"));
        }
        edit_mask(s, p, "Add Mask Vertex", move |m, _| {
            if m.path.is_animated() {
                for key in &mut m.path.keyframes {
                    split_segment(&mut key.value, after, t, true)?;
                }
            } else {
                split_segment(&mut m.path.value, after, t, false)?;
            }
            Ok(())
        })?;
        return Ok(Value::Null);
    }
    let at = p.get("at").and_then(pt).ok_or_else(|| bad("masks.addVertex", "need `at`"))?;
    edit_mask(s, p, "Add Mask Vertex", move |m, t| {
        let n = m.path_at(t).vertices.len();
        // clamp against the length before any insertion, so the index stays valid in the grown path
        let i = after.saturating_add(1).min(n);
        if m.path.is_animated() && m.path.keyframes.len() > 1 {
            if n == 0 {
                return Err(bad("masks.addVertex", "the animated mask path has no vertices to insert after"));
            }
            // keep every keyframe interpolable: insert the vertex into all of them
            for k in &mut m.path.keyframes {
                if let ParamValue::Path(path) = &mut k.value {
                    let len = path.vertices.len();
                    if len == 0 {
                        continue;
                    }
                    let at_i = i.min(len);
                    let a = path.vertices[after.min(len - 1)].p;
                    let b = path.vertices[at_i % len].p;
                    path.vertices.insert(at_i, MaskVertex::corner(a.lerp(b, 0.5)));
                }
            }
        }
        let mut path = m.path_at(t);
        if m.path.keyframes.len() > 1 {
            if let Some(v) = path.vertices.get_mut(i) {
                *v = MaskVertex::corner(at);
            }
        } else {
            path.vertices.insert(i.min(path.vertices.len()), MaskVertex::corner(at));
        }
        set_path_at(m, t, path);
        Ok(())
    })?;
    Ok(Value::Null)
}

fn remove_vertex(s: &mut Session, p: &Value) -> Result<Value> {
    let vi = u64_p(p, "vertex").ok_or_else(|| bad("masks.removeVertex", "need `vertex`"))? as usize;
    edit_mask(s, p, "Delete Mask Vertex", move |m, t| {
        if m.path_at(t).len() <= 3 {
            return Err(bad("masks.removeVertex", "a mask keeps at least 3 vertices"));
        }
        let drop = |path: &mut MaskPath| {
            if vi < path.vertices.len() {
                path.vertices.remove(vi);
            }
        };
        drop_all(m, t, drop);
        Ok(())
    })?;
    Ok(Value::Null)
}

/// Apply a topology change to the path value and every path keyframe.
fn drop_all(m: &mut Mask, _t: Tick, f: impl Fn(&mut MaskPath)) {
    if let ParamValue::Path(p) = &mut m.path.value {
        f(p);
    }
    for k in &mut m.path.keyframes {
        if let ParamValue::Path(p) = &mut k.value {
            f(p);
        }
    }
}

fn toggle_smooth(s: &mut Session, p: &Value) -> Result<Value> {
    let vi = u64_p(p, "vertex").ok_or_else(|| bad("masks.toggleVertexSmooth", "need `vertex`"))? as usize;
    edit_mask(s, p, "Convert Mask Vertex", move |m, t| {
        let mut path = m.path_at(t);
        let n = path.vertices.len();
        if vi >= n {
            return Err(bad("masks.toggleVertexSmooth", format!("no vertex {vi}")));
        }
        let v = path.vertices[vi];
        if v.is_corner() {
            // smooth: tangent along the neighbours' direction, a third of the way to them
            let prev = path.vertices[(vi + n - 1) % n].p;
            let next = path.vertices[(vi + 1) % n].p;
            let dir = (next - prev) * (1.0 / 6.0);
            path.vertices[vi] = MaskVertex::smooth(v.p, dir);
        } else {
            path.vertices[vi] = MaskVertex::corner(v.p);
        }
        set_path_at(m, t, path);
        Ok(())
    })?;
    Ok(Value::Null)
}

/// Round the mask's sharp corners (Premiere 26's rounded rectangle masks): every corner between
/// two straight edges (or only the listed `vertices`) becomes a circular fillet of `radius`
/// pixels, shrunk to fit half of each edge. The same corners are rounded in every Mask Path
/// keyframe so an animated path keeps interpolating. Returns how many corners were rounded.
fn round_corners(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "masks.roundCorners";
    let radius = f64_p(p, "radius").filter(|r| r.is_finite() && *r > 0.0).ok_or_else(|| bad(ID, "need `radius` (pixels, > 0)"))?;
    let only: Option<Vec<usize>> = match p.get("vertices") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let list = v.as_array().ok_or_else(|| bad(ID, "`vertices` is a list of vertex indices"))?;
            let mut out = list
                .iter()
                .map(|i| i.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(ID, "`vertices` is a list of vertex indices")))
                .collect::<Result<Vec<_>>>()?;
            out.sort_unstable();
            out.dedup();
            Some(out)
        }
    };
    let rounded = edit_mask(s, p, "Round Mask Corners", move |m, t| {
        let mut corners = m.path_at(t).roundable_corners();
        if let Some(only) = &only {
            corners.retain(|i| only.binary_search(i).is_ok());
        }
        if corners.is_empty() {
            return Err(bad(ID, "no sharp corner between straight edges to round"));
        }
        drop_all(m, t, |path| *path = path.with_rounded_corners(radius, &corners));
        Ok(corners.len())
    })?;
    Ok(json!({"corners": rounded}))
}

fn select(s: &mut Session, p: &Value) -> Result<Value> {
    if bool_p(p, "none") == Some(true) || p.is_null() || p.as_object().is_some_and(|o| o.is_empty()) {
        s.state.selected_mask = None;
        return Ok(Value::Null);
    }
    let clip = target_clip(s, p)?;
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad("masks.select", "no such clip"))?;
    let ei = effect_index(&it.effects, p.get("effect"), None, clip).ok_or_else(|| bad("masks.select", "no such effect on clip"))?;
    let mi = u64_p(p, "mask").unwrap_or(0) as usize;
    if mi >= it.effects[ei].masks.len() {
        return Err(bad("masks.select", format!("no mask {mi}")));
    }
    s.state.selected_mask = Some(MaskSel { clip, effect: ei, mask: mi });
    s.state.selected_effect = None;
    Ok(Value::Null)
}

/// Masks of a clip (or every clip with masks) evaluated at the playhead.
fn list(s: &mut Session, p: &Value) -> Result<Value> {
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (at, ph) = (time_p(s, p, ""), s.playhead());
    let only = clip_p(p, "clip");
    let mut out = Vec::new();
    for tr in &seq.video_tracks {
        for it in &tr.items {
            if only.is_some_and(|c| c != it.id) {
                continue;
            }
            let mt = it.effect_time_at(mask_time(it, at, ph, seq.settings.frame_rate));
            for (ei, e) in it.effects.iter().enumerate() {
                for (mi, m) in e.masks.iter().enumerate() {
                    out.push(json!({
                        "clip": it.id.0,
                        "effect": ei,
                        "effectId": e.effect,
                        "mask": mi,
                        "name": m.name,
                        "mode": m.mode.label(),
                        "inverted": m.inverted,
                        "trackMethod": m.track_method.label(),
                        "feather": m.feather.f64_at(mt),
                        "opacity": m.opacity.f64_at(mt),
                        "expansion": m.expansion.f64_at(mt),
                        "path": path_to_json(&m.path_at(mt)),
                        "pathKeyframes": m.path.keyframes.iter().map(|k| k.time.0).collect::<Vec<_>>(),
                        "selected": s.state.selected_mask == Some(MaskSel { clip: it.id, effect: ei, mask: mi }),
                    }));
                }
            }
        }
    }
    Ok(json!({"masks": out}))
}

/// The parameter a keyframe / setParam command addresses: a mask parameter when `mask` is given.
/// An effect's own parameter must be declared on its definition, so a hidden flag such as
/// `reference_sign` can't be set or keyframed.
pub(crate) fn target_param<'a>(e: &'a mut EffectInstance, p: &Value, pid: &str) -> Option<&'a mut filmcraft_project::Param> {
    match u64_p(p, "mask") {
        Some(mi) => e.masks.get_mut(mi as usize)?.param_mut(pid),
        None if e.def().is_some_and(|d| d.param(pid).is_none()) => None,
        None => e.params.get_mut(pid),
    }
}

// ---------------------------------------------------------------- tracking

/// A running mask-tracking job: tracked paths are written as Mask Path keyframes as they arrive
/// (one undo step for the whole track), see [`poll`].
pub struct PendingTrack {
    pub job: u64,
    pub target: MaskSel,
    /// Sequence the clip lives in.
    pub seq: filmcraft_project::ItemId,
    /// (media time, path) in tracking order.
    pub keys: Arc<Mutex<Vec<(Tick, MaskPath)>>>,
    applied: usize,
    /// When tracking starts on the clip's last frame, the media time of its last tick: a Mask Path
    /// key saved there is the start frame's key.
    tail: Option<Tick>,
    /// `Session::document_epoch` when the job started; a different value means the project was replaced.
    epoch: u64,
}

/// Longest side of the frames the tracker works on (speed; the result is in clip pixels).
const TRACK_MAX_WIDTH: f64 = 960.0;

fn track(s: &mut Session, p: &Value) -> Result<Value> {
    let clip = target_clip(s, p)?;
    let sel = s.state.selected_mask;
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = seq.find_item(clip).ok_or_else(|| bad("masks.track", "no such clip"))?;
    let it = it.clone();
    let ei = effect_index(&it.effects, p.get("effect"), sel, clip).ok_or_else(|| bad("masks.track", "no such effect on clip"))?;
    let mi = u64_p(p, "mask")
        .map(|m| m as usize)
        .or(sel.filter(|x| x.clip == clip && x.effect == ei).map(|x| x.mask))
        .ok_or_else(|| bad("masks.track", "need `mask`"))?;
    let mask = it.effects[ei].masks.get(mi).cloned().ok_or_else(|| bad("masks.track", format!("no mask {mi}")))?;
    if s.mask_jobs.iter().any(|j| j.target.clip == clip && j.target.effect == ei && j.target.mask == mi) {
        return Err(bad("masks.track", "this mask is already being tracked"));
    }
    let method = match str_p(p, "method") {
        Some(m) => TrackMethod::from_name(m).ok_or_else(|| bad("masks.track", format!("unknown method `{m}`")))?,
        None => mask.track_method,
    };
    let backward = match str_p(p, "direction").unwrap_or("forward") {
        "forward" => false,
        "backward" => true,
        d => return Err(bad("masks.track", format!("direction `{d}`: forward or backward"))),
    };
    // tracking steps through the media's frames: a subclip's are those of the media its chain ends in
    let rate = s.project.item_rate(it.item);
    let fd = rate.frame_duration();
    let at = time_p(s, p, "");
    let seq_rate = s.sequence_rate();
    let t0 = mask_time(&it, at, s.playhead(), seq_rate);
    let mt0 = it.source_time_at(t0);
    let tail = crate::commands::on_last_frame(&it, at, t0, seq_rate).then(|| it.source_time_at(it.end() - Tick(1)));
    let (a, b) = (it.source_time_at(it.start), it.source_time_at(it.end() - Tick(1)));
    let (lo, hi) = (a.min(b), a.max(b));
    let room = if backward { (mt0 - lo).0 / fd.0.max(1) } else { (hi - mt0).0 / fd.0.max(1) };
    let steps = match u64_p(p, "frames") {
        Some(n) => (n as i64).min(room),
        None => room,
    }
    .max(0) as usize;
    if steps == 0 {
        return Err(bad("masks.track", if backward { "already at the clip's first frame" } else { "already at the clip's last frame" }));
    }
    let src = s.source(it.item).ok_or_else(|| EngineError::Other("the clip has no media to track".into()))?;
    let size = filmcraft_render::source_size(&s.project, it.item).ok_or_else(|| bad("masks.track", "the clip has no picture"))?;
    let scale = (TRACK_MAX_WIDTH / size.0.max(1) as f64).min(1.0) as f32;
    let id = s.next_job_id();
    let label = format!("Track {} ({})", mask.name, if backward { "backward" } else { "forward" });
    let job = crate::Job::new(id, label.clone(), crate::JobKind::Other);
    job.progress.total.store(steps as u64, std::sync::atomic::Ordering::Relaxed);
    let keys: Arc<Mutex<Vec<(Tick, MaskPath)>>> = Arc::default();
    let (prog, res, out) = (job.progress.clone(), job.result.clone(), keys.clone());
    let start_path = mask.path_at(mt0);
    let run = move || {
        use std::sync::atomic::Ordering;
        let t0 = web_time::Instant::now();
        let gray = |t: Tick| -> filmcraft_media::Result<(filmcraft_render::track::Prepared, f64)> {
            let f = src.video_frame(filmcraft_media::FrameRequest { time: t, scale })?;
            let g = filmcraft_render::track::Gray::from_rgba8(f.width as usize, f.height as usize, &f.to_rgba8());
            Ok((filmcraft_render::track::Prepared::new(g), f.width as f64 / size.0.max(1) as f64))
        };
        let mut path = start_path;
        let mut err: Option<String> = None;
        let mut done = 0u64;
        match gray(mt0) {
            Err(e) => err = Some(format!("can't decode the clip: {e}")),
            Ok((mut prev, mut k_prev)) => {
                lock(&out).push((mt0, path.clone()));
                for step in 1..=steps {
                    if prog.cancel.load(Ordering::Relaxed) {
                        err = Some("stopped".into());
                        break;
                    }
                    let t = if backward { mt0 - Tick(fd.0 * step as i64) } else { mt0 + Tick(fd.0 * step as i64) };
                    let (next, k) = match gray(t) {
                        Ok(frame) => frame,
                        Err(e) => {
                            err = Some(format!("can't decode frame {step}: {e}"));
                            break;
                        }
                    };
                    let region: Vec<Vec2> = path.flatten(0.5).into_iter().map(|q| q * k_prev).collect();
                    let Some(st) = filmcraft_render::track::track_step(&prev, &next, &region, method) else {
                        err = Some(format!("lost track after {} frame(s): not enough detail inside the mask", step - 1));
                        break;
                    };
                    // frame pixels → clip pixels
                    let m = Affine::scale(1.0 / k, 1.0 / k).then_apply(&st.transform).then_apply(&Affine::scale(k_prev, k_prev));
                    path = path.transformed(&m);
                    lock(&out).push((t, path.clone()));
                    done += 1;
                    prog.done.store(done, Ordering::Relaxed);
                    *lock(&prog.status) = format!("Frame {step} of {steps} · {} features", st.inliers);
                    prev = next;
                    k_prev = k;
                }
            }
        }
        let secs = t0.elapsed().as_secs_f64();
        let r = match &err {
            // stopping keeps what was tracked
            Some(e) if e != "stopped" => Err(e.clone()),
            _ => Ok(filmcraft_export::Report {
                path: String::new(),
                frames: done,
                seconds: secs,
                bytes: 0,
                render_fps: done as f64 / secs.max(1e-6),
                ..Default::default()
            }),
        };
        *lock(&prog.status) = match &err {
            Some(e) => format!("{e} ({done} frame(s) tracked)"),
            None => format!("Tracked {done} frame(s) in {secs:.1}s"),
        };
        if let Err(reason) = &r {
            *lock(&prog.error) = Some(reason.clone());
        }
        *lock(&res) = Some(r);
        // The next poll can retire this job immediately. Publish its failure first.
        prog.finished.store(true, Ordering::Release);
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    s.jobs.push(job);
    s.mask_jobs.push(PendingTrack { job: id, target: MaskSel { clip, effect: ei, mask: mi }, seq: seq_id, keys, applied: 0, tail, epoch: s.document_epoch });
    let wait = crate::commands::bool_p(p, "wait").unwrap_or(false);
    if wait || cfg!(target_arch = "wasm32") {
        run();
        poll(s);
    } else if let Err(e) = crate::export_tools::spawn_job(s, id, "filmcraft-mask-track", run) {
        // The caller already sees this error. No worker will produce keys to collect.
        s.mask_jobs.retain(|pending| pending.job != id);
        return Err(e);
    }
    let st = s.jobs.iter().find(|j| j.id == id).map(crate::Job::to_json).unwrap_or(Value::Null);
    Ok(json!({"job": id, "frames": steps, "status": st}))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Cancel and drop every pending tracking job. Called when the project is replaced, so a job started
/// on the old project can never write its result into the new one.
pub fn discard_jobs(s: &mut Session) {
    use std::sync::atomic::Ordering;
    for pj in std::mem::take(&mut s.mask_jobs) {
        if let Some(j) = s.jobs.iter().find(|j| j.id == pj.job) {
            j.progress.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Write newly tracked paths as Mask Path keyframes (one merged undo step per tracking job) and
/// drop finished jobs. Called from [`Session::poll_persistence`] (once per UI frame), before each
/// top-level [`Session::execute`] (headless sessions) and after synchronous runs.
pub fn poll(s: &mut Session) {
    use std::sync::atomic::Ordering;
    let mut i = 0;
    while i < s.mask_jobs.len() {
        if s.mask_jobs[i].epoch != s.document_epoch {
            // the project was replaced under the job: its result belongs to a document that is gone
            s.error_toast("masks.track", "the project was replaced; mask tracking stopped");
            if let Some(j) = s.jobs.iter().find(|j| j.id == s.mask_jobs[i].job) {
                j.progress.cancel.store(true, Ordering::Relaxed);
            }
            s.mask_jobs.remove(i);
            continue;
        }
        let job = s.jobs.iter().find(|j| j.id == s.mask_jobs[i].job);
        let finished = job.is_none_or(|j| j.progress.finished.load(Ordering::Acquire));
        let failure = job.filter(|_| finished).and_then(|j| lock(&j.progress.error).clone().map(|why| format!("{}: {why}", j.label)));
        let new: Vec<(Tick, MaskPath)> = {
            let pj = &s.mask_jobs[i];
            lock(&pj.keys)[pj.applied..].to_vec()
        };
        if !new.is_empty() {
            let n_new = new.len();
            let pj = &s.mask_jobs[i];
            let (target, seq_id, key) = (pj.target, pj.seq, format!("mask-track-{}", pj.job));
            // only the first batch holds the start frame
            let tail = pj.tail.filter(|_| pj.applied == 0);
            let r = s.edit_merged("Track Mask", &key, move |pr, _| {
                let q = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
                let (_, it) = q.find_item_mut(target.clip).ok_or(filmcraft_edit::EditError::NoItem(target.clip))?;
                let m = it.effects.get_mut(target.effect).and_then(|e| e.masks.get_mut(target.mask)).ok_or_else(|| bad("masks.track", "the mask is gone"))?;
                if let Some((t0, _)) = new.first() {
                    crate::commands::move_tail_key_to(&mut m.path, *t0, tail);
                }
                for (t, path) in new {
                    m.path.put_keyframe(t, ParamValue::Path(path));
                }
                Ok(())
            });
            match r {
                Ok(()) => s.mask_jobs[i].applied += n_new,
                Err(e) => {
                    s.error_toast("masks.track", e.to_string());
                    if let Some(j) = s.jobs.iter().find(|j| j.id == s.mask_jobs[i].job) {
                        j.progress.cancel.store(true, Ordering::Relaxed);
                    }
                    s.mask_jobs.remove(i);
                    continue;
                }
            }
        }
        let total = lock(&s.mask_jobs[i].keys).len();
        if finished && s.mask_jobs[i].applied >= total {
            // log_jobs records the failure in Events. Report it once in the status bar too,
            // even if tracking ended before the first progress update (#4394).
            if let Some(message) = failure {
                s.events.push(crate::Event::Toast { message, error: true });
            }
            s.mask_jobs.remove(i);
            continue;
        }
        i += 1;
    }
}

#[cfg(test)]
mod stale_tracking_result_tests {
    use super::{MaskPath, lock, poll, track};
    use filmcraft_media::DemoScene;
    use filmcraft_project::{Mask, ParamValue};
    use filmcraft_time::Tick;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn relink_cancels_only_changed_source_trackers_before_poll_can_write_keys() {
        let root = crate::media_test_util::tmp_dir("mask-track-source-size");
        std::fs::create_dir_all(&root).unwrap();
        let changed_path = root.join("changed.mov");
        let stable_path = root.join("stable.mov");
        crate::media_test_util::make_movie(&changed_path, DemoScene::Aurora, 160, 90, 12);
        crate::media_test_util::make_movie(&stable_path, DemoScene::CityNight, 160, 90, 12);
        let (mut s, media, seq_id) = crate::media_test_util::session_with(&[&changed_path, &stable_path]);
        let clips: Vec<_> = s.active_sequence().unwrap().video_tracks[0].items.iter().map(|clip| clip.id).collect();
        for clip in &clips {
            let q = Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap();
            let (_, item) = q.find_item_mut(*clip).unwrap();
            item.effects.iter_mut().find(|e| e.effect == "opacity").unwrap().masks.push(Mask::new("test", MaskPath::rect(60.0, 30.0, 100.0, 60.0)));
        }
        let effect_idx = s.active_sequence().unwrap().find_item(clips[0]).unwrap().1.effects.iter().position(|e| e.effect == "opacity").unwrap();
        let old_path = MaskPath::rect(1.0, 2.0, 3.0, 4.0);
        {
            let q = Arc::make_mut(&mut s.project).sequence_mut(seq_id).unwrap();
            q.find_item_mut(clips[0]).unwrap().1.effects[effect_idx].masks[0].path.put_keyframe(Tick(0), ParamValue::Path(old_path.clone()));
        }

        for clip in &clips {
            crate::export_tools::REFUSE_NEXT_SPAWN.set(true);
            assert!(track(&mut s, &json!({"clip": clip.0, "effect": "opacity", "mask": 0, "frames": 1})).is_err());
        }
        assert_eq!(s.mask_jobs.len(), 2);
        let ids: Vec<_> = s.mask_jobs.iter().map(|job| job.job).collect();
        lock(&s.mask_jobs[0].keys).push((Tick(1), MaskPath::rect(30.0, 20.0, 50.0, 40.0)));
        lock(&s.mask_jobs[1].keys).push((Tick(1), MaskPath::rect(5.0, 6.0, 7.0, 8.0)));
        let changed_job = s.jobs.iter().find(|job| job.id == ids[0]).unwrap().clone();
        let stable_job = s.jobs.iter().find(|job| job.id == ids[1]).unwrap().clone();

        let before = s.project.clone();
        Arc::make_mut(&mut s.project).item_mut(media[0]).unwrap().as_media_mut().unwrap().info.video.as_mut().unwrap().width += 32;
        let _ = s.drain_events();
        crate::relink::cancel_mask_tracking_after_source_size_change(&mut s, &before);
        let toasts: Vec<_> = s
            .drain_events()
            .into_iter()
            .filter_map(|event| match event {
                crate::Event::Toast { message, error } => Some((message, error)),
                _ => None,
            })
            .collect();
        assert_eq!(toasts, vec![(String::from("Source dimensions changed and stopped mask tracking. Start tracking again if needed."), false)]);
        assert!(changed_job.progress.cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!stable_job.progress.cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(s.mask_jobs.len(), 1);
        assert_eq!(s.mask_jobs[0].job, stable_job.id);

        poll(&mut s);
        let q = s.active_sequence().unwrap();
        let first = &q.find_item(clips[0]).unwrap().1.effects[effect_idx].masks[0].path;
        assert_eq!(first.keyframes.len(), 1, "preserve preexisting key, reject stale queued key");
        assert_eq!(first.keyframes[0].value, ParamValue::Path(old_path));
        let second = &q.find_item(clips[1]).unwrap().1.effects[effect_idx].masks[0].path;
        assert_eq!(second.keyframes.len(), 1, "unaffected queued key applies normally");
        assert_eq!(second.keyframes[0].value, ParamValue::Path(MaskPath::rect(5.0, 6.0, 7.0, 8.0)));
        assert!(s.mask_jobs.is_empty(), "the same-size failed-spawn fixture applies its key and retires normally");

        s.history.clear();
        s.edit("Synthetic source-size history step", |project, _| {
            project.item_mut(media[0]).unwrap().as_media_mut().unwrap().info.video.as_mut().unwrap().width += 32;
            Ok(())
        })
        .unwrap();
        for clip in &clips {
            crate::export_tools::REFUSE_NEXT_SPAWN.set(true);
            assert!(track(&mut s, &json!({"clip": clip.0, "effect": "opacity", "mask": 0, "frames": 1})).is_err());
        }
        let undo_ids: Vec<_> = s.mask_jobs.iter().map(|job| job.job).collect();
        let undo_changed = s.jobs.iter().find(|job| job.id == undo_ids[0]).unwrap().clone();
        let undo_stable = s.jobs.iter().find(|job| job.id == undo_ids[1]).unwrap().clone();
        undo_changed.progress.finished.store(false, std::sync::atomic::Ordering::Relaxed);
        undo_stable.progress.finished.store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = s.drain_events();
        s.execute("edit.undo", json!({})).unwrap();
        assert!(undo_changed.progress.cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!undo_stable.progress.cancel.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(s.mask_jobs.len(), 1, "undo drops only tracking captured at the changed dimensions");
        assert_eq!(s.mask_jobs[0].job, undo_stable.id, "same-dimension tracking remains active across undo");
        let toasts: Vec<_> = s
            .drain_events()
            .into_iter()
            .filter_map(|event| match event {
                crate::Event::Toast { message, error } => Some((message, error)),
                _ => None,
            })
            .collect();
        assert_eq!(toasts, vec![(String::from("Source dimensions changed and stopped mask tracking. Start tracking again if needed."), false)]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
