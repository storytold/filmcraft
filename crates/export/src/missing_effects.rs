//! Effects an export leaves out because this build doesn't have them: they came from a plug-in that
//! isn't here, or a newer version made the project. They stay in the project and do nothing, so the
//! export says so instead of passing the result off as complete.

use std::collections::{BTreeMap, HashSet};

use filmcraft_project::mixer::MAX_INSERTS;
use filmcraft_project::{EffectInstance, ItemId, Project, Track, TrackItem};
use filmcraft_render::{mixer, remix};
use filmcraft_time::{FrameRate, TimeRange};

use super::format::ExportSettings;
use super::{frame_span, sound_span};

/// Whether `e` is on but can't run here. The remix state has no definition either, but plays.
fn missing(e: &EffectInstance) -> bool {
    let bypassed = || e.param("bypass").and_then(|p| p.value.as_bool()).unwrap_or(false);
    e.enabled && e.def().is_none() && e.effect != remix::EFFECT && !bypassed()
}

/// When an export uses a sequence.
#[derive(Clone, Copy)]
enum When {
    /// At any time: a nested sequence.
    Any,
    /// At the output frames `.1 .. .2`: a picture.
    Frames(FrameRate, i64, i64),
    /// During the range: sound.
    During(TimeRange),
}

impl When {
    fn meets(self, span: TimeRange) -> bool {
        match self {
            When::Any => true,
            When::During(range) => span.overlaps(&range),
            When::Frames(rate, f0, f1) => {
                let f = rate.frame_at(span.start);
                let first = if rate.tick_of(f) < span.start { f + 1 } else { f }.max(f0);
                first < f1 && rate.tick_of(first) < span.end()
            }
        }
    }
}

/// What an export uses of a sequence.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    /// The tracks that are on, or for a multi-camera clip the one track (by index) it shows.
    Picture(Option<usize>),
    /// The tracks that are heard.
    Sound,
    /// The same of a nested sequence, for the camera a multi-camera clip selects.
    NestedSound(Option<usize>),
}

/// One warning per missing effect in what `settings` exports of `seq` within `range`. It follows
/// the clips and tracks the render uses into nested sequences, which count whole and once: which
/// part of one shows depends on its clip's speed and trims.
pub(crate) fn warnings(project: &Project, seq: ItemId, settings: &ExportSettings, range: TimeRange) -> Vec<String> {
    let Some(outer) = project.sequence(seq) else { return Vec::new() };
    let mut todo = Vec::new();
    if settings.format.is_audio_only() {
        todo.push((seq, Part::Sound, When::During(range)));
    } else {
        let o = &outer.settings;
        let rate = settings.resolve(o.width, o.height, o.frame_rate, o.sample_rate).rate;
        let (f0, f1) = frame_span(rate, range);
        todo.push((seq, Part::Picture(None), When::Frames(rate, f0, f1)));
        if settings.has_audio() {
            todo.push((seq, Part::Sound, When::During(sound_span(rate, range))));
        }
    }
    let mut seen: HashSet<_> = todo.iter().map(|(id, part, _)| (*id, *part)).collect();
    let mut lists: Vec<&[EffectInstance]> = Vec::new();
    while let Some((id, part, when)) = todo.pop() {
        let Some(q) = project.sequence(id) else { continue };
        let tracks: Vec<&Track> = match part {
            Part::Picture(Some(only)) => q.video_tracks.get(only).into_iter().collect(),
            Part::Picture(None) => q.video_tracks.iter().filter(|t| t.enabled).collect(),
            Part::Sound | Part::NestedSound(_) => {
                let heard = match part {
                    Part::NestedSound(camera) if q.multicam.is_some() => mixer::heard_tracks(&q.with_angle_audio(camera)),
                    _ => mixer::heard_tracks(q),
                };
                lists.push(inserts(&q.master_effects));
                q.audio_tracks.iter().chain(&q.submix_tracks).filter(|t| heard.contains(&t.id)).collect()
            }
        };
        let sound = !matches!(part, Part::Picture(_));
        for t in tracks {
            lists.push(if sound { inserts(&t.effects) } else { &t.effects });
            for it in t.items.iter().filter(|i| i.enabled && shows(t, i, when)) {
                if sound && it.essential.as_ref().is_some_and(|e| e.mute) {
                    continue;
                }
                lists.push(&it.effects);
                let Some(nested) = project.sequence(it.item) else { continue };
                let camera = it.multicam_angle(nested);
                let part = match (sound, camera) {
                    (true, _) => Part::NestedSound(camera),
                    (false, None) => Part::Picture(None),
                    (false, Some(camera)) => match nested.angle_video_track_index(camera) {
                        Some(track) => Part::Picture(Some(track)),
                        // a camera with sound only shows nothing
                        None => continue,
                    },
                };
                if seen.insert((it.item, part)) {
                    todo.push((it.item, part, When::Any));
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

/// The inserts of an audio track the mixer runs.
fn inserts(effects: &[EffectInstance]) -> &[EffectInstance] {
    &effects[..effects.len().min(MAX_INSERTS)]
}

/// Whether `item` of `track` is used at `when`, itself or through a transition, which goes on
/// drawing a clip past its end.
fn shows(track: &Track, item: &TrackItem, when: When) -> bool {
    let through = |x: &filmcraft_project::Transition| (x.from == Some(item.id) || x.to == Some(item.id)) && when.meets(x.range());
    when.meets(item.range()) || track.transitions.iter().any(through)
}
