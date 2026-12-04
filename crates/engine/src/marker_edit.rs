//! Explicit marker ownership and atomic single/bulk edits.
use crate::{
    EngineError, Result, Session,
    commands::{bad, marker_author_p, marker_color_p},
};
use filmcraft_project::{ClipId, ItemId, Marker, MarkerId, MarkerKind, Project};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};
use std::collections::BTreeSet;

enum MarkerTarget {
    Item(ItemId),
    Clip { sequence: ItemId, clip: ClipId },
}

fn list<'a>(project: &'a mut Project, target: &MarkerTarget) -> Result<&'a mut Vec<Marker>> {
    match target {
        MarkerTarget::Item(owner) => match &mut project.item_mut(*owner).ok_or_else(|| EngineError::Other("Marker owner no longer exists".into()))?.kind {
            filmcraft_project::ItemKind::Media(m) => Ok(&mut m.markers),
            filmcraft_project::ItemKind::Sequence(q) => Ok(&mut std::sync::Arc::make_mut(q).markers),
            _ => Err(EngineError::Other("This item cannot own markers".into())),
        },
        MarkerTarget::Clip { sequence, clip } => {
            let q = project.sequence_mut(*sequence).ok_or_else(|| EngineError::Other("Marker sequence no longer exists".into()))?;
            let (tid, _) = q.find_item(*clip).ok_or_else(|| EngineError::Other("Marker clip no longer exists".into()))?;
            if q.track(tid).is_some_and(|t| t.locked) {
                return Err(EngineError::Other("Track is locked".into()));
            }
            let (_, it) = q.find_item_mut(*clip).ok_or_else(|| EngineError::Other("Marker clip no longer exists".into()))?;
            Ok(&mut it.markers)
        }
    }
}

struct TargetInfo {
    target: MarkerTarget,
    rate: FrameRate,
    lower: Tick,
    upper: Tick,
    visible: Option<BTreeSet<MarkerId>>,
    clip_span: Option<(Tick, Tick)>,
}

fn resolve_target(s: &Session, p: &Value, id: &str) -> Result<TargetInfo> {
    match p.get("target") {
        None | Some(Value::String(_)) if p.get("target").is_none_or(|v| v == "program") => {
            let owner = item(p, "sequence", s.state.active_sequence, id)?;
            let q = s.project.sequence(owner).ok_or_else(|| bad(id, "no such sequence"))?;
            Ok(TargetInfo {
                target: MarkerTarget::Item(owner),
                rate: q.settings.frame_rate,
                lower: Tick::ZERO,
                upper: Tick::MAX,
                visible: None,
                clip_span: None,
            })
        }
        Some(Value::String(t)) if t == "source" => {
            let source = item(p, "item", s.state.source_item, id)?;
            let v = crate::clip_ops::source_view(s, source).ok_or_else(|| bad(id, "no such source"))?;
            Ok(TargetInfo {
                target: MarkerTarget::Item(v.media),
                rate: v.rate,
                lower: v.start,
                upper: v.end,
                visible: Some(v.markers.iter().map(|m| m.id).collect::<BTreeSet<_>>()),
                clip_span: None,
            })
        }
        Some(Value::String(t)) if t == "clip" => {
            let sequence = item(p, "sequence", s.state.active_sequence, id)?;
            let clip = ClipId(p.get("clip").and_then(Value::as_u64).ok_or_else(|| bad(id, "need clip id"))?);
            let q = s.project.sequence(sequence).ok_or_else(|| bad(id, "no such sequence"))?;
            let (tid, it) = q.find_item(clip).ok_or_else(|| bad(id, "no such clip"))?;
            if q.track(tid).is_some_and(|tr| tr.locked) {
                return Err(EngineError::Other("Track is locked".into()));
            }
            Ok(TargetInfo {
                target: MarkerTarget::Clip { sequence, clip },
                rate: q.settings.frame_rate,
                lower: Tick::ZERO,
                upper: Tick::MAX,
                visible: None,
                clip_span: Some((it.start, it.end())),
            })
        }
        _ => Err(bad(id, "target must be program, source or clip")),
    }
}

