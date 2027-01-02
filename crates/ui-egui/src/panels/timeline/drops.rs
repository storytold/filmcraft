//! What the Timeline does with a hovering and a released drop: the preview rule per payload
//! type, the command a release runs, and the empty state's drop target.

use std::any::Any;
use std::sync::{Arc, OnceLock};

use craft::behavior::DropOperation;
use craft::timeline::ui::{DropBand, DropHover, DropPreview, TimelineDrop};
use craft::timeline::{TrackId as LaneId, TrackKind as LaneKind};
use craft::ui::runtime::drag::{DropMark, DropTarget, OsFiles};
use egui::{Pos2, Rect};
use filmcraft_project::{ClipId, ItemId, Sequence, TrackId, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::drag::DragPayload;
use crate::panels::source_drag::SourceDrag;

pub(crate) mod numbered;

/// Where a drop is, as the hover and the release both report it.
#[derive(Clone)]
pub(crate) struct Spot {
    track: Option<LaneId>,
    new_track: Option<LaneKind>,
    at: Tick,
    /// Cmd (Ctrl off macOS) is held: the drop inserts.
    cmd: bool,
}

impl Spot {
    fn of_hover<P>(hover: &DropHover<'_, P>) -> Self {
        Spot { track: hover.track, new_track: hover.new_track, at: hover.at, cmd: hover.mods.cmd }
    }

    fn of_drop<P>(drop: &TimelineDrop<P>) -> Self {
        Spot { track: drop.track, new_track: drop.new_track, at: drop.at, cmd: drop.mods.cmd }
    }
}

fn kind_of(kind: LaneKind) -> Option<TrackKind> {
    match kind {
        LaneKind::Video => Some(TrackKind::Video),
        LaneKind::Audio => Some(TrackKind::Audio),
        _ => None,
    }
}

fn lane_kind(kind: TrackKind) -> LaneKind {
    match kind {
        TrackKind::Video => LaneKind::Video,
        TrackKind::Audio => LaneKind::Audio,
    }
}

fn lane_id(id: TrackId) -> LaneId {
    LaneId(id.0)
}

/// Where a dropped item lands: on a row, or on a new track below the rows.
enum Dest {
    Row { kind: TrackKind, index: usize, id: u64 },
    New(TrackKind),
}

/// The destination of `item` at `spot`, refusing a row or a new track of a kind the item (or the
/// source selection) does not carry.
fn destination(app: &FilmcraftApp, seq: &Sequence, spot: &Spot, item: ItemId, source: Option<SourceDrag>) -> Option<Dest> {
    let carries = |kind: TrackKind| {
        source.is_none_or(|s| match kind {
            TrackKind::Video => s.video,
            TrackKind::Audio => s.audio,
        })
    };
    if let Some(id) = spot.track {
        let track = seq.track(TrackId(id.0))?;
        if !carries(track.kind) {
            return None;
        }
        let index = seq.tracks(track.kind).iter().position(|t| t.id == track.id)?;
        return Some(Dest::Row { kind: track.kind, index, id: track.id.0 });
    }
    let kind = kind_of(spot.new_track?)?;
    let has = app.session.project.item(item).is_some_and(|i| if kind == TrackKind::Video { i.has_video() } else { i.has_audio() });
    (has && carries(kind)).then_some(Dest::New(kind))
}

/// Which kinds of stream a drop of `item` has to place, as `(video, audio)`. A sequence dropped as its
/// clips (the nest toggle off) has the kinds it has clips of.
fn carried(app: &FilmcraftApp, seq: &Sequence, item: ItemId, source: Option<SourceDrag>) -> (bool, bool) {
    let (_, range) = spans(app, seq, item, source);
    let (video, audio) = app.session.placement_lanes(item, range, source.is_none_or(|s| s.video), source.is_none_or(|s| s.audio));
    (video > 0, audio > 0)
}

/// Which kinds of stream a drop on `dest` of an item that has these ([`carried`]) may place (#4916):
/// the kind of the row it is dropped on always, and the other kind only while one of its tracks
/// carries the source patch (the A1 / V1 button is on). A sequence with no track of the other kind
/// has no patch to turn off, and an item with no stream of the row's kind keeps both, so the drop
/// never places nothing.
fn streams(app: &FilmcraftApp, seq: &Sequence, dest: &Dest, (has_video, has_audio): (bool, bool)) -> (bool, bool) {
    let tg = app.session.targeting();
    let video_patched = tg.video_dest.is_some() || seq.video_tracks.is_empty();
    let audio_patched = tg.audio_dest.is_some() || seq.audio_tracks.is_empty();
    match dest {
        Dest::Row { kind: TrackKind::Video, .. } | Dest::New(TrackKind::Video) if has_video => (true, audio_patched),
        Dest::Row { kind: TrackKind::Audio, .. } | Dest::New(TrackKind::Audio) if has_audio => (video_patched, true),
        _ => (true, true),
    }
}

/// The items of a drop on `dest` that have something to place, each with the kinds of stream it may
/// place ([`streams`]): an item with nothing to place is left out, the rest go on.
fn kept(app: &FilmcraftApp, seq: &Sequence, dest: &Dest, items: &[ItemId], source: Option<SourceDrag>) -> Vec<(ItemId, bool, bool)> {
    items
        .iter()
        .filter_map(|&item| {
            let (has_video, has_audio) = carried(app, seq, item, source);
            let (with_video, with_audio) = streams(app, seq, dest, (has_video, has_audio));
            ((with_video && has_video) || (with_audio && has_audio)).then_some((item, with_video, with_audio))
        })
        .collect()
}

/// The `(video, audio)` destination track ids of a drop on the row `index` of `kind`: the other kind
/// goes on the track of the same number, else the first.
fn pair(seq: &Sequence, kind: TrackKind, index: usize, id: u64) -> (Value, Value) {
    match kind {
        TrackKind::Video => (json!(id), json!(seq.audio_tracks.get(index).or(seq.audio_tracks.first()).map(|t| t.id.0))),
        TrackKind::Audio => (json!(seq.video_tracks.get(index).or(seq.video_tracks.first()).map(|t| t.id.0)), json!(id)),
    }
}

/// #1887: the rows a Project drop fills, as bands named `dropPreview.<V or A><n>`: the picture from
/// the video destination up, the sound from the audio destination down. Of several dropped items or
/// files, the `file`th (counted from 0) names its bands `dropPreview.<V or A><n>.<file + 1>`, so no two
/// bands share an automation key.
fn bands(seq: &Sequence, dest: &Dest, (vlanes, alanes): (usize, usize), range: TimeRange, cmd: bool, file: usize) -> Vec<DropBand> {
    let part = |letter: char, number: usize| {
        if file == 0 { format!("dropPreview.{letter}{number}") } else { format!("dropPreview.{letter}{number}.{}", file.saturating_add(1)) }
    };
    // first track index of each kind, `None` = a new track the drop adds
    let (video_first, audio_first) = match dest {
        Dest::Row { kind: TrackKind::Video, index, .. } => (Some(*index), Some(if *index < seq.audio_tracks.len() { *index } else { 0 })),
        Dest::Row { kind: TrackKind::Audio, index, .. } => (Some(if *index < seq.video_tracks.len() { *index } else { 0 }), Some(*index)),
        Dest::New(TrackKind::Video) => (None, (seq.video_tracks.len() < seq.audio_tracks.len()).then_some(seq.video_tracks.len())),
        Dest::New(TrackKind::Audio) => ((seq.audio_tracks.len() < seq.video_tracks.len()).then_some(seq.audio_tracks.len()), None),
    };
    let mut bands = Vec::new();
    for (kind, first, lanes, letter) in [(TrackKind::Video, video_first, vlanes, 'V'), (TrackKind::Audio, audio_first, alanes, 'A')] {
        for lane in 0..lanes {
            let band = match first {
                Some(i) => {
                    let at = i.saturating_add(lane);
                    seq.tracks(kind).get(at).map(|t| DropBand::new(range, part(letter, at.saturating_add(1))).track(lane_id(t.id)))
                }
                None => (lane == 0).then(|| DropBand::new(range, part(letter, seq.tracks(kind).len().saturating_add(1))).new_track(lane_kind(kind))),
            };
            if let Some(band) = band {
                bands.push(if bands.is_empty() && cmd { band.tag(tl!("Insert").to_string()) } else { band });
            }
        }
    }
    bands
}

/// The bands a clip move past the outer row shows, one per moved clip named `newTrackPreview.<clip>`, each over the
/// track of its kind the move adds.
pub(crate) fn move_bands(ghosts: &[(ClipId, TrackKind, Tick, Tick)]) -> Vec<DropBand> {
    ghosts
        .iter()
        .map(|(clip, kind, start, duration)| {
            DropBand::new(TimeRange::new(*start, *duration), format!("newTrackPreview.{}", clip.0)).new_track(lane_kind(*kind))
        })
        .collect()
}

/// The duration the item takes as a drop, and the source range placement counts lanes over. A
/// Project clip goes in from its In mark to its Out mark, as `timeline.place` takes it; an empty
/// sequence has no length ([`landed`] gives it its one frame).
fn spans(app: &FilmcraftApp, seq: &Sequence, item: ItemId, source: Option<SourceDrag>) -> (Tick, TimeRange) {
    let rate = seq.settings.frame_rate;
    let still = app.session.prefs.timeline.still_duration(rate);
    if let Some(source) = source {
        return (source.range.duration, source.range);
    }
    let media = app.session.project.item(item).and_then(|i| i.as_media());
    let is_still = media.is_some_and(|m| m.info.kind == filmcraft_media::MediaKind::Still);
    let full = app.session.project.item(item).map(|i| i.duration()).filter(|d| !is_still && (d.0 > 0 || media.is_none())).unwrap_or(still);
    let start = media.and_then(|m| m.mark_in).unwrap_or(Tick::ZERO);
    let end = media.and_then(|m| filmcraft_project::marked_end(m.mark_out, m.frame_rate())).unwrap_or(full);
    let range = TimeRange::from_bounds(start, end.max(start));
    (range.duration, range)
}

/// Where `timeline.place` puts a clip of `dur` dropped at `at`: its start and its end each snap to
/// the frame grid, and it fills at least one frame.
fn landed(rate: FrameRate, at: Tick, dur: Tick) -> TimeRange {
    let start = rate.snap_nearest(at);
    TimeRange::from_bounds(start, rate.snap_nearest(at + dur).max(start + rate.frame_duration()))
}

/// Previews every track each dropped item fills, laid out end to end as [`place_items`] places them.
fn items_preview(app: &FilmcraftApp, seq: &Sequence, spot: &Spot, items: &[ItemId], source: Option<SourceDrag>) -> Option<DropPreview> {
    let dest = destination(app, seq, spot, *items.first()?, source)?;
    let rate = seq.settings.frame_rate;
    let mut cursor = spot.at;
    let mut all_bands = Vec::new();
    for (n, (item, video, audio)) in kept(app, seq, &dest, items, source).into_iter().enumerate() {
        let (dur, range) = spans(app, seq, item, source);
        let (video, audio) = (video && source.is_none_or(|s| s.video), audio && source.is_none_or(|s| s.audio));
        let lanes = app.session.placement_lanes(item, range, video, audio);
        // the next item starts where the previous clip ended: a sequence dropped as its clips may end
        // before its own end, when what runs longest is left out, and between two frames
        let clips = app.session.placed_clips_duration(item, range, video, audio);
        let whole = landed(rate, cursor, dur);
        let range = clips.map_or(whole, |clips| landed(rate, cursor, clips.min(dur)));
        cursor = clips.map_or(whole.end(), |clips| whole.start + clips.min(whole.duration));
        // one Insert tag for the whole drop
        all_bands.extend(bands(seq, &dest, lanes, range, spot.cmd && all_bands.is_empty(), n));
    }
    (!all_bands.is_empty()).then_some(DropPreview::Bands(all_bands))
}

/// The video track under the drop, for a template.
fn video_row<'s>(seq: &'s Sequence, spot: &Spot) -> Option<&'s filmcraft_project::Track> {
    seq.track(TrackId(spot.track?.0)).filter(|t| t.kind == TrackKind::Video)
}

