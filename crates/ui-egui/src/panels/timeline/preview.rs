//! The live gesture preview the model reads.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use craft::behavior::EditEvent;
use craft::timeline::ui::{LineOwner, TimelineEdit, ValueLineEdit};
use craft::timeline::{ClipEdge, ClipEdit, ClipId as FwClip, TrimKind};
use filmcraft_project::mixer::{FADER_MIN_DB, LANE_VOLUME};
use filmcraft_project::{ClipId, ItemId, Sequence, TrackId, TrackItem, TrackKind, TransitionId};
use filmcraft_time::Tick;
use serde_json::Value;

use crate::FilmcraftApp;
use crate::panels::mixer::{FADER_RANGE, FADER_SCALE, FLOOR_LABEL};
use crate::panels::timeline_volume::VolumesDrag;
use crate::panels::{slip_monitor, timeline_automation};

/// The previewed clips, transitions and lines of the gesture that runs.
#[derive(Clone, Default)]
pub struct Preview {
    clip: ClipGesture,
    line: Option<LineGesture>,
    /// The sequence the gestures run on.
    sequence: Option<ItemId>,
    /// What the last Rate Stretch showed, kept past the end of the gesture for its release: the dragged clip, and the
    /// selected clips it showed stretched with it, if any.
    stretched: Option<(ClipId, Option<Vec<ClipId>>)>,
}

/// What a running clip drag shows.
#[derive(Clone, Default)]
struct ClipGesture {
    running: bool,
    items: HashMap<ClipId, TrackItem>,
    spans: HashMap<ClipId, (Tick, Tick, Option<TrackId>)>,
    transitions: HashMap<TransitionId, (Tick, Tick, TrackId)>,
    /// The transitions the release drops, because the gesture moves their two clips apart.
    removed: HashSet<TransitionId>,
    /// The move copies: the carried transitions stay at home and their copies show as ghosts where they land.
    copy: bool,
    deltas: Vec<(ClipId, Tick)>,
    slip: Option<Arc<Value>>,
    tip: Option<String>,
    /// The clips of a move past the outer row, each as it would stand on the track it adds: kind, start, duration.
    new_tracks: Vec<(ClipId, TrackKind, Tick, Tick)>,
    /// A running Rate Stretch: its last update, the dragged clip, and the selected clips it shows stretched with it, if any.
    stretch: Option<(ClipEdit, ClipId, Option<Vec<ClipId>>)>,
}

/// What a running value-line drag shows: its tip. The drag runs its command live, so the line
/// itself needs no preview.
#[derive(Clone)]
struct LineGesture {
    tip: Option<String>,
}

/// The track `delta` rows from `tid` in `seq`, if there is one: the one copy read by the Move
/// preview and the Move commit. `delta` counts away from the video/audio divider, as the
/// track vectors are ordered.
pub(super) fn shift_track(seq: &Sequence, tid: TrackId, delta: i32) -> Option<TrackId> {
    if delta == 0 {
        return Some(tid);
    }
    for tracks in [&seq.video_tracks, &seq.audio_tracks] {
        if let Some(i) = tracks.iter().position(|t| t.id == tid) {
            let ni = (i as i32 + delta).clamp(0, tracks.len() as i32 - 1) as usize;
            return Some(tracks[ni].id);
        }
    }
    Some(tid)
}

/// The app's id of a framework clip id: both wrap the same number.
fn app_clip(c: FwClip) -> ClipId {
    ClipId(c.0)
}

fn engine_edge(edge: ClipEdge) -> filmcraft_edit::Edge {
    match edge {
        ClipEdge::In => filmcraft_edit::Edge::In,
        ClipEdge::Out => filmcraft_edit::Edge::Out,
    }
}

/// The selection a Rate Stretch drag of `clip` stretches: with Shift held and `clip` among several selected
/// clips (more than it and its linked partners). `None` stretches the clip alone.
pub(crate) fn stretch_group(app: &FilmcraftApp, clip: ClipId) -> Option<Vec<ClipId>> {
    let selection = &app.session.state.selection;
    if !app.shift_held || !selection.contains(&clip) {
        return None;
    }
    let own = filmcraft_engine::commands::with_links(&app.session, &[clip]);
    selection.iter().any(|c| !own.contains(c)).then(|| selection.clone())
}

impl Preview {
    /// Keeps the preview only while `sequence` (the active one) is the sequence it was made on: a switch to
    /// another sequence ends what the gesture showed, the Slip Monitor's frames and the tip included.
    pub(crate) fn keep_for(&mut self, sequence: Option<ItemId>) {
        if self.sequence != sequence {
            *self = Preview { sequence, ..Preview::default() };
        }
    }

    /// Whether the preview was made on `sequence`.
    pub(crate) fn is_of(&self, sequence: Option<ItemId>) -> bool {
        self.sequence == sequence
    }

