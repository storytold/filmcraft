//! The live gesture preview the model reads.

use std::collections::HashMap;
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
use crate::state::Tool;

/// The previewed clips, transitions and lines of the gesture that runs.
#[derive(Clone, Default)]
pub struct Preview {
    clip: ClipGesture,
    line: Option<LineGesture>,
    /// The sequence the gestures run on.
    sequence: Option<ItemId>,
}

/// What a running clip drag shows.
#[derive(Clone, Default)]
struct ClipGesture {
    running: bool,
    items: HashMap<ClipId, TrackItem>,
    spans: HashMap<ClipId, (Tick, Tick, Option<TrackId>)>,
    transitions: HashMap<TransitionId, (Tick, Tick, TrackId)>,
    /// The move copies: the carried transitions stay at home and their copies show as ghosts where they land.
    copy: bool,
    deltas: Vec<(ClipId, Tick)>,
    slip: Option<Arc<Value>>,
    tip: Option<String>,
    /// The clips of a move past the outer row, each as it would stand on the track it adds: kind, start, duration.
    new_tracks: Vec<(ClipId, TrackKind, Tick, Tick)>,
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

/// What a move does, read by its preview, its permission check and its commit.
pub(super) struct CarriedMove {
    /// Every clip the move takes (captions too), with its destination track; `None` for a caption.
    pub clips: Vec<(ClipId, Option<TrackId>)>,
    /// The time offset of all of them.
    pub delta: Tick,
}

impl CarriedMove {
    /// Whether two of the clips would land on top of each other: the drop would delete one.
    pub(super) fn collides(&self, seq: &Sequence) -> bool {
        let span = |&(clip, to): &(ClipId, Option<TrackId>)| seq.find_item(clip).and_then(|(_, it)| Some((to?.0, it.start, it.end())));
        overlap(self.clips.iter().filter_map(span).collect())
    }
}

/// Whether two of `spans` (track, start, end) overlap on one track. Where no span reaches past the start of the next
/// one on its track, none reaches a later one, so each is compared with its neighbour alone.
fn overlap(mut spans: Vec<(u64, Tick, Tick)>) -> bool {
    spans.sort_unstable();
    spans.array_windows().any(|[a, b]| a.0 == b.0 && b.1 < a.2)
}

/// The move of the clips a drag names, by `delta` and `track_delta` rows.
///
/// A drag selects the clip it starts on, so the widget names the whole selection; with Shift held it
/// selects nothing, and the clip it names still takes its group and linked partners, as selecting it
/// would have. A copy (Alt) takes only what is named. The widget limits neither the rows of the clips
/// it names nor anything of the partners, so the limits are applied here. No clip or caption that goes
/// along goes before zero, which would shift it against the others: the widget stops the move only at
/// the clips its own lane knows, and a Track Select drag not at all. The clips of a kind go no further
/// than the one nearest the outer track, so none lands on another.
pub(super) fn carried_move(app: &FilmcraftApp, seq: &Sequence, named: &[ClipId], delta: Tick, track_delta: i32, copy: bool, insert: bool) -> CarriedMove {
    let land = |c: ClipId, rows: i32| seq.find_item(c).and_then(|(tid, _)| shift_track(seq, tid, rows));
    let partners: Vec<ClipId> = if copy || named.iter().any(|c| app.session.state.selection.contains(c)) {
        Vec::new()
    } else {
        filmcraft_engine::commands::with_groups_and_links(&app.session, named).into_iter().filter(|c| !named.contains(c)).collect()
    };
    // (clip, whether it is on a video track, its row, the rows there are)
    let place = |c: ClipId| {
        let (tid, _) = seq.find_item(c)?;
        let video = seq.video_tracks.iter().position(|t| t.id == tid).map(|row| (true, row, seq.video_tracks.len()));
        video.or_else(|| seq.audio_tracks.iter().position(|t| t.id == tid).map(|row| (false, row, seq.audio_tracks.len())))
    };
    let places: Vec<(ClipId, Option<(bool, usize, usize)>)> = named.iter().chain(&partners).map(|&c| (c, place(c))).collect();
    // the clips of a kind go as many rows as all of them can, so they keep their rows to each other
    let rows = |video: bool| {
        places.iter().filter_map(|(_, at)| *at).filter(|at| at.0 == video).fold(track_delta, |delta, (_, row, rows)| {
            let last = rows.saturating_sub(1) as i32;
            delta.clamp(-(row as i32), last - row as i32)
        })
    };
    let (video_rows, audio_rows) = (rows(true), rows(false));
    let clips: Vec<(ClipId, Option<TrackId>)> =
        places.iter().map(|&(c, at)| (c, land(c, if at.is_some_and(|(video, ..)| video) { video_rows } else { audio_rows }))).collect();
    let delta = delta.max(least_delta(app, seq, &clips, copy, insert));
    CarriedMove { clips, delta }
}

/// The furthest left a move of `clips` goes: to where the earliest of what goes along is at zero. That is the clips
/// with a landing track and the captions the commit moves with them: those named, and with a Track Select drag the
/// selected ones. A copy or an insert of clips takes no captions.
fn least_delta(app: &FilmcraftApp, seq: &Sequence, clips: &[(ClipId, Option<TrackId>)], copy: bool, insert: bool) -> Tick {
    let first_clip = clips.iter().filter(|(_, to)| to.is_some()).filter_map(|(c, _)| seq.find_item(*c)).map(|(_, it)| it.start).min();
    let track_select = !copy && matches!(app.ui.tool, Tool::TrackSelectForward | Tool::TrackSelectBackward);
    let selected = app.session.state.caption_selection.iter().copied().filter(|_| track_select);
    let named = clips.iter().filter(|(_, to)| to.is_none()).map(|(c, _)| *c);
    let captions = named.chain(selected).filter(|_| (!copy && !insert) || first_clip.is_none()).filter_map(|c| seq.find_caption(c)).map(|(_, c)| c.start);
    -first_clip.into_iter().chain(captions).min().unwrap_or(Tick::ZERO)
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
    /// leaves it as it was. The caller assigns `app.tl.preview = app.tl.preview.next(app, &edits)`.
    pub(crate) fn next(&self, app: &FilmcraftApp, edits: &[TimelineEdit]) -> Preview {
        let mut next = self.clone();
        for edit in edits {
            match edit {
                TimelineEdit::Clip(event) => match event {
                    EditEvent::Update { value, .. } => next.clip = ClipGesture::of(app, value),
                    EditEvent::Commit { .. } | EditEvent::Cancel { .. } | EditEvent::Set { .. } => next.clip = ClipGesture::default(),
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
        next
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
            ClipEdit::Move { clips, delta, new_track: true, copy, insert, .. } => {
                let named: Vec<ClipId> = clips.iter().map(|c| app_clip(*c)).collect();
                let CarriedMove { clips, delta, .. } = carried_move(app, seq, &named, *delta, 0, *copy, *insert);
                for (c, _) in clips {
                    if let Some((tid, it)) = seq.find_item(c)
                        && let Some(track) = seq.track(tid)
                    {
                        g.new_tracks.push((c, track.kind, (it.start + delta).max(Tick::ZERO), it.duration));
                    }
                }
            }
            ClipEdit::Move { clips, delta, track_delta, copy, insert, .. } => {
                g.copy = *copy;
                let named: Vec<ClipId> = clips.iter().map(|c| app_clip(*c)).collect();
                let CarriedMove { clips, delta, .. } = carried_move(app, seq, &named, *delta, *track_delta, *copy, *insert);
                for &(c, dest) in &clips {
                    if let Some((_, it)) = seq.find_item(c) {
                        g.spans.insert(c, ((it.start + delta).max(Tick::ZERO), it.duration, dest));
                    }
                }
                g.carry_transitions(seq, &clips, delta);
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
            ClipEdit::Trim { clip, edge, kind: TrimKind::Stretch, delta, linked } => {
                let clip = &app_clip(*clip);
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
    fn carry_transitions(&mut self, seq: &Sequence, clips: &[(ClipId, Option<TrackId>)], offset: Tick) {
        for trn in seq.all_tracks().flat_map(|t| &t.transitions) {
            let endpoints: Vec<ClipId> = [trn.from, trn.to].into_iter().flatten().collect();
            let lands: Vec<(TrackId, Tick)> = endpoints
                .iter()
                .filter_map(|c| {
                    let dest = clips.iter().find(|(moved, _)| moved == c)?.1?;
                    let (_, it) = seq.find_item(*c)?;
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

    /// A group of two thousand clips, end to end on two tracks and in no order, lands clear of itself. One more clip is
    /// found wherever it overlaps one of them, and not on another track or right after the last.
    #[test]
    fn a_large_group_lands_on_itself_only_where_two_clips_of_a_track_overlap() {
        const CLIPS: i64 = 1000;
        const LONG: i64 = 10;
        let clip = |track: u64, at: i64, long: i64| (track, Tick(at), Tick(at + long));
        // 7 and CLIPS share no factor, so each place comes once, out of order
        let group: Vec<_> = (0..CLIPS).map(|i| i * 7 % CLIPS * LONG).flat_map(|at| [clip(1, at, LONG), clip(2, at, LONG)]).collect();
        let overlaps_with = |one| overlap(group.iter().copied().chain([one]).collect());
        assert!(!overlap(group.clone()), "clips that touch, and the same times on two tracks");
        let middle = CLIPS / 2 * LONG;
        for (at, long) in [(middle, LONG), (middle + 1, 1), (middle - 1, 2), (middle, 3 * LONG)] {
            assert!(overlaps_with(clip(1, at, long)), "{long} ticks from {at}");
            assert!(!overlaps_with(clip(3, at, long)), "{long} ticks from {at} on a track of its own");
        }
        assert!(!overlaps_with(clip(2, CLIPS * LONG, LONG)), "right after the last clip");
    }

    #[test]
    fn the_preview_of_an_unselected_move_shows_the_linked_audio_going_too() {
        let (mut app, seq) = demo();
        app.session.state.selection.clear();
        let video = seq.video_tracks[0].items.iter().find(|i| i.link.is_some()).unwrap();
        let audio = seq.audio_tracks[0].items.iter().find(|i| i.link == video.link).unwrap();
        let edit = ClipEdit::Move {
            clips: vec![fw_clip(video.id)],
            delta: Tick::ZERO,
            origin_track: None,
            track_delta: 1,
            new_track: false,
            copy: false,
            insert: false,
        };
        let preview = update(&app, edit);
        assert_eq!(preview.span(audio.id), Some((audio.start, audio.duration, Some(seq.audio_tracks[1].id))));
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