fn template_preview(app: &FilmcraftApp, seq: &Sequence, spot: &Spot) -> Option<DropPreview> {
    // A rule has no time axis, so the outline covers the default still duration
    let span = TimeRange::new(spot.at, app.session.prefs.timeline.still_duration(seq.settings.frame_rate));
    Some(match video_row(seq, spot) {
        Some(track) => DropPreview::outline(lane_id(track.id), span),
        None => DropPreview::placeholder(None, spot.at, tl!("Graphics template").to_string()),
    })
}

/// The clip under a drop on a track.
struct Landing {
    clip: ClipId,
    start: Tick,
    end: Tick,
    track: LaneId,
    kind: TrackKind,
    locked: bool,
}

fn landing(seq: &Sequence, spot: &Spot, transition: Option<TrackKind>) -> Option<Landing> {
    let track = seq.track(TrackId(spot.track?.0))?;
    // Snapping can put a fade drop exactly on the exclusive end. Prefer the incoming clip at a shared cut.
    let it = track.items.iter().find(|i| i.start <= spot.at && spot.at < i.end()).or_else(|| {
        if transition == Some(TrackKind::Audio) && track.kind == TrackKind::Audio { track.items.iter().find(|i| i.end() == spot.at) } else { None }
    })?;
    Some(Landing { clip: it.id, start: it.start, end: it.end(), track: lane_id(track.id), kind: track.kind, locked: track.locked })
}

