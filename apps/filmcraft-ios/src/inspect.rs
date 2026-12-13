//! JSON views of the open project for the SwiftUI panels: the bins with each item's media details
//! and proxy state, the timeline with what each clip is, and a clip's effects as Effect Controls
//! shows them. Edits never go through here: they are engine commands.

use filmcraft_engine::Session;
use filmcraft_project::{ClipId, EffectKind, ItemKind, ParamKind, ParamValue, Project, ProjectItem, TrackItem};
use filmcraft_time::Tick;
use serde_json::{Value, json};

fn hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

fn label_color(it: &ProjectItem) -> String {
    hex(it.custom_label_color.as_ref().map_or_else(|| it.label.rgb(), |c| c.0))
}

/// What an item is, as the panels draw it.
pub fn item_kind(it: &ProjectItem) -> &'static str {
    match &it.kind {
        ItemKind::Media(m) => match m.info.kind {
            filmcraft_media::MediaKind::Movie => {
                if m.info.video.is_some() {
                    "video"
                } else {
                    "audio"
                }
            }
            filmcraft_media::MediaKind::AudioOnly => "audio",
            filmcraft_media::MediaKind::Still => "still",
            filmcraft_media::MediaKind::ImageSequence => "imageSequence",
            filmcraft_media::MediaKind::Synthetic => "synthetic",
        },
        ItemKind::Sequence(q) => {
            if q.multicam.is_some() {
                "multicam"
            } else {
                "sequence"
            }
        }
        ItemKind::Script(_) => "script",
        ItemKind::Subclip { .. } => "subclip",
        ItemKind::AdjustmentLayer { .. } => "adjustment",
        ItemKind::Graphic { .. } => "graphic",
    }
}

fn item_json(p: &Project, it: &ProjectItem, status: Option<&Value>) -> Value {
    let mut v = json!({
        "id": it.id.0,
        "name": it.name,
        "kind": item_kind(it),
        "type": it.type_label(),
        "duration": it.duration().0,
        "label": it.label.name(),
        "labelColor": label_color(it),
    });
    match &it.kind {
        ItemKind::Media(m) => {
            let video = m.info.video.as_ref();
            let audio = m.info.audio();
            v["media"] = json!({
                "width": video.map(|x| x.width),
                "height": video.map(|x| x.height),
                "fps": video.map(|x| x.frame_rate.as_f64()),
                "codec": video.map(|x| x.codec.clone()).or_else(|| audio.map(|a| a.codec.clone())),
                "hasVideo": video.is_some(),
                "hasAudio": audio.is_some(),
                "audioStreams": m.info.audio_streams.len(),
                "channels": audio.map(|a| a.channels),
                "sampleRate": audio.map(|a| a.sample_rate),
                "path": match &m.media { filmcraft_project::MediaRef::File { path } => Some(path.clone()), _ => None },
                "markIn": m.mark_in.map(|t| t.0),
                "markOut": m.mark_out.map(|t| t.0),
                "status": status.and_then(|s| s.get("status")).cloned().unwrap_or(Value::Null),
                "proxy": status.and_then(|s| s.get("proxy")).cloned().unwrap_or(Value::Null),
            });
        }
        ItemKind::Sequence(q) => {
            v["sequence"] = json!({
                "width": q.settings.width,
                "height": q.settings.height,
                "fps": q.settings.frame_rate.as_f64(),
                "videoTracks": q.video_tracks.len(),
                "audioTracks": q.audio_tracks.len(),
            });
        }
        ItemKind::Subclip { parent, range, .. } => {
            v["subclip"] = json!({"parent": parent.0, "start": range.start.0, "duration": range.duration.0});
            if let Some(m) = p.item(*parent).and_then(|x| x.as_media())
                && let Some(video) = m.info.video.as_ref()
            {
                v["media"] = json!({"width": video.width, "height": video.height, "fps": video.frame_rate.as_f64(), "hasVideo": true, "hasAudio": m.info.audio().is_some()});
            }
        }
        _ => {}
    }
    v
}