fn parse_edit_time(s: &Session, p: &Value, info: &TargetInfo, id: &str) -> Result<Option<Tick>> {
    if let Some(mt) = p.get("mediaTime") {
        if p.get("time").is_some() || p.get("frame").is_some() {
            return Err(bad(id, "use mediaTime, time or frame, not more than one"));
        }
        return Ok(Some(Tick(mt.as_i64().ok_or_else(|| bad(id, "mediaTime must be integer ticks"))?)));
    }
    let raw = match p.get("time") {
        Some(v) => {
            if p.get("frame").is_some() {
                return Err(bad(id, "use time or frame, not both"));
            }
            Some(Tick(v.as_i64().ok_or_else(|| bad(id, "time must be integer ticks"))?))
        }
        None => frames(p, "frame", info.rate, id)?,
    };
    let Some(t) = raw else { return Ok(None) };
    if let MarkerTarget::Clip { sequence, clip } = info.target {
        if let Some((start, end)) = info.clip_span
            && (t < start || t >= end)
        {
            return Err(bad(id, "marker time is outside the clip range"));
        }
        let q = s.project.sequence(sequence).ok_or_else(|| bad(id, "no such sequence"))?;
        let (_, it) = q.find_item(clip).ok_or_else(|| bad(id, "no such clip"))?;
        return Ok(Some(it.source_time_at(t)));
    }
    Ok(Some(t))
}

fn item(p: &Value, key: &str, fallback: Option<ItemId>, id: &str) -> Result<ItemId> {
    match p.get(key) {
        Some(v) => v.as_u64().map(ItemId).ok_or_else(|| bad(id, "owner must be an item id")),
        None => fallback.ok_or_else(|| bad(id, "no marker owner is open")),
    }
}
fn frames(p: &Value, key: &str, rate: FrameRate, id: &str) -> Result<Option<Tick>> {
    p.get(key)
        .map(|v| {
            let f = v.as_i64().ok_or_else(|| bad(id, "frame values must be integers"))?;
            if f < 0 || f > rate.frame_at(Tick::MAX) {
                return Err(bad(id, "frame value is outside the supported time range"));
            }
            Ok(rate.tick_of(f))
        })
        .transpose()
}