fn transition_kind(effect: &str) -> Option<TrackKind> {
    filmcraft_project::find_effect(effect).and_then(|d| match d.kind {
        filmcraft_project::EffectKind::VideoTransition => Some(TrackKind::Video),
        filmcraft_project::EffectKind::AudioTransition => Some(TrackKind::Audio),
        _ => None,
    })
}

/// A transition dropped over a clip's edge: the command parameters and what the preview shows.
struct TransitionPlan {
    command: &'static str,
    params: Value,
    range: TimeRange,
    cut: Tick,
    label: String,
}

/// Snaps the drop to the cut: Start at Cut, Center at Cut or End at Cut, by where the drop is
/// relative to it (beyond half the transition's span). `None` on a wrong-kind or locked track.
fn transition_plan(app: &FilmcraftApp, seq: &Sequence, effect: &str, l: &Landing, at: Tick) -> Option<TransitionPlan> {
    let kind = transition_kind(effect)?;
    if kind != l.kind || l.locked {
        return None;
    }
    // Hit-test the existing span before inferring the nearest edge. A custom
    // transition can extend past the middle of a short clip.
    let track = seq.track(TrackId(l.track.0))?;
    // Picture-only multicam cuts can split the audio under a single fade.
    // The fade still names only its first or last piece.
    // Hit-test a snapped out point inside the clip so replacing a fade preserves its span.
    let at = at.min(l.end - Tick(1));
    let mut hits = track.transitions.iter().filter(|tr| {
        tr.range().contains(at) && (tr.from == Some(l.clip) || tr.to == Some(l.clip) || track.multicam_fade_span(tr).is_some_and(|span| span.contains(at)))
    });
    if let Some(tr) = hits.next() {
        if hits.next().is_some() {
            return None;
        }
        let (_, cut, _) = filmcraft_edit::transitions::bounds(track, tr)?;
        let alignment = filmcraft_edit::transitions::alignment(tr, cut, seq.settings.frame_rate.frame_duration());
        return Some(TransitionPlan {
            command: "sequence.setTransition",
            params: json!({"transition":tr.id.0,"effect":effect}),
            range: tr.range(),
            cut,
            label: crate::i18n::I18N.t(crate::i18n::lang(), alignment.label()).to_string(),
        });
    }
    let edge = if at - l.start < l.end - at { "in" } else { "out" };
    let mut params = json!({"effect": effect, "clip": l.clip.0, "edge": edge});
    let (_, tr) = filmcraft_engine::commands::preview_transition(&app.session, &params, kind).ok()?;
    let cut = if edge == "in" { l.start } else { l.end };
    let half = tr.duration.mul_ratio(1, 2);
    let align = if at < cut - half {
        filmcraft_edit::transitions::Alignment::End
    } else if at > cut + half {
        filmcraft_edit::transitions::Alignment::Start
    } else {
        filmcraft_edit::transitions::Alignment::Center
    };
    params["align"] = json!(align.id());
    let (_, tr) = filmcraft_engine::commands::preview_transition(&app.session, &params, kind).ok()?;
    let label = crate::i18n::I18N
        .t(crate::i18n::lang(), filmcraft_edit::transitions::alignment(&tr, cut, seq.settings.frame_rate.frame_duration()).label())
        .to_string();
    Some(TransitionPlan { command: "effects.apply", params, range: TimeRange::new(tr.start, tr.duration), cut, label })
}

