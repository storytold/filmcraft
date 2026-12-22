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

/// The previewed clips, transitions and lines of the gesture that runs.
#[derive(Clone, Default)]
pub struct Preview {
    clip: ClipGesture,
    line: Option<LineGesture>,
    /// The sequence the gestures run on.
    sequence: Option<ItemId>,
    /// The last edge drag shown, kept past the end of the gesture for its release.
    edge: Option<EdgeSet>,
}

/// The clips an edge drag showed: the clip grabbed, whether its linked partners went along, those trimmed and those kept.
#[derive(Clone)]
struct EdgeSet {
    clip: ClipId,
    linked: bool,
    clips: EdgeClips,
}

/// What an edge drag does with the selection.
#[derive(Clone)]
pub(crate) struct EdgeClips {
    /// The clips it trims.
    pub(crate) trimmed: Vec<ClipId>,
    /// Selected clips it does not trim, and never goes over: with Option held, all the others of the selection.
    pub(crate) kept: Vec<ClipId>,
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

/// Points of extra pull before an edge goes over the clip it has reached.
const STICK: f64 = 20.0;

/// What a drag of one edge of `clip` trims, and by how much: the whole selection when `clip` is one of several selected
/// clips, else `clip`. With `linked` the partners go along; without (Option held) only the clips on the same kind of
/// track as `clip`, and none of `clip`'s own partners. The edge sticks at each clip it reaches before going over it, and
/// with Option held stops at a selected one.
pub(crate) fn edge_drag(app: &FilmcraftApp, clip: ClipId, edge: ClipEdge, delta: Tick, linked: bool) -> (EdgeClips, Tick) {
    let selection = &app.session.state.selection;
    let mut clips = if selection.contains(&clip) { selection.clone() } else { vec![clip] };
    let Some(seq) = app.session.active_sequence() else { return (EdgeClips { trimmed: clips, kept: Vec::new() }, delta) };
    if linked {
        clips = filmcraft_engine::commands::with_links(&app.session, &clips);
    } else {
        let kind = |c: ClipId| seq.find_item(c).and_then(|(t, _)| seq.track(t)).map(|t| t.kind);
        let link = |c: ClipId| seq.find_item(c).and_then(|(_, it)| it.link);
        let (own, own_link) = (kind(clip), link(clip));
        // the other side of the grabbed clip's link stays, even on the same kind of track and selected
        clips.retain(|c| kind(*c) == own && (*c == clip || own_link.is_none() || link(*c) != own_link));
    }
    let kept = if linked { Vec::new() } else { selection.iter().copied().filter(|c| !clips.contains(c)).collect() };
    let clips = EdgeClips { trimmed: clips, kept };
    let delta = stuck(app, seq, &clips, edge, delta);
    (clips, delta)
}

/// `delta` of an edge drag of `clips`, held at the clip outside the selection that the edge has reached and not yet passed.
fn stuck(app: &FilmcraftApp, seq: &Sequence, clips: &EdgeClips, edge: ClipEdge, delta: Tick) -> Tick {
    let stick = Tick::from_seconds_f64(STICK / app.ui.timeline.time.points_per_second);
    let grow = if edge == ClipEdge::Out { delta } else { -delta };
    // the distance to every clip outside the set that the edge would reach, on any of the set's tracks; a clip on a
    // locked track is not trimmed, so its edge reaches nothing
    let reached =
        clips.trimmed.iter().filter_map(|c| seq.find_item(*c).and_then(|(t, it)| Some((seq.track(t)?, it)))).filter(|(track, _)| !track.locked).flat_map(
            |(track, it)| {
                track.items.iter().filter(|o| !clips.trimmed.contains(&o.id) && !clips.kept.contains(&o.id)).filter_map(move |o| match edge {
                    ClipEdge::Out => (o.start >= it.end()).then(|| o.start - it.end()),
                    ClipEdge::In => (o.end() <= it.start).then(|| it.start - o.end()),
                })
            },
        );
    // the nearest clip still holding the edge: one passed for good no longer holds it
    let held = reached.filter(|room| grow > *room && grow - *room < stick).min();
    let grow = held.unwrap_or(grow);
    if edge == ClipEdge::Out { grow } else { -grow }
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

    /// What the release of an edge drag of `clip` trims, and by how much: the clips the drag showed, even if the selection
    /// changed while the pointer rested. A drag that showed nothing takes the selection as it is.
    pub(crate) fn edge_release(&self, app: &FilmcraftApp, clip: ClipId, edge: ClipEdge, delta: Tick, linked: bool) -> (EdgeClips, Tick) {
        let shown = self.edge.as_ref().filter(|shown| shown.clip == clip && shown.linked == linked);
        let (Some(shown), Some(seq)) = (shown, app.session.active_sequence()) else { return edge_drag(app, clip, edge, delta, linked) };
        let there = |set: &[ClipId]| set.iter().copied().filter(|c| seq.find_item(*c).is_some()).collect();
        let clips = EdgeClips { trimmed: there(&shown.clips.trimmed), kept: there(&shown.clips.kept) };
        let delta = stuck(app, seq, &clips, edge, delta);
        (clips, delta)
    }

    /// The preview after folding this frame's `edits` into it: an `Update` sets the preview of its
    /// gesture, a `Commit`, `Cancel` or one-step `Set` ends it. A pass without gesture edits
    /// leaves it as it was. The caller assigns `app.tl.preview = app.tl.preview.next(app, &edits)`.
    pub(crate) fn next(&self, app: &FilmcraftApp, edits: &[TimelineEdit]) -> Preview {
        let mut next = self.clone();
        for edit in edits {
            match edit {
                TimelineEdit::Clip(event) => match event {
                    EditEvent::Update { value, .. } => {
                        next.clip = ClipGesture::of(app, value);
                        next.edge = match value {
                            ClipEdit::Trim { clip, edge, kind: TrimKind::Trim, delta, linked } => {
                                let clip = app_clip(*clip);
                                Some(EdgeSet { clip, linked: *linked, clips: edge_drag(app, clip, *edge, *delta, *linked).0 })
                            }
                            _ => None,
                        };
                    }
                    EditEvent::Commit { .. } => next.clip = ClipGesture::default(),
                    EditEvent::Cancel { .. } | EditEvent::Set { .. } => (next.clip, next.edge) = (ClipGesture::default(), None),
                    EditEvent::Begin { .. } => next.edge = None,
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
            // an edge drag: the selection with it, and over the clips it reaches, which the drag shows giving way
            ClipEdit::Trim { clip, edge, kind: TrimKind::Trim, delta, linked } if seq.find_item(app_clip(*clip)).is_some() => {
                g.edge_dragged(app, seq, app_clip(*clip), *edge, *delta, *linked);
            }
            ClipEdit::Trim { clip, edge, delta, linked, .. } => {
                let clip = &app_clip(*clip);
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

    /// What an edge drag of `clip` shows: every clip of the drag as the release trims it, and those it goes over.
    fn edge_dragged(&mut self, app: &FilmcraftApp, seq: &Sequence, clip: ClipId, edge: ClipEdge, delta: Tick, linked: bool) {
        let (clips, asked) = edge_drag(app, clip, edge, delta, linked);
        let (delta, over) = match filmcraft_engine::commands::overwrite_trim_preview(&app.session, &clips.trimmed, &clips.kept, clip, engine_edge(edge), asked)
        {
            Ok(shown) => shown,
            Err(e) => {
                self.tip = Some(e.to_string());
                return;
            }
        };
        for was in seq.all_tracks().flat_map(|t| &t.items) {
            match over.find_item(was.id) {
                // a clip of the drag is drawn from its edited item even where it cannot move
                Some((_, it)) if clips.trimmed.contains(&was.id) || (was.start, was.duration, was.source_in) != (it.start, it.duration, it.source_in) => {
                    self.spans.insert(it.id, (it.start, it.duration, None));
                    self.items.insert(it.id, it.clone());
                }
                Some(_) => {}
                // covered whole: it takes no room while the drag holds
                None => {
                    self.spans.insert(was.id, (was.start, Tick::ZERO, None));
                }
            }
        }
        // the transitions as the release leaves them: moved or shortened with their clips, or gone with a clip covered whole
        for tr in seq.all_tracks() {
            for was in &tr.transitions {
                let now = over.all_tracks().find_map(|t| t.transitions.iter().find(|n| n.id == was.id).map(|n| (n.start, n.end(), t.id)));
                match now {
                    Some(span) if span != (was.start, was.end(), tr.id) => {
                        self.transitions.insert(was.id, span);
                    }
                    Some(_) => {}
                    None => {
                        self.transitions.insert(was.id, (was.start, was.start, tr.id));
                    }
                }
            }
        }
        self.deltas.push((clip, delta));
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
        let (app, seq) = demo();
        let music = music(&seq);
        for (edge, delta) in [(ClipEdge::In, 5), (ClipEdge::Out, -5), (ClipEdge::In, -1)] {
            let asked = Tick(delta * TICKS_PER_SECOND);
            let p = update(&app, ClipEdit::Trim { clip: fw_clip(music.id), edge, kind: TrimKind::Trim, delta: asked, linked: true });
            let shown = p.item(music.id).expect("the trimmed clip is drawn from its edited item");
            // The preview shows the trim the release makes: the music starts the sequence, so its In edge stops at 0.
            let delta =
                filmcraft_engine::commands::trim_delta_linked(&app.session, music.id, engine_edge(edge), filmcraft_edit::TrimMode::Regular, asked, true)
                    .unwrap();
            assert!(edge == ClipEdge::Out || music.start + delta >= Tick::ZERO, "the release keeps the clip inside the sequence");
            let want = match edge {
                ClipEdge::In => (music.start + delta, music.duration - delta, None),
                ClipEdge::Out => (music.start, music.duration + delta, None),
            };
            assert_eq!(p.span(music.id), Some(want));
            assert_eq!((shown.start, shown.duration), (want.0, want.1));
            assert_same_media(&music, shown);
            if edge == ClipEdge::In {
                assert_eq!(shown.source_in, music.source_in + delta, "5 s into the music, not the music squeezed");
            }
            assert_eq!(p.delta(music.id), Some(delta));
        }
    }

    /// An edge drag that goes over clips shows their transitions as the release leaves them: moved or shortened with the
    /// clip, or gone with a clip covered whole, not where they were stored.
    #[test]
    fn an_edge_drag_over_a_clip_shows_its_transitions_as_the_release_leaves_them() {
        let (app, seq) = demo();
        let spans = |q: &Sequence| -> Vec<(TransitionId, Tick, Tick, TrackId)> {
            q.all_tracks().flat_map(|t| t.transitions.iter().map(move |n| (n.id, n.start, n.end(), t.id))).collect()
        };
        // a clip whose Out edge, pulled well past the next clip, changes a transition on release
        let found = seq.all_tracks().flat_map(|t| t.items.windows(2)).filter(|w| w[0].end() == w[1].start).find_map(|w| {
            let delta = w[1].duration + Tick(TICKS_PER_SECOND);
            let (_, over) =
                filmcraft_engine::commands::overwrite_trim_preview(&app.session, &[w[0].id], &[], w[0].id, filmcraft_edit::Edge::Out, delta).ok()?;
            (spans(&over) != spans(&seq)).then(|| (w[0].id, delta, over))
        });
        let Some((clip, delta, over)) = found else { panic!("the demo has a cut with a transition") };
        let p = update(&app, ClipEdit::Trim { clip: fw_clip(clip), edge: ClipEdge::Out, kind: TrimKind::Trim, delta, linked: false });
        let now = spans(&over);
        for (id, start, end, track) in spans(&seq) {
            match now.iter().find(|n| n.0 == id) {
                Some(n) if (n.1, n.2, n.3) != (start, end, track) => assert_eq!(p.transition(id), Some((n.1, n.2, n.3)), "moved with its clip"),
                Some(_) => assert_eq!(p.transition(id), None),
                None => assert!(p.transition(id).is_some_and(|(s, e, _)| e <= s), "gone with the clip covered whole"),
            }
        }
    }

    /// The release trims the clips the drag showed: a clip selected while the pointer rests, by a key or over the control
    /// channel, is not trimmed unseen.
    #[test]
    fn an_edge_drag_releases_on_the_clips_it_showed() {
        let (mut app, seq) = demo();
        let items = &seq.video_tracks[0].items;
        let (grabbed, late) = (items[0].clone(), items.last().unwrap().clone());
        app.session.state.selection = vec![grabbed.id];
        let edit = ClipEdit::Trim { clip: fw_clip(grabbed.id), edge: ClipEdge::Out, kind: TrimKind::Trim, delta: Tick(-TICKS_PER_SECOND / 5), linked: false };
        let ctx = egui::Context::default();
        let id = GestureId::new(1);
        super::super::edits::apply(&mut app, &ctx, vec![TimelineEdit::Clip(EditEvent::update(id, edit.clone()))]);
        app.session.state.selection.push(late.id);
        super::super::edits::apply(&mut app, &ctx, vec![TimelineEdit::Clip(EditEvent::commit(id, craft::behavior::Mixed::Same(edit.clone()), edit))]);
        let end = |id: ClipId| app.session.active_sequence().unwrap().find_item(id).unwrap().1.end();
        assert!(end(grabbed.id) < grabbed.end(), "premise: the release trimmed the grabbed clip");
        assert_eq!(end(late.id), late.end(), "a clip the drag never showed changing");
    }

    /// With Option held only the side grabbed is trimmed: another clip of its own link stays, even selected and on the
    /// same kind of track.
    #[test]
    fn an_option_drag_leaves_the_rest_of_the_grabbed_link_even_when_selected() {
        let (mut app, seq) = demo();
        let audio: Vec<TrackItem> = seq.audio_tracks.iter().flat_map(|t| t.items.iter().cloned()).collect();
        let grabbed = audio.iter().find(|i| i.link.is_some()).unwrap().clone();
        let other = audio.iter().find(|i| i.link != grabbed.link).unwrap().id;
        let q = std::sync::Arc::make_mut(&mut app.session.project).sequence_mut(app.session.state.active_sequence.unwrap()).unwrap();
        // a second sound of the same link, as a stereo pair has
        q.audio_tracks.iter_mut().flat_map(|t| t.items.iter_mut()).find(|i| i.id == other).unwrap().link = grabbed.link;
        app.session.state.selection = vec![grabbed.id, other];
        let (clips, _) = edge_drag(&app, grabbed.id, ClipEdge::Out, Tick(TICKS_PER_SECOND / 10), false);
        assert_eq!((clips.trimmed, clips.kept), (vec![grabbed.id], vec![other]));
    }

    /// Another selected clip of the grabbed clip's link is not trimmed with Option held, and never gives way either: the
    /// edge stops where it begins, while the drag shows it and on release, even if it was deselected in between.
    #[test]
    fn an_option_drag_never_goes_over_a_selected_clip_of_the_same_link() {
        for (grabbed_selected, deselected) in [(true, false), (true, true), (false, false)] {
            let (mut app, _) = demo();
            let seq_id = app.session.state.active_sequence.unwrap();
            let room = Tick(app.session.sequence_rate().frame_duration().0 * 5);
            let items = &mut std::sync::Arc::make_mut(&mut app.session.project).sequence_mut(seq_id).unwrap().video_tracks[0].items;
            // room for the edge after the first clip, whose media goes on, up to the second clip of its link
            items[0].duration = Tick(items[0].duration.0 / 4);
            items[1].start = items[0].end() + room;
            items[0].link = Some(9_000_001);
            items[1].link = items[0].link;
            let (grabbed, beside) = (items[0].clone(), items[1].clone());
            app.session.state.selection = if grabbed_selected { vec![grabbed.id, beside.id] } else { vec![beside.id] };
            let pull = beside.start - grabbed.end() + Tick(TICKS_PER_SECOND / 2);
            let edit = ClipEdit::Trim { clip: fw_clip(grabbed.id), edge: ClipEdge::Out, kind: TrimKind::Trim, delta: pull, linked: false };
            let ctx = egui::Context::default();
            let id = GestureId::new(1);
            super::super::edits::apply(&mut app, &ctx, vec![TimelineEdit::Clip(EditEvent::update(id, edit.clone()))]);
            assert_eq!(app.tl.preview.span(grabbed.id).map(|(start, len, _)| start + len), Some(beside.start), "the drag shows the edge stopped");
            assert!(app.tl.preview.span(beside.id).is_none(), "and the clip beside it whole");
            if deselected {
                app.session.state.selection = vec![grabbed.id];
            }
            super::super::edits::apply(&mut app, &ctx, vec![TimelineEdit::Clip(EditEvent::commit(id, craft::behavior::Mixed::Same(edit.clone()), edit))]);
            let q = app.session.active_sequence().unwrap();
            assert_eq!(q.find_item(grabbed.id).unwrap().1.end(), beside.start, "deselected {deselected}");
            let now = q.find_item(beside.id).unwrap().1;
            assert_eq!((now.start, now.duration, now.source_in), (beside.start, beside.duration, beside.source_in), "deselected {deselected}");
        }
    }

    /// A clip of the set on a locked track is not trimmed, so the clip after it holds no edge.
    #[test]
    fn a_locked_partner_holds_no_edge_drag() {
        let (mut app, seq) = demo();
        let stick = Tick::from_seconds_f64(STICK / app.ui.timeline.time.points_per_second);
        let next_after = |items: &[TrackItem], it: &TrackItem| items.iter().filter(|o| o.start >= it.end()).map(|o| o.start).min();
        // a picture with its sound, the sound followed by another clip on its track
        let (picture, sound, track) = seq
            .video_tracks
            .iter()
            .flat_map(|t| &t.items)
            .filter(|v| v.link.is_some())
            .find_map(|v| {
                let (t, a) = seq.audio_tracks.iter().enumerate().find_map(|(n, t)| t.items.iter().find(|a| a.link == v.link).map(|a| (n, a)))?;
                next_after(&seq.audio_tracks[t].items, a).map(|_| (v.clone(), a.clone(), t))
            })
            .expect("the demo has a linked sound with a clip after it");
        let seq_id = app.session.state.active_sequence.unwrap();
        // the sound a second shorter: its next clip is reached a second after the picture's
        let short = Tick(TICKS_PER_SECOND);
        {
            let q = std::sync::Arc::make_mut(&mut app.session.project).sequence_mut(seq_id).unwrap();
            q.audio_tracks[track].items.iter_mut().find(|i| i.id == sound.id).unwrap().duration = sound.duration - short;
        }
        let room = next_after(&seq.audio_tracks[track].items, &sound).unwrap() - (sound.end() - short);
        let pull = room + Tick(stick.0 / 2);
        app.session.state.selection = vec![picture.id, sound.id];
        let (_, held) = edge_drag(&app, picture.id, ClipEdge::Out, pull, true);
        assert_eq!(held, room, "premise: the sound's next clip holds the drag");
        std::sync::Arc::make_mut(&mut app.session.project).sequence_mut(seq_id).unwrap().audio_tracks[track].locked = true;
        let (_, free) = edge_drag(&app, picture.id, ClipEdge::Out, pull, true);
        assert_ne!(free, room, "a locked sound holds nothing");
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
