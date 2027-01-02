//! Sequence ▸ Select Clips by Frame Rate: the video clips whose own frame rate is not the sequence's.

use filmcraft_media::{Generator, MediaKind};
use filmcraft_project::{Project, Sequence, TrackItem};

use super::{ClipId, ItemKind, MediaRef, Result, Session, Value, bad, json};
use crate::EngineError;
use crate::commands::with_links;

const SELECT: &str = "sequence.selectByFrameRate";

/// The video clips of one frame rate.
#[derive(Clone, Debug)]
pub struct FrameRateGroup {
    /// The name `sequence.selectByFrameRate` takes for the group, such as `30` or `29.97`.
    pub rate: String,
    /// The clips on unlocked tracks.
    pub clips: Vec<ClipId>,
    /// How many more are on locked tracks.
    pub locked: usize,
}

/// Whether `item` has frames of its own at a rate: not a still, a graphic, a matte, an adjustment layer or a held
/// frame.
fn has_frames(project: &Project, item: &TrackItem) -> bool {
    if item.frame_hold.is_some() {
        return false;
    }
    match project.resolve_media(item.item) {
        Some((_, media, _)) => {
            let flat = matches!(media.media, MediaRef::Generator(Generator::ColorMatte { .. } | Generator::BlackVideo | Generator::TransparentVideo));
            media.info.video.is_some() && media.info.kind != MediaKind::Still && !flat
        }
        None => project.item(item.item).is_some_and(|i| matches!(i.kind, ItemKind::Sequence(_))),
    }
}

/// The video clips of `seq` whose own frame rate is not the sequence's, by rate; the rate with most clips first.
pub fn frame_rate_groups(project: &Project, seq: &Sequence) -> Vec<FrameRateGroup> {
    let sequence = seq.settings.frame_rate;
    let mut groups: Vec<FrameRateGroup> = Vec::new();
    let mut places = std::collections::HashMap::new();
    for track in &seq.video_tracks {
        for item in &track.items {
            if !has_frames(project, item) {
                continue;
            }
            let rate = project.item_rate(item.item);
            if rate.frame_duration() == sequence.frame_duration() || rate.label() == sequence.label() {
                continue;
            }
            let place = *places.entry(rate.label()).or_insert_with(|| {
                groups.push(FrameRateGroup { rate: rate.label(), clips: Vec::new(), locked: 0 });
                groups.len() - 1
            });
            if let Some(group) = groups.get_mut(place) {
                if track.locked {
                    group.locked += 1;
                } else {
                    group.clips.push(item.id);
                }
            }
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.clips.len()));
    groups
}

pub(crate) fn select_by_frame_rate(s: &mut Session, p: &Value) -> Result<Value> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let groups = frame_rate_groups(&s.project, q);
    let sequence = q.settings.frame_rate.label();
    let Some(wanted) = p.get("rates").filter(|v| !v.is_null()) else {
        let rates: Vec<Value> = groups.iter().map(|g| json!({"rate": g.rate, "clips": g.clips.len(), "locked": g.locked})).collect();
        return Ok(json!({"sequence": sequence, "rates": rates}));
    };
    let wanted: Vec<&str> = wanted
        .as_array()
        .and_then(|list| list.iter().map(Value::as_str).collect())
        .ok_or_else(|| bad(SELECT, "`rates` must be a list of names such as \"30\""))?;
    let chosen: Vec<&FrameRateGroup> = groups.iter().filter(|g| wanted.contains(&g.rate.as_str())).collect();
    let clips: Vec<ClipId> = chosen.iter().flat_map(|g| g.clips.iter().copied()).collect();
    let locked: usize = chosen.iter().map(|g| g.locked).sum();
    let open = |c: &ClipId| q.find_item(*c).is_some_and(|(t, _)| q.track(t).is_some_and(|t| !t.locked));
    let selection: Vec<ClipId> = with_links(s, &clips).into_iter().filter(open).collect();
    // a clip selection replaces every other one, as `timeline.select` does
    s.state.edit_points.clear();
    s.state.trim_shift = Default::default();
    s.state.transition_selection.clear();
    s.state.gap_selection = None;
    s.state.caption_selection.clear();
    s.state.selection = selection;
    Ok(json!({"sequence": sequence, "clips": clips.iter().map(|c| c.0).collect::<Vec<_>>(), "lockedLeftOut": locked}))
}