fn effect_preview(app: &FilmcraftApp, seq: &Sequence, spot: &Spot, effect: &str) -> Option<DropPreview> {
    let kind = transition_kind(effect);
    let l = landing(seq, spot, kind)?;
    if kind.is_some() {
        let plan = transition_plan(app, seq, effect, &l, spot.at)?;
        return Some(DropPreview::span(l.track, plan.range, plan.cut, plan.label));
    }
    Some(DropPreview::outline(l.track, TimeRange::new(l.start, l.end - l.start)))
}

/// The preview rule of the items, sources, templates, effects and Media Browser files dragged over
/// the Timeline; bins are refused.
pub(crate) fn rule(app: &FilmcraftApp) -> impl Fn(&DropHover<'_, DragPayload>) -> Option<DropPreview> + '_ {
    move |hover| {
        let seq = app.session.active_sequence()?;
        let spot = Spot::of_hover(hover);
        match hover.payload {
            DragPayload::Item(items) => items_preview(app, seq, &spot, items, None),
            DragPayload::Source(source) => items_preview(app, seq, &spot, &[source.item], Some(*source)),
            DragPayload::Template(_) => template_preview(app, seq, &spot),
            DragPayload::Effect(effect) => effect_preview(app, seq, &spot, effect),
            DragPayload::Files(paths) if !paths.is_empty() => {
                let paths: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
                Some(files_preview(app, seq, &spot, &paths, true))
            }
            _ => None,
        }
    }
}

/// The length of the movie a dragged numbered still would import as (Settings ▸ Media ▸ Import
/// image sequences), found on a background thread.
pub(crate) struct SequenceProbe {
    path: String,
    /// Unset while the thread runs; `None`: the file imports as a single still.
    length: Arc<OnceLock<Option<Tick>>>,
}

impl SequenceProbe {
    fn start(app: &FilmcraftApp, path: String) -> Self {
        let length = Arc::new(OnceLock::new());
        let (services, slot, first) = (app.session.services.clone(), length.clone(), path.clone());
        let rate = filmcraft_engine::settings::timebase_rate(&app.session.prefs.media.indeterminate_timebase);
        let find = move || {
            let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                filmcraft_engine::media_pool::image_sequence_frames(&first, &*services).ok().filter(|f| f.len() > 1)?;
                filmcraft_engine::media_pool::open_image_sequence(&first, &*services, rate, &first).ok().map(|src| src.info().duration)
            }));
            let _ = slot.set(found.ok().flatten());
        };
        if cfg!(target_arch = "wasm32") {
            find();
        } else if std::thread::Builder::new().name("filmcraft-drop-sequence".into()).spawn(find).is_err() {
            let _ = length.set(None);
        }
        SequenceProbe { path, length }
    }
}