pub(crate) fn run(s: &mut Session, p: &Value, delete: bool) -> Result<Value> {
    let id = if delete { "markers.delete" } else { "markers.edit" };
    let info = resolve_target(s, p, id)?;
    let rate = info.rate;
    let ids: BTreeSet<MarkerId> = if let Some(v) = p.get("markers") {
        if p.get("marker").is_some() {
            return Err(bad(id, "use marker or markers, not both"));
        }
        let a = v.as_array().filter(|a| !a.is_empty() && a.len() <= 100_000).ok_or_else(|| bad(id, "markers must contain 1 to 100000 ids"))?;
        a.iter().map(|v| v.as_u64().map(MarkerId).ok_or_else(|| bad(id, "invalid marker id"))).collect::<Result<_>>()?
    } else {
        BTreeSet::from([MarkerId(p.get("marker").and_then(Value::as_u64).ok_or_else(|| bad(id, "need marker id"))?)])
    };
    let time = parse_edit_time(s, p, &info, id)?;
    // Match the established command contract: null leaves duration unchanged, and
    // edited durations are bounded independently of a marker's imported original.
    let duration = match p.get("durationFrames").filter(|v| !v.is_null()) {
        None => None,
        Some(value) => {
            let frames =
                value.as_i64().filter(|f| (0..=10_000_000).contains(f)).ok_or_else(|| bad(id, "durationFrames must be a whole number from 0 to 10000000"))?;
            Some(rate.tick_of(frames))
        }
    };
    if ids.len() > 1 && (time.is_some() || duration.is_some()) {
        return Err(bad(id, "time edits require a single marker"));
    }
    let color = marker_color_p(p, id)?;
    let author = marker_author_p(p, id)?;
    let kind = match p.get("kind") {
        None | Some(Value::Null) => None,
        Some(value) => Some(match value.as_str() {
            Some("comment") => MarkerKind::Comment,
            Some("chapter") => MarkerKind::Chapter,
            Some("segmentation") => MarkerKind::Segmentation,
            Some("webLink") => MarkerKind::WebLink,
            Some("flashCue") => MarkerKind::FlashCue,
            _ => return Err(bad(id, "kind must be comment, chapter, segmentation, webLink or flashCue")),
        }),
    };
    let text = |key| -> Result<Option<String>> {
        p.get(key)
            .map(|v| v.as_str().filter(|v| v.len() <= 65536).map(str::to_owned).ok_or_else(|| bad(id, "marker text must be a string of at most 65536 bytes")))
            .transpose()
    };
    let name = text("name")?;
    let comment = text("comment")?;
    let url = match p.get("url") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let value = value
                .as_str()
                .filter(|v| v.len() <= 8192 && !v.chars().any(char::is_control))
                .ok_or_else(|| bad(id, "url must be text of at most 8192 bytes without control characters"))?
                .trim();
            if !value.is_empty() && filmcraft_project::marker_web_url(value).is_none() {
                return Err(bad(id, "url must be an absolute HTTP or HTTPS address without credentials"));
            }
            Some(value.to_string())
        }
    };
    let set_default = p.get("setDefault").and_then(Value::as_bool).unwrap_or(false);
    s.edit(if delete { "Delete Markers" } else { "Edit Markers" }, |project, _| {
        let markers = list(project, &info.target)?;
        let present: BTreeSet<_> = markers.iter().map(|m| m.id).collect();
        if !ids.is_subset(&present) {
            return Err(bad(id, "no such marker in this owner"));
        }
        if info.visible.as_ref().is_some_and(|v| !ids.is_subset(v)) {
            return Err(bad(id, "marker is outside the source view"));
        }
        for m in markers.iter().filter(|m| ids.contains(&m.id)) {
            if !delete && (time.is_some() || duration.is_some()) {
                let start = time.unwrap_or(m.start);
                let dur = duration.unwrap_or(m.duration);
                let end = start.0.checked_add(dur.0).ok_or_else(|| bad(id, "marker end overflows"))?;
                if start < info.lower || start >= info.upper || dur < Tick::ZERO || end > info.upper.0 {
                    return Err(bad(id, "marker range is outside the source or supported time range"));
                }
            }
        }
        if delete {
            markers.retain(|m| !ids.contains(&m.id));
        } else {
            for m in markers.iter_mut().filter(|m| ids.contains(&m.id)) {
                if let Some(v) = &name {
                    m.name.clone_from(v);
                }
                if let Some(v) = &comment {
                    m.comment.clone_from(v);
                }
                if let Some(v) = &url {
                    m.url.clone_from(v);
                }
                if let Some(v) = &author {
                    m.author.clone_from(v);
                }
                if let Some(kind) = kind {
                    m.kind = kind;
                }
                if let Some((preset, custom)) = color {
                    if custom.is_none() {
                        m.color = preset;
                    }
                    m.custom_color = custom;
                }
                if let Some(v) = time {
                    m.start = v;
                }
                if let Some(v) = duration {
                    m.duration = v;
                }
            }
            markers.sort_by_key(|m| m.start);
        }
        Ok(())
    })?;
    if !delete
        && set_default
        && let Some((preset, custom)) = color
    {
        s.state.default_marker_color = Some(preset);
        s.state.default_marker_custom_color = custom;
    }
    Ok(json!({"count":ids.len()}))
}