    /// The preview after folding this frame's `edits` into it: an `Update` sets the preview of its
    /// gesture, a `Commit`, `Cancel` or one-step `Set` ends it. A pass without gesture edits
    /// leaves it as it was, except that a running Rate Stretch follows Shift. The caller assigns `app.tl.preview = app.tl.preview.next(app, &edits)`.
    pub(crate) fn next(&self, app: &FilmcraftApp, edits: &[TimelineEdit]) -> Preview {
        let mut next = self.clone();
        for edit in edits {
            match edit {
                TimelineEdit::Clip(event) => match event {
                    EditEvent::Update { value, .. } => next.clip = ClipGesture::of(app, value),
                    EditEvent::Commit { .. } => {
                        next.stretched = next.clip.stretch.take().map(|(_, clip, block)| (clip, block));
                        next.clip = ClipGesture::default();
                    }
                    EditEvent::Cancel { .. } | EditEvent::Set { .. } => (next.clip, next.stretched) = (ClipGesture::default(), None),
                    _ => {}
                },
                TimelineEdit::Line { owner, edit, .. } => match edit {
                    EditEvent::Update { value, .. } => next.line = Some(LineGesture::of(app, *owner, value)),
                    EditEvent::Commit { .. } | EditEvent::Cancel { .. } | EditEvent::Set { .. } => next.line = None,
                    _ => {}
                },
                // Transition drags are drawn by the framework's span part from its own proposal.
                _ => {}
            }
        }
        // Shift pressed or let go with the pointer still brings no `Update`: the Rate Stretch shows the selection, or the
        // clip alone, as the release will stretch it
        let updated = edits.iter().any(|edit| matches!(edit, TimelineEdit::Clip(EditEvent::Update { .. })));
        if !updated
            && let Some((edit, clip, block)) = next.clip.stretch.clone()
            && stretch_group(app, clip).is_some() != block.is_some()
        {
            next.clip = ClipGesture::of(app, &edit);
        }
        next
    }

    /// Whether a running Rate Stretch shows the selection stretched: `None` when none runs.
    pub(crate) fn stretch_block(&self) -> Option<bool> {
        self.clip.stretch.as_ref().map(|(_, _, block)| block.is_some())
    }

    /// The selected clips the release of a Rate Stretch drag of `clip` stretches with it: those the drag showed, even if the
    /// selection changed while the pointer rested. A drag that showed nothing takes the selection as it is.
    pub(crate) fn stretch_release(&self, app: &FilmcraftApp, clip: ClipId) -> Option<Vec<ClipId>> {
        let Some((_, block)) = self.stretched.as_ref().filter(|(shown, _)| *shown == clip) else { return stretch_group(app, clip) };
        let seq = app.session.active_sequence()?;
        block.as_ref().map(|block| block.iter().copied().filter(|c| seq.find_item(*c).is_some()).collect())
    }

    /// The clips of a running move past the outer row: each with the kind of track it adds, its start and duration.
    pub(crate) fn new_tracks(&self) -> &[(ClipId, TrackKind, Tick, Tick)] {
        &self.clip.new_tracks
    }

    /// The text `next` stored as the tip of the running gesture.
    pub(crate) fn tip(&self) -> Option<String> {
        self.clip.tip.clone().or_else(|| self.line.as_ref().and_then(|l| l.tip.clone()))
    }

    /// Lines affected by a gesture belong to that pass alone. The same id
    /// can have both a replacement item and a new span.
    pub(super) fn changed_clips(&self) -> impl Iterator<Item = ClipId> + '_ {
        self.clip.items.keys().chain(self.clip.spans.keys()).copied()
    }

    /// The previewed clip `clip`.
    pub(crate) fn item(&self, clip: ClipId) -> Option<&TrackItem> {
        self.clip.items.get(&clip)
    }

    /// The previewed start, duration and track of `clip`.
    pub(crate) fn span(&self, clip: ClipId) -> Option<(Tick, Tick, Option<TrackId>)> {
        self.clip.spans.get(&clip).copied()
    }

    /// Where the running move carries a transition: start, end and track.
    pub(crate) fn transition(&self, id: TransitionId) -> Option<(Tick, Tick, TrackId)> {
        self.clip.transitions.get(&id).copied()
    }

    /// Whether the running gesture's release drops transition `id`, so it is not drawn.
    pub(crate) fn removes(&self, id: TransitionId) -> bool {
        self.clip.removed.contains(&id)
    }

    /// Whether the running move copies, so a carried transition stays at home and its copy lands where
    /// [`transition`](Self::transition) says.
    pub(crate) fn copying(&self) -> bool {
        self.clip.copy
    }

    /// The engine slip preview of the running Slip gesture, `None` when none runs.
    pub fn slip(&self) -> Option<&Arc<Value>> {
        self.clip.slip.as_ref()
    }

    /// The running Trim, Stretch, Roll, Remix, Slip or Slide delta of `clip`.
    pub fn delta(&self, clip: ClipId) -> Option<Tick> {
        self.clip.deltas.iter().find(|(c, _)| *c == clip).map(|(_, d)| *d)
    }

    /// Whether a gesture runs.
    pub fn is_running(&self) -> bool {
        self.clip.running || self.line.is_some()
    }
}