/// The one file a drag would import by itself, which `file.import` may take for an image sequence:
/// the only OS file, or the only Media Browser file not yet in the project.
fn lone_import(app: &FilmcraftApp, os_paths: &[String], browser_paths: &[String]) -> Option<String> {
    let mut fresh: Vec<&String> = os_paths.iter().collect();
    fresh.extend(browser_paths.iter().filter(|p| filmcraft_engine::media_browser::item_for_path(&app.session, p).is_none()));
    match fresh.as_slice() {
        [one] => Some((*one).clone()),
        _ => None,
    }
}

/// Start non-blocking probes for the files being dragged, so the Timeline drop preview knows their
/// video/audio streams and durations without stalling the UI thread.
pub(crate) fn pump_probes(app: &mut FilmcraftApp, ctx: &egui::Context) {
    // OS files are always imported anew, so those already in the project are probed too
    let os_paths: Vec<String> = if app.session.prefs.timeline.drop_import_to_timeline {
        ctx.input(|i| i.raw.hovered_files.iter().filter_map(|f| f.path.as_ref().map(|p| p.to_string_lossy().into_owned())).collect())
    } else {
        Vec::new()
    };
    // A cached probe may describe an older file at the path (re-rendered, or still being written
    // when last hovered): each file of a drag is probed afresh, once, as the drop imports it anew.
    // A probe still running from before the drag is waited out and its result dropped.
    app.tl.drag_probed.retain(|p| os_paths.contains(p));
    let mut pending = false;
    for path in &os_paths {
        if !app.tl.drag_probed.contains(path) {
            if !filmcraft_engine::media_browser::forget_probe(&mut app.session, path) {
                pending = true;
                continue;
            }
            app.tl.drag_probed.insert(path.clone());
        }
        if filmcraft_engine::media_browser::probe_background(&mut app.session, path).is_none() {
            pending = true;
        }
    }
    let browser_paths: Vec<String> = match craft::ui::runtime::drag::active::<DragPayload>(ctx).as_deref() {
        Some(DragPayload::Files(paths)) => paths.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
        _ => Vec::new(),
    };
    let lone = lone_import(app, &os_paths, &browser_paths)
        .filter(|p| app.session.prefs.media.import_image_sequences && filmcraft_media::sequence::Numbered::parse(p).is_some());
    // kept only while its file is dragged: the next drag sees the folder as it is then
    app.tl.sequence_probe = match (lone, app.tl.sequence_probe.take()) {
        (Some(path), Some(probe)) if probe.path == path => Some(probe),
        (Some(path), _) => Some(SequenceProbe::start(app, path)),
        (None, _) => None,
    };
    pending |= app.tl.sequence_probe.as_ref().is_some_and(|p| p.length.get().is_none());
    if pending {
        ctx.request_repaint_after(crate::panels::media_browser::PROBE_POLL);
    }
}

fn files_dest(seq: &Sequence, spot: &Spot) -> Option<Dest> {
    let track = spot.track.and_then(|id| seq.track(TrackId(id.0))).or_else(|| seq.video_tracks.first())?;
    let index = seq.tracks(track.kind).iter().position(|t| t.id == track.id)?;
    Some(Dest::Row { kind: track.kind, index, id: track.id.0 })
}

/// The `(video, audio)` lane counts and the duration of the file at `path` as a drop places it. With
/// `reuse_known` (a Media Browser drag) a file already in the project counts as its item does. Any
/// other is imported: it counts as the image sequence it starts, else by its probe, else by its
/// extension (a probe still running, or one that failed, as `timeline.place` imports such files
/// anyway).
fn file_lanes_and_duration(app: &FilmcraftApp, seq: &Sequence, path: &str, reuse_known: bool) -> Option<((usize, usize), Tick)> {
    if reuse_known && let Some(item) = filmcraft_engine::media_browser::item_for_path(&app.session, path) {
        let (dur, range) = spans(app, seq, item, None);
        let lanes = app.session.placement_lanes(item, range, true, true);
        return (lanes != (0, 0)).then_some((lanes, dur));
    }
    if let Some(probe) = app.tl.sequence_probe.as_ref().filter(|p| p.path == path)
        && let Some(&Some(length)) = probe.length.get()
    {
        return Some(((1, 0), length));
    }
    let still = app.session.prefs.timeline.still_duration(seq.settings.frame_rate);
    // an OS file's cached probe counts only once this drag has refreshed it
    if (reuse_known || app.tl.drag_probed.contains(path))
        && let Some(Some(info)) = app.session.browser.probes.get(path)
    {
        let vlanes = usize::from(info.video.is_some() || info.kind == filmcraft_media::MediaKind::Still);
        let alanes = info.audio_streams.len().min(filmcraft_media::MAX_AUDIO_STREAMS);
        if vlanes == 0 && alanes == 0 {
            return None;
        }
        let dur = if info.kind == filmcraft_media::MediaKind::Still || info.duration.0 <= 0 { still } else { info.duration };
        return Some(((vlanes, alanes), dur));
    }
    match filmcraft_engine::media_browser::kind_of(path) {
        Some("video") => Some(((1, 1), still)),
        Some("audio") => Some(((0, 1), still)),
        Some("image") => Some(((1, 0), still)),
        _ => None,
    }
}

