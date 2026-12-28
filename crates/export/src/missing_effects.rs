//! Effects an export leaves out because this build doesn't have them: they came from a plug-in that
//! isn't here, or a newer version made the project. They stay in the project and do nothing, so the
//! export says so instead of passing the result off as complete.

use std::collections::{BTreeMap, HashSet};

use filmcraft_project::{EffectInstance, ItemId, Project, Track, TrackId, TrackItem};
use filmcraft_render::remix;
use filmcraft_time::TimeRange;

use super::format::ExportSettings;

/// Whether `e` is on but can't run here. The remix state has no definition either, but plays.
fn missing(e: &EffectInstance) -> bool {
    let bypassed = || e.param("bypass").and_then(|p| p.value.as_bool()).unwrap_or(false);
    e.enabled && e.def().is_none() && e.effect != remix::EFFECT && !bypassed()
}

/// One warning per missing effect in what `settings` exports of `seq` within `range`. It follows the
/// clips and tracks that are on into nested sequences, which count whole and once: which part of one
/// shows depends on its clip's speed and trims. While a track is soloed, every submix still counts.
pub(crate) fn warnings(project: &Project, seq: ItemId, settings: &ExportSettings, range: TimeRange) -> Vec<String> {
    let mut uses: BTreeMap<&str, usize> = BTreeMap::new();
    // a sequence's picture or its sound; for a multi-camera clip's picture, the one track it shows
    let mut todo: Vec<(ItemId, bool, Option<TrackId>, Option<TimeRange>)> = Vec::new();
    if !settings.format.is_audio_only() {
        todo.push((seq, true, None, Some(range)));
    }
    if settings.format.is_audio_only() || settings.has_audio() {
        todo.push((seq, false, None, Some(range)));
    }
    let mut seen: HashSet<_> = todo.iter().map(|(id, video, only, _)| (*id, *video, *only)).collect();
    while let Some((id, video, only, within)) = todo.pop() {
        let Some(q) = project.sequence(id) else { continue };
        let solo = q.audio_tracks.iter().chain(&q.submix_tracks).any(|t| t.solo);
        let on = |t: &&Track| match (video, only) {
            (true, Some(only)) => t.id == only,
            (true, None) => t.enabled,
            (false, _) => !t.muted && (!solo || t.solo || t.mixer.solo_safe),
        };
        let mut lists: Vec<&[EffectInstance]> = Vec::new();
        if !video {
            lists.push(&q.master_effects);
            lists.extend(q.submix_tracks.iter().filter(|t| !t.muted).map(|t| t.effects.as_slice()));
        }
        for t in if video { &q.video_tracks } else { &q.audio_tracks }.iter().filter(on) {
            lists.push(&t.effects);
            for it in t.items.iter().filter(|i| i.enabled && within.is_none_or(|r| shows(t, i, r))) {
                lists.push(&it.effects);
                let Some(nested) = project.sequence(it.item) else { continue };
                let camera = it.multicam_angle(nested).filter(|_| video).and_then(|a| nested.cameras().cameras.get(a)?.video_track);
                if seen.insert((it.item, video, camera)) {
                    todo.push((it.item, video, camera, None));
                }
            }
        }
        for e in lists.into_iter().flatten().filter(|e| missing(e)) {
            *uses.entry(e.effect.as_str()).or_default() += 1;
        }
    }
    uses.into_iter().map(|(effect, n)| format!("exported without the effect {effect}, which this FilmCraft doesn't have (used {n}×)")).collect()
}

/// Whether `item` of `track` is part of `range`, itself or through a transition, which goes on
/// drawing a clip past its end.
fn shows(track: &Track, item: &TrackItem, range: TimeRange) -> bool {
    let through = |x: &filmcraft_project::Transition| (x.from == Some(item.id) || x.to == Some(item.id)) && x.range().overlaps(&range);
    item.range().overlaps(&range) || track.transitions.iter().any(through)
}