/// The bins, every item in them with its media and proxy state, and the project's own state.
pub fn project(s: &mut Session) -> Value {
    let statuses = s.execute("media.status", json!({})).unwrap_or(Value::Null);
    let by_item: std::collections::HashMap<u64, &Value> =
        statuses.as_array().map(|a| a.iter().filter_map(|v| Some((v.get("item")?.as_u64()?, v))).collect()).unwrap_or_default();
    let mut out = filmcraft_engine::commands::inspect_project(s);
    let p = &s.project;
    let items: serde_json::Map<String, Value> = p
        .items
        .values()
        .filter(|it| !matches!(it.kind, ItemKind::Graphic { .. }))
        .map(|it| (it.id.0.to_string(), item_json(p, it, by_item.get(&it.id.0).copied())))
        .collect();
    out["items"] = Value::Object(items);
    out["epoch"] = json!(s.document_epoch);
    out["useProxies"] = json!(s.media.use_proxies());
    out["canUndo"] = json!(s.history.can_undo());
    out["canRedo"] = json!(s.history.can_redo());
    out
}

fn clip_kind(p: &Project, ti: &TrackItem) -> &'static str {
    if ti.multicam.is_some() {
        return "multicam";
    }
    p.item(ti.item).map(item_kind).unwrap_or("missing")
}

/// The active (or the named) sequence as the Timeline draws it: the engine's sequence view, with
/// what each clip is, its label colour, the caption tracks, track targeting and the frame duration.
pub fn timeline(s: &Session, item: Option<filmcraft_project::ItemId>) -> Option<Value> {
    let id = item.or(s.state.active_sequence)?;
    let q = s.project.sequence(id)?;
    let mut v = filmcraft_engine::commands::inspect_sequence(s, id, q);
    let p = &s.project;
    for kind in ["video", "audio"] {
        let Some(tracks) = v.get_mut(kind).and_then(Value::as_array_mut) else { continue };
        let source_tracks = if kind == "video" { &q.video_tracks } else { &q.audio_tracks };
        for (tv, t) in tracks.iter_mut().zip(source_tracks) {
            if let Some(items) = tv.get_mut("items").and_then(Value::as_array_mut) {
                for (iv, ti) in items.iter_mut().zip(&t.items) {
                    iv["kind"] = json!(clip_kind(p, ti));
                    iv["itemName"] = json!(p.item(ti.item).map(|x| x.name.clone()));
                    iv["labelColor"] = json!(hex(ti.custom_label_color.as_ref().map_or_else(|| ti.label.rgb(), |c| c.0)));
                    iv["keyframed"] = json!(ti.effects.iter().any(|e| e.params.values().any(|p| p.is_animated())));
                    iv["multicamAngle"] = json!(ti.multicam.map(|m| m.angle));
                    iv["audioStream"] = json!(ti.audio_stream);
                }
            }
            let targeting = s.state.targeting.get(&id);
            tv["targeted"] = json!(targeting.is_some_and(|tg| tg.targeted.contains(&t.id)));
            tv["sourcePatched"] = json!(targeting.is_some_and(|tg| tg.video_dest == Some(t.id) || tg.audio_dest == Some(t.id)));
        }
    }
    v["captionTracks"] = Value::Array(
        q.caption_tracks
            .iter()
            .map(|t| {
                json!({
                    "id": t.id.0, "name": t.name, "language": t.language, "enabled": t.enabled, "locked": t.locked,
                    "captions": t.captions.iter().map(|c| json!({"id": c.id.0, "start": c.start.0, "duration": c.duration.0, "text": c.text, "speaker": c.speaker})).collect::<Vec<_>>(),
                })
            })
            .collect(),
    );
    if let Some(markers) = v.get_mut("markers").and_then(Value::as_array_mut) {
        for (mv, m) in markers.iter_mut().zip(&q.markers) {
            mv["colorHex"] = json!(hex(m.custom_color.as_ref().map_or_else(|| m.color.rgb(), |c| c.0)));
        }
    }
    v["captionSelection"] = json!(s.state.caption_selection.iter().map(|c| c.0).collect::<Vec<_>>());
    v["frameTicks"] = json!(q.settings.frame_rate.frame_duration().0);
    v["fps"] = json!(q.settings.frame_rate.as_f64());
    v["snapping"] = json!(s.state.snapping);
    v["linkedSelection"] = json!(s.state.linked_selection);
    v["revision"] = json!(s.revision);
    v["openSequences"] = json!(s.state.open_sequences.iter().map(|i| i.0).collect::<Vec<_>>());
    Some(v)
}