/// Preview every video and audio track each hovered file will fill, sized to its probed duration
/// and laid out end to end as `timeline.place` places them; falls back to a placeholder for
/// folders or unrecognized files.
fn files_preview(app: &FilmcraftApp, seq: &Sequence, spot: &Spot, paths: &[String], reuse_known: bool) -> DropPreview {
    let Some(dest) = files_dest(seq, spot) else {
        return files_placeholder(seq, spot, paths.len());
    };
    let rate = seq.settings.frame_rate;
    let mut cursor = spot.at;
    let mut all_bands = Vec::new();
    for (file, path) in paths.iter().enumerate() {
        let Some((lanes, dur)) = file_lanes_and_duration(app, seq, path, reuse_known) else {
            continue;
        };
        // The next file starts where the previous clip ended. Files always overwrite, so no band is tagged Insert.
        let range = landed(rate, cursor, dur);
        cursor = range.end();
        all_bands.extend(bands(seq, &dest, lanes, range, false, file));
    }
    if all_bands.is_empty() { files_placeholder(seq, spot, paths.len()) } else { DropPreview::Bands(all_bands) }
}

/// A placeholder where `count` dropped files would start: on the hovered row, else the first
/// video track.
fn files_placeholder(seq: &Sequence, spot: &Spot, count: usize) -> DropPreview {
    let track = spot.track.or_else(|| seq.video_tracks.first().map(|t| lane_id(t.id)));
    let label = if count == 1 { tl!("1 file").to_string() } else { tlf!("{n} files", n = count) };
    DropPreview::placeholder(track, spot.at, label)
}

/// The paths of the OS files that have one; a handle-only file reaches the window intake instead.
fn paths_of(files: &OsFiles) -> Vec<String> {
    files.files.iter().filter_map(|f| f.path.as_ref()).map(|p| p.to_string_lossy().to_string()).collect()
}