impl LineGesture {
    fn of(app: &FilmcraftApp, owner: LineOwner, edit: &ValueLineEdit) -> Self {
        let position = match edit {
            ValueLineEdit::Level { position, .. } | ValueLineEdit::MoveKey { position, .. } | ValueLineEdit::AddKey { position, .. } => Some(*position),
            _ => None,
        };
        // several clips moved together each keep a level of their own: the tip reads what they all change by
        let change = |drag: &VolumesDrag, p: f32| {
            let db = drag.change(FADER_SCALE.value_at(&FADER_RANGE, f64::from(p)));
            tlf!("{db} dB", db = format!("{db:+.2}"))
        };
        LineGesture {
            tip: position.and_then(|p| match &app.volumes_drag {
                Some(drag) => Some(change(drag, p)),
                None => line_tip(app, owner, p),
            }),
        }
    }
}

/// The tip of a drag on `owner`'s line at `position`: the value there, in the line's own mapping. A clip's volume line
/// and a track's level lanes (volume, sends) read in dB with two decimals and the fader's floor label; a track's other
/// lanes read the lane's value with two decimals, as production's lane tip did.
fn line_tip(app: &FilmcraftApp, owner: LineOwner, position: f32) -> Option<String> {
    let level = |db: f64| {
        let db = if db <= FADER_MIN_DB { FLOOR_LABEL.to_owned() } else { format!("{db:+.2}") };
        tlf!("{db} dB", db)
    };
    match owner {
        LineOwner::Clip(_) => Some(level(FADER_SCALE.value_at(&FADER_RANGE, f64::from(position)))),
        LineOwner::Track(track) => {
            let tr = app.session.active_sequence()?.track(TrackId(track.0))?;
            let lane = app.ui.timeline.track_lanes.get(&track.0).cloned().unwrap_or_else(|| LANE_VOLUME.to_owned());
            let value = timeline_automation::denorm(tr, &lane, position);
            Some(if timeline_automation::on_fader(&lane) { level(value) } else { format!("{value:.2}") })
        }
        _ => None,
    }
}