/// A parameter value as `effects.setParam` takes it back.
pub fn param_json(v: &ParamValue) -> Value {
    let num = |x: f64| if x.is_finite() { json!(x) } else { Value::Null };
    match v {
        ParamValue::Float(x) => num(*x),
        ParamValue::Vec2(p) => json!([num(p.x), num(p.y)]),
        ParamValue::Color(c) => json!(c),
        ParamValue::Bool(b) => json!(b),
        ParamValue::Choice(i) => json!(i),
        ParamValue::Text(t) => json!(t),
        ParamValue::Curve(points) => json!(points),
        ParamValue::Path(_) => Value::Null,
    }
}

fn param_kind(k: &ParamKind) -> Value {
    match k {
        ParamKind::Float { min, max, soft_min, soft_max, unit, decimals } => {
            json!({"type": "float", "min": min, "max": max, "softMin": soft_min, "softMax": soft_max, "unit": unit, "decimals": decimals})
        }
        ParamKind::Choice(options) => json!({"type": "choice", "options": options}),
        ParamKind::Point => json!({"type": "point"}),
        ParamKind::Color => json!({"type": "color"}),
        ParamKind::Bool => json!({"type": "bool"}),
        ParamKind::Angle => json!({"type": "angle"}),
        ParamKind::Text => json!({"type": "text"}),
        ParamKind::Curve { hue } => json!({"type": "curve", "hue": hue}),
        ParamKind::Wheel => json!({"type": "wheel"}),
        ParamKind::Path => json!({"type": "path"}),
    }
}

/// A clip's effects as Effect Controls shows them at `time` (default: the playhead): each effect
/// with every parameter's definition, its value there, and its keyframes (clip time).
pub fn clip_effects(s: &Session, clip: ClipId, time: Option<Tick>) -> Option<Value> {
    let seq = s.active_sequence()?;
    let (track, ti) = seq.find_item(clip)?;
    let t = time.unwrap_or_else(|| s.playhead());
    let rel = Tick((t.0 - ti.start.0).clamp(0, ti.duration.0.max(0)));
    let defs = filmcraft_project::effect_defs();
    let effects: Vec<Value> = ti
        .effects
        .iter()
        .enumerate()
        .map(|(index, e)| {
            let def = defs.iter().find(|d| d.id == e.effect);
            let params: Vec<Value> = def
                .map(|d| {
                    d.params
                        .iter()
                        .map(|pd| {
                            let p = e.params.get(pd.id);
                            let value = p.map(|p| p.value_at(rel)).unwrap_or_else(|| pd.default.clone());
                            json!({
                                "id": pd.id,
                                "label": pd.label,
                                "group": pd.group,
                                "kind": param_kind(&pd.kind),
                                "animatable": pd.animatable,
                                "animated": p.is_some_and(|p| p.is_animated()),
                                "keyframes": p.map(|p| p.keyframes.iter().map(|k| k.time.0).collect::<Vec<_>>()).unwrap_or_default(),
                                "value": param_json(&value),
                                "default": param_json(&pd.default),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "index": index,
                "effect": e.effect,
                "name": def.map(|d| d.name).unwrap_or("Unknown effect"),
                "kind": def.map(|d| match d.kind { EffectKind::Video => "video", EffectKind::Audio => "audio", EffectKind::VideoTransition => "videoTransition", EffectKind::AudioTransition => "audioTransition" }),
                "intrinsic": def.is_some_and(|d| d.intrinsic),
                "enabled": e.enabled,
                "masks": e.masks.len(),
                "params": params,
            })
        })
        .collect();
    Some(json!({
        "clip": clip.0,
        "track": track.0,
        "item": ti.item.0,
        "name": ti.name,
        "start": ti.start.0,
        "duration": ti.duration.0,
        "clipTime": rel.0,
        "speed": ti.speed,
        "effects": effects,
    }))
}
