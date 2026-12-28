//! Effects an export leaves out because this build doesn't have them: they came from a plug-in that
//! isn't here, or a newer version made the project. They stay in the project and do nothing, so the
//! export says so instead of passing the result off as complete.

use std::collections::{BTreeMap, HashSet};

use filmcraft_project::{EffectInstance, ItemId, Project, Track, TrackItem};
use filmcraft_render::{mixer, remix};
use filmcraft_time::TimeRange;

use super::format::ExportSettings;
use super::sound_span;

/// Whether `e` is on but can't run here. The remix state has no definition either, but plays.
fn missing(e: &EffectInstance) -> bool {
    let bypassed = || e.param("bypass").and_then(|p| p.value.as_bool()).unwrap_or(false);
    e.enabled && e.def().is_none() && e.effect != remix::EFFECT && !bypassed()
}

/// What an export uses of a sequence.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    /// The tracks that are on, or for a multi-camera clip the one track (by index) it shows.
    Picture(Option<usize>),
    /// The tracks that are heard, for the camera a multi-camera clip selects.
    Sound(Option<usize>),
}

/// One warning per missing effect in what `settings` exports of `seq` within `range`. It follows
/// the clips and tracks the render uses into nested sequences, which count whole and once: which
/// part of one shows depends on its clip's speed and trims.
pub(crate) fn warnings(project: &Project, seq: ItemId, settings: &ExportSettings, range: TimeRange) -> Vec<String> {
    let Some(outer) = project.sequence(seq) else { return Vec::new() };
    let mut todo = Vec::new();
    if settings.format.is_audio_only() {
        todo.push((seq, Part::Sound(None), Some(range)));
    } else {
        // the first frame starts where the frame around the range's start does
        let o = &outer.settings;
        let range = sound_span(settings.resolve(o.width, o.height, o.frame_rate, o.sample_rate).rate, range);
        todo.push((seq, Part::Picture(None), Some(range)));
        if settings.has_audio() {
            todo.push((seq, Part::Sound(None), Some(range)));
        }
    }
    let mut seen: HashSet<_> = todo.iter().map(|(id, part, _)| (*id, *part)).collect();
    let mut lists: Vec<&[EffectInstance]> = Vec::new();
    while let Some((id, part, within)) = todo.pop() {
        let Some(q) = project.sequence(id) else { continue };
        let tracks: Vec<&Track> = match part {
            Part::Picture(Some(only)) => q.video_tracks.get(only).into_iter().collect(),
            Part::Picture(None) => q.video_tracks.iter().filter(|t| t.enabled).collect(),
            Part::Sound(camera) => {
                let heard = if q.multicam.is_some() { mixer::heard_tracks(&q.with_angle_audio(camera)) } else { mixer::heard_tracks(q) };
                lists.push(&q.master_effects);
                q.audio_tracks.iter().chain(&q.submix_tracks).filter(|t| heard.contains(&t.id)).collect()
            }
        };
        let sound = matches!(part, Part::Sound(_));
        for t in tracks {
            lists.push(&t.effects);
            for it in t.items.iter().filter(|i| i.enabled && within.is_none_or(|r| shows(t, i, r))) {
                if sound && it.essential.as_ref().is_some_and(|e| e.mute) {
                    continue;
                }
                lists.push(&it.effects);
                let Some(nested) = project.sequence(it.item) else { continue };
                let camera = it.multicam_angle(nested);
                let part = match (sound, camera) {
                    (true, _) => Part::Sound(camera),
                    (false, None) => Part::Picture(None),
                    (false, Some(camera)) => match nested.angle_video_track_index(camera) {
                        Some(track) => Part::Picture(Some(track)),
                        // a camera with sound only shows nothing
                        None => continue,
                    },
                };
                if seen.insert((it.item, part)) {
                    todo.push((it.item, part, None));
                }
            }
        }
    }
    // once per place in the project: two cameras can share a track
    let mut counted: HashSet<*const EffectInstance> = HashSet::new();
    let mut uses: BTreeMap<&str, usize> = BTreeMap::new();
    for e in lists.into_iter().flatten().filter(|e| missing(e)) {
        if counted.insert(std::ptr::from_ref(e)) {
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