impl ClipGesture {
    /// The preview of one `Update` of a clip drag.
    fn of(app: &FilmcraftApp, edit: &ClipEdit) -> Self {
        let mut g = ClipGesture { running: true, ..ClipGesture::default() };
        let Some(seq) = app.session.active_sequence() else { return g };
        match edit {
            // a drop past the last track shows the track it adds, in the panel's gesture bands
            ClipEdit::Move { clips, delta, new_track: true, .. } => {
                for c in clips.iter().map(|c| app_clip(*c)) {
                    if let Some((tid, it)) = seq.find_item(c)
                        && let Some(track) = seq.track(tid)
                    {
                        g.new_tracks.push((c, track.kind, (it.start + *delta).max(Tick::ZERO), it.duration));
                    }
                }
            }
            ClipEdit::Move { clips, delta, track_delta, copy, .. } => {
                g.copy = *copy;
                let clips: Vec<ClipId> = clips.iter().map(|c| app_clip(*c)).collect();
                for c in &clips {
                    if let Some((tid, it)) = seq.find_item(*c) {
                        let dest = shift_track(seq, tid, *track_delta);
                        g.spans.insert(*c, ((it.start + *delta).max(Tick::ZERO), it.duration, dest));
                    }
                }
                g.carry_transitions(seq, &clips, *delta, *track_delta);
            }
            ClipEdit::Trim { clip, edge, kind: TrimKind::Remix, delta, .. } => {
                let _ = edge;
                let clip = &app_clip(*clip);
                if let Some((_, it)) = seq.find_item(*clip) {
                    // the commit keeps start and source_in and only changes duration, so the
                    // edited item carries the same: the waveform stays anchored (#1424)
                    let mut e = it.clone();
                    e.duration = (e.duration + *delta).max(Tick(1));
                    g.spans.insert(*clip, (e.start, e.duration, None));
                    g.items.insert(*clip, e);
                }
                g.deltas.push((*clip, *delta));
            }
            ClipEdit::Trim { clip, edge, kind: TrimKind::Stretch, delta, linked } if stretch_group(app, app_clip(*clip)).is_some() => {
                let clip = app_clip(*clip);
                // Shift: the whole selection stretches, every clip where the release puts it
                let group = stretch_group(app, clip).unwrap_or_default();
                g.stretch = Some((edit.clone(), clip, Some(group.clone())));
                let stretched = filmcraft_engine::commands::rate_stretch_group_preview(&app.session, &group, clip, engine_edge(*edge), *delta, *linked);
                if let Ok(after) = stretched {
                    let moved = if *linked { filmcraft_engine::commands::with_links(&app.session, &group) } else { group };
                    for c in moved {
                        if let Some((_, it)) = after.find_item(c) {
                            g.spans.insert(c, (it.start, it.duration, None));
                        }
                    }
                    // the transitions on the moved cuts go with them, as the commit leaves them
                    let mut kept = HashSet::new();
                    for tr in after.all_tracks() {
                        for trn in &tr.transitions {
                            kept.insert(trn.id);
                            let was = seq.track(tr.id).and_then(|old| old.transitions.iter().find(|x| x.id == trn.id));
                            if was.is_none_or(|was| was.range() != trn.range()) {
                                g.transitions.insert(trn.id, (trn.start, trn.end(), tr.id));
                            }
                        }
                    }
                    // a transition whose two clips the stretch pulls apart: the release drops it, so it is not drawn
                    for trn in seq.all_tracks().flat_map(|t| &t.transitions) {
                        if !kept.contains(&trn.id) {
                            g.removed.insert(trn.id);
                        }
                    }
                }
                g.deltas.push((clip, *delta));
            }
            ClipEdit::Trim { clip, edge, kind: TrimKind::Stretch, delta, linked } => {
                let clip = &app_clip(*clip);
                g.stretch = Some((edit.clone(), *clip, None));
                // a rate stretch keeps the same media in a new length: that one squeezes
                for c in Self::partners(app, *clip, *linked) {
                    if let Some((_, it)) = seq.find_item(c) {
                        let v = match edge {
                            ClipEdge::In => (it.start + *delta, it.duration - *delta, None),
                            ClipEdge::Out => (it.start, it.duration + *delta, None),
                        };
                        g.spans.insert(c, v);
                    }
                }
                g.deltas.push((*clip, *delta));
            }
            ClipEdit::Trim { clip, edge, kind, delta, linked } => {
                let clip = &app_clip(*clip);
                // a trim stops where the engine's trim does (a video edge on a whole frame), as the commit
                let mode = if *kind == TrimKind::Ripple { filmcraft_edit::TrimMode::Ripple } else { filmcraft_edit::TrimMode::Regular };
                let delta = &filmcraft_engine::commands::trim_delta_linked(&app.session, *clip, engine_edge(*edge), mode, *delta, *linked).unwrap_or(*delta);
                for c in Self::partners(app, *clip, *linked) {
                    if let Some((_, it)) = seq.find_item(c) {
                        g.edge_moved(it, engine_edge(*edge), *delta);
                    }
                }
                g.deltas.push((*clip, *delta));
            }
            ClipEdit::Roll { left, right, delta } => {
                let (left, right) = (&app_clip(*left), &app_clip(*right));
                // a roll stops where the engine's roll does, as the commit
                let delta = &filmcraft_engine::commands::roll_delta(&app.session, *left, *right, *delta).unwrap_or(*delta);
                let pairs = filmcraft_engine::commands::linked_roll_pairs(seq, *left, *right, app.session.state.linked_selection);
                for (pl, pr) in pairs {
                    if let Some((_, l)) = seq.find_item(pl) {
                        g.edge_moved(l, filmcraft_edit::Edge::Out, *delta);
                    }
                    if let Some((_, r)) = seq.find_item(pr) {
                        g.edge_moved(r, filmcraft_edit::Edge::In, *delta);
                    }
                }
                g.deltas.push((*left, *delta));
                g.deltas.push((*right, *delta));
            }
            ClipEdit::Slide { clip, delta } => {
                let clip = &app_clip(*clip);
                if let Some((_, it)) = seq.find_item(*clip) {
                    g.spans.insert(*clip, (it.start + *delta, it.duration, None));
                }
                g.deltas.push((*clip, *delta));
            }
            // a slip keeps every clip where it is and shows other media in it: its sound is drawn
            // from the source In the Slip Monitor shows, so the waveform slides under the pointer;
            // the picture's thumbnails would be a decode per position, so they wait for the release
            ClipEdit::Slip { clip, delta } => {
                let clip = &app_clip(*clip);
                g.deltas.push((*clip, *delta));
                g.slip = slip_monitor::preview(app, *clip, *delta);
                if let Some(info) = &g.slip {
                    g.tip = Some(slip_monitor::offset_timecode(app, info));
                    for c in info["clips"].as_array().into_iter().flatten() {
                        let (Some(id), Some(source_in)) = (c["clip"].as_u64(), c["sourceIn"].as_i64()) else { continue };
                        if let Some((tid, it)) = seq.find_item(ClipId(id))
                            && seq.track(tid).is_some_and(|t| t.kind == TrackKind::Audio)
                        {
                            let mut e = it.clone();
                            e.source_in = Tick(source_in);
                            g.items.insert(e.id, e);
                        }
                    }
                }
            }
            _ => {}
        }
        g
    }

