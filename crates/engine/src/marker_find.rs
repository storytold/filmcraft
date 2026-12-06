//! Project-wide marker search and going to a marker.
//!
//! | Id | What it does |
//! |---|---|
//! | `markers.find` | lists the markers of every sequence, media item and timeline clip that match a text, a colour and a kind |
//! | `markers.goTo` | opens the marker's sequence or source and puts the playhead on the marker's start |
//!
//! Each result carries an `owner` object in the form `markers.goTo` takes:
//! `{"target":"program","sequence":id}` for a sequence marker, `{"target":"source","item":id}`
//! for a clip marker of a media item, and `{"target":"clip","sequence":id,"clip":id}` for a
//! marker of one clip on a timeline. `markers.edit` and `markers.delete` take the first two.
//! Edit ▸ Find's Markers scope (`crate::project_tools`) walks the same results.

use filmcraft_project::find::markers::{MarkerColor, MarkerField, MarkerHit, MarkerOwner, MarkerQuery};
use filmcraft_project::{ClipId, ItemId, Marker, MarkerId, MarkerKind};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, bool_p, marker_color_p, str_p, u64_p};
use crate::{EngineError, Result, Session};

const FIND: &str = "markers.find";
const GO_TO: &str = "markers.goTo";

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: FIND,
            label: "Find Markers",
            menu: &[],
            shortcut: None,
            params: r#"{"text":str?,"in":"all|name|comment"?,"caseSensitive":bool=false,"color":label_or_hex?,"kind":"comment|chapter|segmentation|webLink|flashCue"?}"#,
            enabled: always,
            run: find,
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        CommandSpec {
            id: GO_TO,
            label: "Go to Marker",
            menu: &[],
            shortcut: None,
            params: r#"{"target":"program|source|clip","sequence":id?,"item":id?,"clip":id?,"marker":id}"#,
            enabled: always,
            run: go_to_p,
            journal: true,
            named: crate::commands::NamedKeys::NONE,
        },
    ]
}

/// The marker search described by `text`, `in`, `caseSensitive`, `color` and `kind`.
pub(crate) fn query_p(p: &Value, cmd: &str) -> Result<MarkerQuery> {
    let text = match p.get("text") {
        None | Some(Value::Null) => String::new(),
        Some(v) => v.as_str().filter(|t| t.len() <= 65536).ok_or_else(|| bad(cmd, "text must be a string of at most 65536 bytes"))?.to_string(),
    };
    let field = match str_p(p, "in") {
        None => MarkerField::All,
        Some(f) => MarkerField::from_name(f).ok_or_else(|| bad(cmd, "in must be all, name or comment"))?,
    };
    let color = marker_color_p(p, cmd)?.map(|(preset, custom)| custom.map_or(MarkerColor::Preset(preset), MarkerColor::Custom));
    let kind = match p.get("kind") {
        None | Some(Value::Null) => None,
        Some(v) => {
            Some(kind_from_name(v.as_str().unwrap_or_default()).ok_or_else(|| bad(cmd, "kind must be comment, chapter, segmentation, webLink or flashCue"))?)
        }
    };
    Ok(MarkerQuery { text, field, case_sensitive: bool_p(p, "caseSensitive").unwrap_or(false), color, kind })
}

fn kind_name(kind: MarkerKind) -> &'static str {
    match kind {
        MarkerKind::Comment => "comment",
        MarkerKind::Chapter => "chapter",
        MarkerKind::Segmentation => "segmentation",
        MarkerKind::WebLink => "webLink",
        MarkerKind::FlashCue => "flashCue",
    }
}

fn kind_from_name(s: &str) -> Option<MarkerKind> {
    Some(match s {
        "comment" => MarkerKind::Comment,
        "chapter" => MarkerKind::Chapter,
        "segmentation" => MarkerKind::Segmentation,
        "webLink" => MarkerKind::WebLink,
        "flashCue" => MarkerKind::FlashCue,
        _ => return None,
    })
}

/// The owner in the parameter form of `markers.goTo` / `markers.edit`.
pub(crate) fn owner_json(owner: MarkerOwner) -> Value {
    match owner {
        MarkerOwner::Sequence(q) => json!({"target": "program", "sequence": q.0}),
        MarkerOwner::Media(i) => json!({"target": "source", "item": i.0}),
        MarkerOwner::Clip { sequence, clip } => json!({"target": "clip", "sequence": sequence.0, "clip": clip.0}),
    }
}