/// The preview rule of OS files over the Timeline: previews every video and audio track they will
/// fill, only while dropping imports to the Timeline and at least one file has a path.
pub(crate) fn files_rule(app: &FilmcraftApp) -> impl Fn(&DropHover<'_, OsFiles>) -> Option<DropPreview> + '_ {
    move |hover| {
        if !app.session.prefs.timeline.drop_import_to_timeline {
            return None;
        }
        let paths = paths_of(hover.payload);
        if paths.is_empty() {
            return None;
        }
        let seq = app.session.active_sequence()?;
        Some(files_preview(app, seq, &Spot::of_hover(hover), &paths, false))
    }
}

/// Runs a released drop: places items, sources and OS files, applies templates and effects.
pub(crate) fn apply(app: &mut FilmcraftApp, ctx: &egui::Context, drop: &TimelineDrop<Arc<dyn Any + Send + Sync>>) {
    let spot = Spot::of_drop(drop);
    if let Some(payload) = drop.payload.downcast_ref::<DragPayload>() {
        match payload {
            DragPayload::Item(items) => place_items(app, ctx, &spot, items, None),
            DragPayload::Source(source) => place_items(app, ctx, &spot, &[source.item], Some(*source)),
            DragPayload::Template(template) => apply_template(app, &spot, template),
            DragPayload::Effect(effect) => apply_effect(app, &spot, effect),
            DragPayload::Files(paths) => place_browser_files(app, ctx, &spot, paths),
            DragPayload::Bin(_) => {}
        }
    } else if let Some(files) = drop.payload.downcast_ref::<OsFiles>() {
        place_files(app, ctx, &spot, files);
    }
}

fn fail(app: &mut FilmcraftApp, e: impl ToString) {
    app.ui.status = e.to_string();
}

/// Places the dropped items as one edit: several selected items go back to back.
fn place_items(app: &mut FilmcraftApp, ctx: &egui::Context, spot: &Spot, items: &[ItemId], source: Option<SourceDrag>) {
    let Some(first) = items.first() else { return };
    let params = {
        let Some(seq) = app.session.active_sequence() else { return };
        let Some(dest) = destination(app, seq, spot, *first, source) else { return };
        let (video, audio) = match dest {
            Dest::Row { kind, index, id } => pair(seq, kind, index, id),
            // the other stream goes on the track of the same number, or on a new one as well
            Dest::New(TrackKind::Video) => (json!("new"), seq.audio_tracks.get(seq.video_tracks.len()).map_or(json!("new"), |t| json!(t.id.0))),
            Dest::New(TrackKind::Audio) => (seq.video_tracks.get(seq.audio_tracks.len()).map_or(json!("new"), |t| json!(t.id.0)), json!("new")),
        };
        let mut params = json!({"track": video, "audioTrack": audio, "time": spot.at.0, "insert": spot.cmd});
        let kept = kept(app, seq, &dest, items, source);
        match kept[..] {
            [] => return,
            [(only, with_video, with_audio)] => {
                params["item"] = json!(only.0);
                if let Some(source) = source {
                    params["sourceIn"] = json!(source.range.start.0);
                    params["duration"] = json!(source.range.duration.0);
                    params["video"] = json!(source.video && with_video);
                    params["audio"] = json!(source.audio && with_audio);
                } else {
                    // a stream the patch leaves out is named off; the other keeps the engine's default
                    for (key, on) in [("video", with_video), ("audio", with_audio)] {
                        if !on {
                            params[key] = json!(false);
                        }
                    }
                }
            }
            // an entry names a stream off only where the patch leaves it out
            _ => {
                let entry = |&(item, video, audio): &(ItemId, bool, bool)| {
                    let mut e = json!({"item": item.0});
                    for (key, on) in [("video", video), ("audio", audio)] {
                        if !on {
                            e[key] = json!(false);
                        }
                    }
                    if video && audio { json!(item.0) } else { e }
                };
                params["items"] = json!(kept.iter().map(entry).collect::<Vec<_>>());
            }
        }
        params
    };
    finish_place(app, ctx, params);
}

fn finish_place(app: &mut FilmcraftApp, ctx: &egui::Context, params: Value) {
    if let Err(e) = crate::panels::clip_mismatch::execute(app, ctx, "timeline.place", params) {
        fail(app, e);
    }
}

fn apply_template(app: &mut FilmcraftApp, spot: &Spot, template: &str) {
    let mut params = json!({"template": template, "time": spot.at.0});
    if let Some(seq) = app.session.active_sequence()
        && let Some(track) = video_row(seq, spot)
        && let Some(index) = seq.video_tracks.iter().position(|t| t.id == track.id)
    {
        params["track"] = json!(index);
    }
    if let Err(e) = app.session.execute("graphics.template.apply", params) {
        fail(app, e);
    }
}

fn apply_effect(app: &mut FilmcraftApp, spot: &Spot, effect: &str) {
    let (clip, transition) = {
        let Some(seq) = app.session.active_sequence() else { return };
        let kind = transition_kind(effect);
        let Some(l) = landing(seq, spot, kind) else { return };
        let transition = if kind.is_some() {
            let Some(plan) = transition_plan(app, seq, effect, &l, spot.at) else { return };
            Some((plan.command, plan.params))
        } else {
            None
        };
        (l.clip, transition)
    };
    let result = if let Some(name) = effect.strip_prefix("preset:") {
        app.session.execute("presets.apply", json!({"preset": name, "clips": [clip.0]}))
    } else if let Some(name) = effect.strip_prefix(crate::drag::LUMETRI_PRESET_PREFIX) {
        app.session.execute("lumetri.applyPreset", json!({"name": name, "clips": [clip.0]}))
    } else if let Some((command, params)) = transition {
        app.session.execute(command, params)
    } else {
        app.session.execute("effects.apply", json!({"effect": effect, "clips": [clip.0]}))
    };
    match result {
        Ok(_) => {
            if let Err(e) = app.session.execute("timeline.select", json!({"clips": [clip.0]})) {
                fail(app, e);
            }
        }
        Err(e) => fail(app, e),
    }
}

/// Imports the dropped files that have a path and places the new items end to end from the drop
/// point, as one edit.
fn place_files(app: &mut FilmcraftApp, ctx: &egui::Context, spot: &Spot, files: &OsFiles) {
    let paths = paths_of(files);
    if paths.is_empty() {
        return;
    }
    if !numbered::defer(app, ctx, &paths, numbered::Destination::Timeline(spot.clone())) {
        let items = app.import_paths(ctx, paths);
        place_imported(app, ctx, spot, &items);
    }
}

/// Places Media Browser files: a file already in the project as its item, the others imported
/// first, so a drag imports only what is new (#1360).
fn place_browser_files(app: &mut FilmcraftApp, ctx: &egui::Context, spot: &Spot, paths: &[std::path::PathBuf]) {
    let paths: Vec<String> = paths.iter().map(|p| p.to_string_lossy().to_string()).collect();
    let items = browser_items(app, ctx, &paths);
    place_imported(app, ctx, spot, &items);
}

/// Media Browser files as items, in the order they were dragged: a file already in the project as
/// its item, the others imported first. A file that does not import is left out; an import its path
/// does not lead back to still goes in, after the rest.
fn browser_items(app: &mut FilmcraftApp, ctx: &egui::Context, paths: &[String]) -> Vec<ItemId> {
    let known = |app: &FilmcraftApp, path: &String| filmcraft_engine::media_browser::item_for_path(&app.session, path.as_str());
    let fresh: Vec<String> = paths.iter().filter(|p| known(app, p).is_none()).cloned().collect();
    let imported = if fresh.is_empty() { Vec::new() } else { app.import_paths(ctx, fresh) };
    let mut items: Vec<ItemId> = paths.iter().filter_map(|p| known(app, p)).collect();
    for item in imported {
        if !items.contains(&item) {
            items.push(item);
        }
    }
    items
}

/// Places `items` back to back from the drop, over the dropped-on row and its pair.
fn place_imported(app: &mut FilmcraftApp, ctx: &egui::Context, spot: &Spot, items: &[ItemId]) {
    if items.is_empty() {
        return;
    }
    let params = {
        let Some(seq) = app.session.active_sequence() else { return };
        let track = spot.track.and_then(|id| seq.track(TrackId(id.0))).or_else(|| seq.video_tracks.first());
        let Some(track) = track else { return };
        let Some(index) = seq.tracks(track.kind).iter().position(|t| t.id == track.id) else { return };
        let (video, audio) = pair(seq, track.kind, index, track.id.0);
        let ids: Vec<u64> = items.iter().map(|i| i.0).collect();
        json!({"items": ids, "track": video, "audioTrack": audio, "time": spot.at.0, "insert": false})
    };
    if let Err(e) = crate::panels::clip_mismatch::execute(app, ctx, "timeline.place", params) {
        fail(app, e);
    }
}

/// What a drop on the empty Timeline carries.
pub(crate) enum EmptyDrop {
    /// Project items: they make the sequence.
    Items(Vec<ItemId>),
    /// OS files still to import.
    Paths(Vec<String>),
    /// Media Browser files: those already in the project go in as their items, the others are imported.
    BrowserFiles(Vec<String>),
}

/// The empty Timeline's drop target over `rect`; `import` is the "drop imports to the timeline"
/// setting, which OS files need.
pub(crate) struct EmptyTarget {
    rect: Rect,
    import: bool,
}

/// The empty state's drop target.
pub(crate) fn empty_rule(rect: Rect, import: bool) -> EmptyTarget {
    EmptyTarget { rect, import }
}

impl DropTarget<DragPayload> for EmptyTarget {
    type Drop = EmptyDrop;

    fn accept(&self, payload: &DragPayload, _at: Pos2, _op: DropOperation) -> Option<EmptyDrop> {
        match payload {
            DragPayload::Item(items) if !items.is_empty() => Some(EmptyDrop::Items(items.clone())),
            DragPayload::Files(paths) if !paths.is_empty() => Some(EmptyDrop::BrowserFiles(paths.iter().map(|p| p.to_string_lossy().to_string()).collect())),
            _ => None,
        }
    }

    fn mark(&self, _drop: &EmptyDrop) -> DropMark {
        DropMark::Into(self.rect)
    }
}

impl DropTarget<OsFiles> for EmptyTarget {
    type Drop = EmptyDrop;

    fn accept(&self, payload: &OsFiles, _at: Pos2, _op: DropOperation) -> Option<EmptyDrop> {
        let paths = paths_of(payload);
        (self.import && !paths.is_empty()).then_some(EmptyDrop::Paths(paths))
    }

    fn mark(&self, _drop: &EmptyDrop) -> DropMark {
        DropMark::Into(self.rect)
    }
}

/// Makes the first sequence from a drop on the empty Timeline: project items in selection order in one
/// undo step; files are imported, the first makes the sequence and the rest follow it back to back.
pub(crate) fn empty_apply(app: &mut FilmcraftApp, ctx: &egui::Context, drop: EmptyDrop) {
    match drop {
        EmptyDrop::Items(items) => {
            let ids: Vec<u64> = items.iter().map(|i| i.0).collect();
            if let Err(e) = app.session.execute("file.newSequence", json!({"fromItems": ids})) {
                fail(app, e);
            }
        }
        EmptyDrop::Paths(paths) => {
            if !numbered::defer(app, ctx, &paths, numbered::Destination::EmptyTimeline) {
                let items = app.import_paths(ctx, paths);
                sequence_from(app, &items);
            }
        }
        EmptyDrop::BrowserFiles(paths) => {
            let items = browser_items(app, ctx, &paths);
            sequence_from(app, &items);
        }
    }
}

/// Makes a sequence from the first of `items` and places the rest back to back after it, each from
/// the end of what is placed so far: the length the placement gave a clip (a still's is the Still
/// Image Default Duration), not its media's.
fn sequence_from(app: &mut FilmcraftApp, items: &[ItemId]) {
    let Some((first, rest)) = items.split_first() else { return };
    if let Err(e) = app.session.execute("file.newSequence", json!({"fromItem": first.0})) {
        fail(app, e);
        return;
    }
    append_items(app, rest);
}

fn append_items(app: &mut FilmcraftApp, items: &[ItemId]) {
    let end = |app: &FilmcraftApp| app.session.active_sequence().map_or(Tick::ZERO, |q| q.duration());
    for item in items {
        let params = json!({"item": item.0, "time": end(app).0, "insert": false});
        if let Err(e) = app.session.execute("timeline.place", params) {
            fail(app, e);
        }
    }
}