    fn partners(app: &FilmcraftApp, clip: ClipId, linked: bool) -> Vec<ClipId> {
        if linked { filmcraft_engine::commands::with_links(&app.session, &[clip]) } else { vec![clip] }
    }

    /// The item as the edge move leaves it, and its place in the preview.
    fn edge_moved(&mut self, it: &TrackItem, edge: filmcraft_edit::Edge, delta: Tick) {
        let mut e = it.clone();
        filmcraft_edit::move_edge(&mut e, edge, delta, true);
        self.spans.insert(e.id, (e.start, e.duration, None));
        self.items.insert(e.id, e);
    }

    /// The transitions a clip move carries, by the rule `edit::move_items` applies: a transition
    /// travels when every clip it sits on moves, to one track by one (zero-clamped) offset; with
    /// only some of its clips moving it stays where it is.
    fn carry_transitions(&mut self, seq: &Sequence, clips: &[ClipId], offset: Tick, track_delta: i32) {
        for trn in seq.all_tracks().flat_map(|t| &t.transitions) {
            let endpoints: Vec<ClipId> = [trn.from, trn.to].into_iter().flatten().collect();
            let lands: Vec<(TrackId, Tick)> = endpoints
                .iter()
                .filter_map(|c| {
                    if !clips.contains(c) {
                        return None;
                    }
                    let (tid, it) = seq.find_item(*c)?;
                    let dest = shift_track(seq, tid, track_delta)?;
                    Some((dest, (it.start + offset).max(Tick::ZERO) - it.start))
                })
                .collect();
            if lands.is_empty() || lands.len() != endpoints.len() {
                continue;
            }
            let (dest, delta) = lands[0];
            if lands.iter().all(|l| *l == (dest, delta)) {
                self.transitions.insert(trn.id, (trn.start + delta, trn.end() + delta, dest));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use craft::behavior::{GestureId, Mixed};
    use filmcraft_time::TICKS_PER_SECOND;

    use super::*;

    /// The framework's id of an app clip id.
    fn fw_clip(c: ClipId) -> FwClip {
        FwClip(c.0)
    }

    fn demo() -> (FilmcraftApp, Sequence) {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let seq = s.active_sequence().unwrap().clone();
        (FilmcraftApp::new(s, &egui::Context::default()), seq)
    }

    fn music(seq: &Sequence) -> TrackItem {
        seq.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.name.contains("Ambient")).unwrap().clone()
    }

    fn update(app: &FilmcraftApp, edit: ClipEdit) -> Preview {
        Preview::default().next(app, &[TimelineEdit::Clip(EditEvent::update(GestureId::new(1), edit))])
    }

    fn assert_same_media(before: &TrackItem, after: &TrackItem) {
        let mut t = after.start.max(before.start);
        while t < after.end().min(before.end()) {
            assert!((before.source_time_at(t) - after.source_time_at(t)).0.abs() <= 1, "{}: media moved at {t:?}", before.name);
            t += Tick(TICKS_PER_SECOND / 10);
        }
    }

    #[test]
    fn trimming_the_music_keeps_its_waveform_in_place() {
        let (mut app, seq) = demo();
        let id = music(&seq).id;
        for (edge, delta) in [(ClipEdge::In, 5), (ClipEdge::Out, -5), (ClipEdge::In, -1)] {
            let delta = Tick(delta * TICKS_PER_SECOND);
            if edge == ClipEdge::In && delta < Tick::ZERO {
                // the In edge goes back only over media an earlier trim cut off
                let cut = serde_json::json!({"clip": id.0, "edge": "in", "mode": "regular", "delta": 5 * TICKS_PER_SECOND});
                app.session.execute("timeline.trim", cut).unwrap();
            }
            let music = music(app.session.active_sequence().unwrap());
            let p = update(&app, ClipEdit::Trim { clip: fw_clip(music.id), edge, kind: TrimKind::Trim, delta, linked: true });
            let shown = p.item(music.id).expect("the trimmed clip is drawn from its edited item");
            let want = match edge {
                ClipEdge::In => (music.start + delta, music.duration - delta, None),
                ClipEdge::Out => (music.start, music.duration + delta, None),
            };
            assert_eq!(p.span(music.id), Some(want));
            assert_eq!((shown.start, shown.duration), (want.0, want.1));
            assert_same_media(&music, shown);
            if edge == ClipEdge::In {
                assert_eq!(shown.source_in, music.source_in + delta, "further into the music, not the music squeezed");
            }
            assert_eq!(p.delta(music.id), Some(delta));
        }
    }

    #[test]
    fn rolling_an_edit_keeps_both_sides_in_place_but_a_stretch_still_squeezes() {
        let (app, seq) = demo();
        let (left, right) = seq.audio_tracks[0].items.windows(2).find(|w| w[0].end() == w[1].start).map(|w| (w[0].clone(), w[1].clone())).unwrap();
        let delta = Tick(TICKS_PER_SECOND / 2);
        let p = update(&app, ClipEdit::Roll { left: fw_clip(left.id), right: fw_clip(right.id), delta });
        assert_same_media(&left, p.item(left.id).unwrap());
        assert_same_media(&right, p.item(right.id).unwrap());
        assert_eq!(p.item(right.id).unwrap().start, right.start + delta);
        // Rate Stretch keeps the same media in a new length: drawn from the original item
        let p = update(&app, ClipEdit::Trim { clip: fw_clip(left.id), edge: ClipEdge::Out, kind: TrimKind::Stretch, delta, linked: true });
        assert!(p.item(left.id).is_none() && p.span(left.id).is_some());
    }

    /// Shift let go, or pressed, while the pointer stands still brings no new `Update`: the Rate Stretch preview still
    /// follows the key, as the release reads it, instead of showing clips the release no longer stretches.
    #[test]
    fn a_rate_stretch_preview_follows_shift_without_a_pointer_move() {
        let (mut app, seq) = demo();
        let (left, right) = seq.video_tracks.iter().find_map(|t| t.items.windows(2).find(|w| w[0].end() == w[1].start).map(|w| (w[0].id, w[1].id))).unwrap();
        app.session.execute("timeline.select", serde_json::json!({"clips": [left.0, right.0]})).unwrap();
        app.shift_held = true;
        let delta = Tick(-TICKS_PER_SECOND / 2);
        let p = update(&app, ClipEdit::Trim { clip: fw_clip(left), edge: ClipEdge::Out, kind: TrimKind::Stretch, delta, linked: false });
        assert!(p.span(right).is_some(), "fixture: with Shift the second clip stretches too");
        app.shift_held = false;
        let p = p.next(&app, &[]);
        assert_eq!(p.span(right), None, "Shift let go: the dragged clip stretches alone");
        assert!(p.span(left).is_some() && p.is_running(), "the drag still runs");
        app.shift_held = true;
        let p = p.next(&app, &[]);
        assert!(p.span(right).is_some(), "Shift again: the selection");
    }

    /// Rate Stretch with Shift that shortens a selection of two touching clips: each keeps its start, so the cut between
    /// them opens; the release drops the transition on it, and the preview stops drawing it before the release.
    #[test]
    fn a_group_rate_stretch_that_opens_the_cut_between_its_clips_drops_the_transition_in_the_preview() {
        let (mut app, seq) = demo();
        let (left, right) = seq.video_tracks.iter().find_map(|t| t.items.windows(2).find(|w| w[0].end() == w[1].start).map(|w| (w[0].id, w[1].id))).unwrap();
        let applied = app.session.execute("sequence.applyVideoTransition", serde_json::json!({"clip": left.0, "edge": "out", "frames": 6})).unwrap();
        let id = TransitionId(applied["transition"].as_u64().unwrap());
        app.session.execute("timeline.select", serde_json::json!({"clips": [left.0, right.0]})).unwrap();
        app.shift_held = true;
        let delta = Tick(-TICKS_PER_SECOND / 2);
        let p = update(&app, ClipEdit::Trim { clip: fw_clip(left), edge: ClipEdge::Out, kind: TrimKind::Stretch, delta, linked: false });
        let group = stretch_group(&app, left).unwrap();
        let after = filmcraft_engine::commands::rate_stretch_group_preview(&app.session, &group, left, filmcraft_edit::Edge::Out, delta, false).unwrap();
        assert!(!after.all_tracks().any(|t| t.transitions.iter().any(|x| x.id == id)), "fixture: the release drops the transition on the opened cut");
        assert!(p.removes(id) && p.transition(id).is_none(), "the preview no longer draws the transition the release drops");
    }

    /// Rate Stretch with Shift that moves a clip's end: the fade on that end goes with it, and the preview draws it where the
    /// release puts it.
    #[test]
    fn a_group_rate_stretch_draws_a_fade_on_a_moved_edge_where_the_release_puts_it() {
        let (mut app, seq) = demo();
        let (a, b, c) =
            seq.video_tracks.iter().find_map(|t| t.items.windows(3).find(|w| w[0].end() == w[1].start).map(|w| (w[0].id, w[1].id, w[2].id))).unwrap();
        app.session.execute("timeline.select", serde_json::json!({"clips": [c.0]})).unwrap();
        app.session.execute("edit.clear", serde_json::json!({})).unwrap();
        let applied = app.session.execute("sequence.applyVideoTransition", serde_json::json!({"clip": b.0, "edge": "out", "frames": 6})).unwrap();
        let id = TransitionId(applied["transition"].as_u64().unwrap());
        let range = |app: &FilmcraftApp| {
            app.session.active_sequence().unwrap().all_tracks().find_map(|t| t.transitions.iter().find(|x| x.id == id).map(|x| (x.start, x.end(), t.id)))
        };
        let was = range(&app);
        app.session.execute("timeline.select", serde_json::json!({"clips": [a.0, b.0]})).unwrap();
        app.shift_held = true;
        let delta = Tick(-TICKS_PER_SECOND / 2);
        let p = update(&app, ClipEdit::Trim { clip: fw_clip(a), edge: ClipEdge::Out, kind: TrimKind::Stretch, delta, linked: false });
        app.session
            .execute("timeline.rateStretch", serde_json::json!({"clip": a.0, "edge": "out", "delta": delta.0, "linked": false, "clips": [a.0, b.0]}))
            .unwrap();
        assert_ne!(range(&app), was, "fixture: the fade moves with its clip's end");
        assert_eq!(p.transition(id), range(&app), "the fade is drawn where the release puts it");
    }

    /// Rate Stretch with Shift on a linked pair whose sound is shorter than its picture: the two take one speed, each keeps
    /// its own end on an In-edge drag, and the preview shows both at the lengths the release gives.
    #[test]
    fn a_group_rate_stretch_previews_an_unequal_linked_pair_as_the_release_leaves_it() {
        let (mut app, seq) = demo();
        let picture = seq.video_tracks[0].items[0].clone();
        let other = seq.video_tracks[0].items[1].id;
        let sound = seq.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.link.is_some() && i.link == picture.link).unwrap().clone();
        let seq_id = app.session.state.active_sequence.unwrap();
        let q = Arc::make_mut(&mut app.session.project).sequence_mut(seq_id).unwrap();
        for track in q.video_tracks.iter_mut().chain(&mut q.audio_tracks) {
            track.transitions.clear();
            track.items.retain(|i| i.id == picture.id || i.id == sound.id || i.id == other);
        }
        q.find_item_mut(sound.id).unwrap().1.duration = Tick(sound.duration.0 / 2);
        let ends = [picture.end(), sound.start + Tick(sound.duration.0 / 2)];
        app.session.execute("timeline.select", serde_json::json!({"clips": [picture.id.0, sound.id.0, other.0]})).unwrap();
        app.shift_held = true;
        let delta = seq.settings.frame_rate.tick_of(12);
        let p = update(&app, ClipEdit::Trim { clip: fw_clip(picture.id), edge: ClipEdge::In, kind: TrimKind::Stretch, delta, linked: true });
        app.session
            .execute(
                "timeline.rateStretch",
                serde_json::json!({"clip": picture.id.0, "edge": "in", "delta": delta.0, "clips": [picture.id.0, sound.id.0, other.0]}),
            )
            .unwrap();
        let after = [picture.id, sound.id].map(|c| app.session.active_sequence().unwrap().find_item(c).unwrap().1.clone());
        for (it, end) in after.iter().zip(ends) {
            assert_eq!(it.end(), end, "{}: each clip keeps its own end", it.id.0);
            assert_eq!(p.span(it.id), Some((it.start, it.duration, None)), "{}: previewed as released", it.id.0);
        }
        assert!((after[0].speed - after[1].speed).abs() < 1e-9, "one speed: {} and {}", after[0].speed, after[1].speed);
    }

    /// Rate Stretch with Shift that shortens a selection pulls its last clip away from the unselected clip it touched: the
    /// release drops the transition on that cut, and the preview stops drawing it before the release.
    #[test]
    fn a_group_rate_stretch_that_opens_a_cut_drops_its_transition_in_the_preview_as_on_release() {
        let (mut app, seq) = demo();
        let (a, b, c) = seq
            .video_tracks
            .iter()
            .find_map(|t| t.items.windows(3).find(|w| w[0].end() == w[1].start && w[1].end() == w[2].start).map(|w| (w[0].id, w[1].id, w[2].id)))
            .unwrap();
        let applied = app.session.execute("sequence.applyVideoTransition", serde_json::json!({"clip": b.0, "edge": "out", "frames": 6})).unwrap();
        let id = TransitionId(applied["transition"].as_u64().unwrap());
        app.session.execute("timeline.select", serde_json::json!({"clips": [a.0, b.0]})).unwrap();
        app.shift_held = true;
        let delta = Tick(-TICKS_PER_SECOND / 2);
        let p = update(&app, ClipEdit::Trim { clip: fw_clip(a), edge: ClipEdge::Out, kind: TrimKind::Stretch, delta, linked: false });
        assert!(
            p.span(b).is_some_and(|(start, duration, _)| start + duration < seq.find_item(c).unwrap().1.start),
            "fixture: the last clip pulls away from the next one"
        );
        app.session
            .execute("timeline.rateStretch", serde_json::json!({"clip": a.0, "edge": "out", "delta": delta.0, "linked": false, "clips": [a.0, b.0]}))
            .unwrap();
        let kept = app.session.active_sequence().unwrap().all_tracks().any(|t| t.transitions.iter().any(|x| x.id == id));
        assert!(!kept, "fixture: the release drops the transition on the opened cut");
        assert!(p.removes(id) && p.transition(id).is_none(), "the preview no longer draws the transition the release drops");
    }

    #[test]
    fn a_slip_draws_the_clip_and_its_partners_from_the_slipped_media_in_place() {
        let (app, seq) = demo();
        let clip = seq.video_tracks[0].items.iter().find(|i| i.link.is_some()).unwrap().clone();
        let delta = Tick(TICKS_PER_SECOND / 5);
        let info = slip_monitor::preview(&app, clip.id, delta);
        let applied = Tick(info.as_ref().unwrap()["delta"].as_i64().unwrap());
        assert_ne!(applied, Tick::ZERO, "the demo clip has media to slip into");
        let p = update(&app, ClipEdit::Slip { clip: fw_clip(clip.id), delta });
        assert!(p.slip().is_some() && p.tip().is_some());
        assert!(p.span(clip.id).is_none(), "nothing moves or changes length");
        let partners = filmcraft_engine::commands::with_links(&app.session, &[clip.id]);
        let sound: Vec<ClipId> = partners.iter().copied().filter(|c| seq.audio_tracks.iter().any(|t| t.item(*c).is_some())).collect();
        assert!(!sound.is_empty(), "the demo clip has linked sound");
        for c in &sound {
            let was = seq.find_item(*c).unwrap().1;
            let shown = p.item(*c).unwrap();
            assert_eq!((shown.start, shown.duration), (was.start, was.duration));
            assert_eq!(shown.source_in, was.source_in + applied, "the sound's waveform follows the slip");
        }
        // the picture's thumbnails would be a decode per position: they keep the clip's media
        assert!(p.item(clip.id).is_none());
    }

    #[test]
    fn remix_drag_keeps_the_waveform_anchored() {
        // #1424: the previewed item keeps media per pixel, whatever width the span gets
        let (app, seq) = demo();
        let music = music(&seq);
        let delta = Tick(-8 * TICKS_PER_SECOND);
        let p = update(&app, ClipEdit::Trim { clip: fw_clip(music.id), edge: ClipEdge::Out, kind: TrimKind::Remix, delta, linked: false });
        let (_, span, _) = p.span(music.id).unwrap();
        assert!(span < music.duration, "the preview shortens the clip");
        let item = p.item(music.id).unwrap();
        assert_eq!((item.start, item.source_in), (music.start, music.source_in), "the waveform stays anchored at its start");
        assert_eq!(item.duration, span, "the item spans exactly the previewed body, so no media is squeezed");
        assert_same_media(&music, item);
    }

    /// A track's line reads its own lane: the volume lane in dB, as a clip's volume line does, and the pan lane its
    /// value on the lane's scale.
    #[test]
    fn a_track_lines_tip_reads_its_own_lanes_value() {
        let (mut app, seq) = demo();
        let track = seq.audio_tracks[0].id;
        let owner = LineOwner::Track(craft::timeline::TrackId(track.0));
        let volume = line_tip(&app, owner, 0.8).expect("a volume tip");
        assert!(volume.contains("dB"), "the volume lane reads in dB: {volume}");
        assert_eq!(Some(volume), line_tip(&app, LineOwner::Clip(fw_clip(seq.audio_tracks[0].items[0].id)), 0.8), "as a clip's volume line");

        app.ui.timeline.track_lanes.insert(track.0, filmcraft_project::mixer::LANE_PAN.to_owned());
        let pan = line_tip(&app, owner, 0.75).expect("a pan tip");
        assert!(!pan.contains("dB"), "the pan lane is no level: {pan}");
        let read: f64 = pan.parse().unwrap_or_else(|_| panic!("the pan tip is the lane's value: {pan}"));
        let tr = app.session.active_sequence().unwrap().track(track).unwrap();
        assert!((read - timeline_automation::denorm(tr, filmcraft_project::mixer::LANE_PAN, 0.75)).abs() < 0.01, "the value at the position: {pan}");
    }

    #[test]
    fn a_committed_or_cancelled_gesture_leaves_no_preview() {
        let (app, seq) = demo();
        let music = music(&seq);
        let edit = ClipEdit::Trim { clip: fw_clip(music.id), edge: ClipEdge::Out, kind: TrimKind::Trim, delta: Tick(-TICKS_PER_SECOND), linked: false };
        let running = update(&app, edit.clone());
        assert!(running.is_running() && running.span(music.id).is_some());
        let id = GestureId::new(1);
        let commit = TimelineEdit::Clip(EditEvent::commit(id, Mixed::from(edit.clone()), edit.clone()));
        let ended = running.next(&app, &[commit]);
        assert!(!ended.is_running() && ended.span(music.id).is_none() && ended.item(music.id).is_none() && ended.tip().is_none());
        let cancel = TimelineEdit::Clip(EditEvent::cancel(id, craft::behavior::CancelReason::Escape, Some(Mixed::from(edit))));
        let ended = running.next(&app, &[cancel]);
        assert!(!ended.is_running() && ended.span(music.id).is_none());
    }
}