fn hit_json(s: &Session, h: &MarkerHit) -> Value {
    let name = |id: ItemId| s.project.item(id).map(|i| i.name.clone()).unwrap_or_default();
    let (item, clip) = match h.owner {
        MarkerOwner::Sequence(q) => (q, None),
        MarkerOwner::Media(i) => (i, None),
        MarkerOwner::Clip { sequence, clip } => (sequence, Some(clip)),
    };
    let m = h.marker;
    let mut v = json!({
        "owner": owner_json(h.owner),
        "ownerName": name(item),
        "marker": m.id.0,
        "start": m.start.0,
        "duration": m.duration.0,
        // the filter's own spelling, so a result's kind can be passed back as `kind`
        "kind": kind_name(m.kind),
        "name": m.name,
        "comment": m.comment,
        "color": m.color_value(),
        "author": m.author,
        "url": m.url,
    });
    if let Some((_, it)) = clip.and_then(|c| s.project.sequence(item)?.find_item(c)) {
        v["clipName"] = json!(if it.name.is_empty() { name(it.item) } else { it.name.clone() });
    }
    v
}

fn find(s: &mut Session, p: &Value) -> Result<Value> {
    let q = query_p(p, FIND)?;
    let hits = q.find(&s.project);
    Ok(json!({"count": hits.len(), "markers": hits.iter().map(|h| hit_json(s, h)).collect::<Vec<_>>()}))
}

fn id_p(p: &Value, key: &str, fallback: Option<u64>) -> Result<u64> {
    match p.get(key) {
        Some(v) => v.as_u64().ok_or_else(|| bad(GO_TO, format!("{key} must be an id"))),
        None => fallback.ok_or_else(|| bad(GO_TO, format!("need {key}"))),
    }
}

/// The owner named by `target` and `sequence` / `item` / `clip` (the open sequence or source when
/// the id is left out).
fn owner_p(s: &Session, p: &Value) -> Result<MarkerOwner> {
    match str_p(p, "target").unwrap_or("program") {
        "program" => Ok(MarkerOwner::Sequence(ItemId(id_p(p, "sequence", s.state.active_sequence.map(|q| q.0))?))),
        "source" => Ok(MarkerOwner::Media(ItemId(id_p(p, "item", s.state.source_item.map(|i| i.0))?))),
        "clip" => Ok(MarkerOwner::Clip { sequence: ItemId(id_p(p, "sequence", s.state.active_sequence.map(|q| q.0))?), clip: ClipId(id_p(p, "clip", None)?) }),
        _ => Err(bad(GO_TO, "target must be program, source or clip")),
    }
}

fn go_to_p(s: &mut Session, p: &Value) -> Result<Value> {
    let owner = owner_p(s, p)?;
    let marker = MarkerId(u64_p(p, "marker").ok_or_else(|| bad(GO_TO, "need marker id"))?);
    go_to(s, owner, marker)
}

fn find_marker(markers: &[Marker], id: MarkerId) -> Result<&Marker> {
    markers.iter().find(|m| m.id == id).ok_or_else(|| bad(GO_TO, "no such marker in this owner"))
}

/// Open the marker's sequence or source and put the playhead on the marker's start. A marker of
/// a timeline clip goes to the frame of the sequence where the clip shows the marker.
pub(crate) fn go_to(s: &mut Session, owner: MarkerOwner, marker: MarkerId) -> Result<Value> {
    match owner {
        MarkerOwner::Sequence(q) => {
            let seq = s.project.sequence(q).ok_or_else(|| bad(GO_TO, "no such sequence"))?;
            let t = find_marker(&seq.markers, marker)?.start;
            open_sequence_at(s, q, t, marker)
        }
        MarkerOwner::Media(item) => {
            let v = crate::clip_ops::source_view(s, item).ok_or_else(|| bad(GO_TO, "no such source"))?;
            let t = find_marker(&v.markers, marker).map_err(|_| bad(GO_TO, "no such marker in this source"))?.start;
            s.execute("source.open", json!({"item": item.0}))?;
            let r = s.execute("source.setPlayhead", json!({"time": t.0}))?;
            Ok(json!({"owner": owner_json(owner), "marker": marker.0, "time": r["time"]}))
        }
        MarkerOwner::Clip { sequence, clip } => {
            let seq = s.project.sequence(sequence).ok_or_else(|| bad(GO_TO, "no such sequence"))?;
            let (_, it) = seq.find_item(clip).ok_or_else(|| bad(GO_TO, "no such clip"))?;
            let media_time = find_marker(&it.markers, marker)?.start;
            let t = crate::sequence_tools::timeline_time_of(it, media_time)
                .ok_or_else(|| EngineError::Other("The marker is outside the part of the clip used in the sequence".into()))?;
            open_sequence_at(s, sequence, t, marker).map(|mut v| {
                v["owner"] = owner_json(owner);
                v
            })
        }
    }
}

fn open_sequence_at(s: &mut Session, q: ItemId, t: Tick, marker: MarkerId) -> Result<Value> {
    s.execute("sequence.open", json!({"item": q.0}))?;
    s.set_playhead(t);
    Ok(json!({"owner": owner_json(MarkerOwner::Sequence(q)), "marker": marker.0, "time": s.playhead().0}))
}
