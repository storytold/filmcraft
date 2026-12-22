//! The one dispatch for every `TimelineEdit` the Timeline panel reports.
//!
//! Each arm turns an edit into engine commands, so a gesture is one undo step and reproducible over the control
//! channel. Gestures with a running value go through `value_edit::run`, which owns the undo mark. Nothing is stored
//! across passes: a pass applies only the edits it received.

use craft::behavior::{ColumnWidth, EditEvent, SelectionChange};
use craft::timeline::ui::{DragEvent, LineOwner, MarkerEdit, TimelineEdit, TrackSwitch, TransitionEdit, ValueLineEdit};
use craft::timeline::{ClipEdge, ClipEdit, TrimKind};
use filmcraft_project::mixer::LANE_VOLUME;
use filmcraft_project::{ClipId, ItemKind, Sequence, TrackId, TrackKind, TransitionId};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use super::preview::shift_track;
use crate::FilmcraftApp;
use crate::dock::PanelKind;
use crate::panels::mixer::{FADER_RANGE, FADER_SCALE};
use crate::panels::timeline_volume::VolumesDrag;
use crate::state::Tool;

/// Applies the edits of one pass, in the order the user made them.
pub(crate) fn apply(app: &mut FilmcraftApp, ctx: &egui::Context, edits: Vec<TimelineEdit>) {
    app.tl.preview = app.tl.preview.next(app, &edits);
    // The lanes drew this pass before their gesture edits arrived: the clips follow the pointer from the framework's own
    // gesture, the transitions from the preview just folded. The pass runs again, with no gesture edits, to draw them together.
    if edits.iter().any(|edit| matches!(edit, TimelineEdit::Clip(_) | TimelineEdit::Line { .. })) {
        ctx.request_discard("the timeline preview follows the gesture");
    }
    for edit in &edits {
        apply_one(app, ctx, edit);
    }
}

fn apply_one(app: &mut FilmcraftApp, ctx: &egui::Context, edit: &TimelineEdit) {
    match edit {
        TimelineEdit::Clip(event) => clip(app, event),
        TimelineEdit::Playhead(event) => playhead(app, event),
        TimelineEdit::WorkArea(event) => work_area(app, event),
        TimelineEdit::MarkerSpan(event) => {
            // The strip drags in ticks; a moved start lands on a frame, as a marker added at the playhead does (#1348).
            // A start the gesture left alone (an end-handle drag) stays exactly where it was, even between frames.
            if let Some(span) = committed(event)
                && let Some(seq) = app.session.active_sequence()
            {
                let rate = seq.settings.frame_rate;
                let unmoved = seq.markers.iter().any(|m| m.id.0 == span.id.0 && m.start == span.start);
                let start = if unmoved { span.start } else { rate.snap_nearest(span.start).max(Tick::ZERO) };
                exec(app, "markers.edit", json!({"marker": span.id.0, "time": start.0, "durationFrames": rate.frame_at(span.duration)}));
            }
        }
        TimelineEdit::Marker(marker) => match marker {
            MarkerEdit::Pressed(id) => {
                let start = app.session.active_sequence().and_then(|seq| seq.markers.iter().find(|m| m.id.0 == id.0)).map(|m| m.start);
                if let Some(start) = start {
                    app.stop_for_scrub();
                    app.session.set_playhead(start.max(Tick::ZERO));
                }
            }
            MarkerEdit::Open(id) => {
                let found = app.session.active_sequence().and_then(|seq| seq.markers.iter().find(|m| m.id.0 == id.0)).cloned();
                if let Some(found) = found {
                    crate::panels::marker_properties::open(app, ctx, &found);
                }
            }
            MarkerEdit::Delete(id) => exec(app, "markers.delete", json!({"marker": id.0})),
            _ => {}
        },
        TimelineEdit::Switch { track, switch, value, exclusive, every, range, .. } => {
            let reach = match (exclusive, every, range) {
                (true, ..) => Reach::Only,
                (_, true, _) => Reach::Every,
                (.., true) => Reach::Range,
                _ => Reach::One,
            };
            switch_track(app, *track, *switch, *value, reach);
        }
        TimelineEdit::Label { track, label, .. } => {
            // A `MarkerColor` is an index into `Label::ALL`.
            let name = label.and_then(|c| filmcraft_project::Label::ALL.get(c.0 as usize).map(|l| l.name())).unwrap_or("");
            exec(app, "timeline.setTrack", json!({"track": track.0, "label": name}));
        }
        // A cancelled drag goes back to the height the track had before it.
        TimelineEdit::TrackHeight { track, height, from, .. } => {
            let shown = match height {
                DragEvent::Begin(h) | DragEvent::Update(h) | DragEvent::Commit(h) | DragEvent::Set(h) => Some(*h),
                DragEvent::Cancel => Some(*from),
                _ => None,
            };
            if let Some(h) = shown {
                let video = app.session.active_sequence().and_then(|seq| seq.track(TrackId(track.0))).map(|t| t.kind == TrackKind::Video);
                match video {
                    Some(true) => app.ui.timeline.video_track_h = h,
                    Some(false) => app.ui.timeline.audio_track_h = h,
                    None => {}
                }
            }
        }
        TimelineEdit::HeaderWidth(event) => {
            if let Some(ColumnWidth::Fixed(w)) = event.landed() {
                app.ui.timeline.header_w = *w;
            }
        }
        TimelineEdit::Divider(event) => {
            if let Some(share) = event.landed() {
                app.ui.timeline.split = *share;
            }
        }
        TimelineEdit::Select { change, unlinked, .. } => select(app, change, *unlinked),
        TimelineEdit::ContextMenu { .. } | TimelineEdit::RulerMenu { .. } | TimelineEdit::MarkerMenu { .. } => super::menus::request(app, edit),
        TimelineEdit::OpenClip(clip) => open_clip(app, *clip),
        TimelineEdit::OpenEditPoint(point) => open_clip(app, point.clip),
        TimelineEdit::MasterVolume(event) => master_volume(app, event),
        TimelineEdit::TrackAction { track, action, .. } => match action.0 {
            "voiceover" | "voiceover.settings" => crate::panels::voiceover::on_action(app, ctx, TrackId(track.0), *action),
            "keyframes" => super::menus::request(app, edit),
            _ => {}
        },
        TimelineEdit::Drop(drop) => super::drops::apply(app, ctx, drop),
        TimelineEdit::Transition(event) => transition(app, event),
        TimelineEdit::SelectTransitions(change) => match change {
            SelectionChange::Set(ids) => exec(app, "timeline.select", json!({"transitions": ids})),
            SelectionChange::Toggle(id) => exec(app, "timeline.select", json!({"transitions": [id], "toggle": true})),
            SelectionChange::Clear => exec(app, "timeline.select", json!({"transitions": []})),
            _ => {}
        },
        TimelineEdit::OpenTransition(id) => crate::panels::transition_controls::open_duration(app, ctx, TransitionId(*id)),
        TimelineEdit::EditPoint { point, add, .. } => {
            let kind = match point.kind {
                TrimKind::Ripple => "ripple",
                TrimKind::Roll => "roll",
                _ => "trim",
            };
            exec(app, "trim.selectEditPoint", json!({"clip": point.clip.0, "edge": edge_name(point.edge), "kind": kind, "add": add}));
        }
        // Empty time with no gap in it (past the last clip) picks nothing, and drops the gap picked before.
        TimelineEdit::Gap { track, at, .. } => {
            if app.session.execute("timeline.selectGap", json!({"track": track.0, "time": at.0})).is_err() {
                exec(app, "edit.deselectAll", json!({}));
            }
        }
        TimelineEdit::Line { owner, edit, .. } if volumes(app, *owner, edit, ctx.input(|i| i.modifiers.shift)) => {}
        TimelineEdit::Line { owner, edit, .. } => line(app, *owner, edit),
        _ => {}
    }
}

/// Runs one engine command; its error goes to the status line.
fn exec(app: &mut FilmcraftApp, command: &str, params: Value) {
    if let Err(e) = app.session.execute(command, params) {
        app.ui.status = e.to_string();
    }
}

/// The value a gesture ended with: a commit or a one-step set.
fn committed<T>(event: &EditEvent<T>) -> Option<&T> {
    match event {
        EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } => Some(after),
        _ => None,
    }
}

fn edge_name(edge: ClipEdge) -> &'static str {
    if edge == ClipEdge::In { "in" } else { "out" }
}

/// Whether `id` is a caption of one of the sequence's caption tracks.
fn is_caption(seq: &Sequence, id: u64) -> bool {
    seq.caption_tracks.iter().any(|t| t.captions.iter().any(|c| c.id.0 == id))
}

/// The ids split into clip ids and caption ids.
fn split_captions(seq: Option<&Sequence>, ids: impl IntoIterator<Item = u64>) -> (Vec<u64>, Vec<u64>) {
    ids.into_iter().partition(|id| !seq.is_some_and(|s| is_caption(s, *id)))
}

fn clip(app: &mut FilmcraftApp, event: &EditEvent<ClipEdit>) {
    match event {
        // a running drag is previewed, not applied
        EditEvent::Begin { .. } | EditEvent::Update { .. } | EditEvent::Cancel { .. } => {
            return;
        }
        _ => {}
    }
    let Some(edit) = committed(event) else { return };
    match edit {
        ClipEdit::Move { clips, delta, track_delta, new_track, copy, insert, .. } => {
            if *delta == Tick::ZERO && *track_delta == 0 && !*new_track {
                return;
            }
            let (copy, insert) = (*copy, *insert);
            let (moves, captions) = {
                let Some(seq) = app.session.active_sequence() else { return };
                let mut seen = std::collections::HashSet::new();
                let ids: Vec<u64> = clips.iter().map(|c| c.0).filter(|c| seen.insert(*c)).collect();
                let (clip_ids, mut caption_ids) = split_captions(Some(seq), ids);
                if matches!(app.ui.tool, Tool::TrackSelectForward | Tool::TrackSelectBackward) && !copy && !insert {
                    for c in &app.session.state.caption_selection {
                        if !caption_ids.contains(&c.0) {
                            caption_ids.push(c.0);
                        }
                    }
                }
                let moves: Vec<Value> = clip_ids
                    .iter()
                    .filter_map(|c| {
                        let (tid, it) = seq.find_item(ClipId(*c))?;
                        let to = if *new_track { json!("new") } else { json!(shift_track(seq, tid, *track_delta).unwrap_or(tid).0) };
                        Some(json!({"clip": c, "track": to, "time": (it.start + *delta).max(Tick::ZERO).0}))
                    })
                    .collect();
                (moves, caption_ids)
            };
            let copying = copy;
            if moves.is_empty() {
                if !captions.is_empty() {
                    let command = if copying { "captions.duplicate" } else { "captions.move" };
                    exec(app, command, json!({"captions": captions, "delta": delta.0}));
                }
                return;
            }
            let captions = if copying || insert { Vec::new() } else { captions };
            exec(app, "timeline.move", json!({"moves": moves, "insert": insert, "linked": false, "copy": copying, "captions": captions}));
        }
        ClipEdit::Trim { clip, edge, kind, delta, linked, .. } => {
            if *delta == Tick::ZERO {
                return;
            }
            let caption = app.session.active_sequence().is_some_and(|seq| is_caption(seq, clip.0));
            if caption {
                exec(app, "captions.trim", json!({"caption": clip.0, "edge": edge_name(*edge), "delta": delta.0}));
                return;
            }
            let edge = edge_name(*edge);
            match kind {
                TrimKind::Trim => exec(app, "timeline.trim", json!({"clip": clip.0, "edge": edge, "mode": "regular", "delta": delta.0, "linked": linked})),
                TrimKind::Ripple => exec(app, "timeline.trim", json!({"clip": clip.0, "edge": edge, "mode": "ripple", "delta": delta.0, "linked": linked})),
                TrimKind::Stretch => exec(app, "timeline.rateStretch", json!({"clip": clip.0, "edge": edge, "delta": delta.0, "linked": linked})),
                TrimKind::Remix => {
                    let duration = app.session.active_sequence().and_then(|seq| seq.find_item(ClipId(clip.0))).map(|(_, it)| it.duration + *delta);
                    if let Some(duration) = duration {
                        exec(app, "clip.remix", json!({"clip": clip.0, "duration": duration.0}));
                    }
                }
                _ => {}
            }
        }
        ClipEdit::Roll { left, right, delta, .. } => {
            if *delta != Tick::ZERO {
                exec(app, "timeline.roll", json!({"left": left.0, "right": right.0, "delta": delta.0}));
            }
        }
        ClipEdit::Slip { clip, delta, .. } => {
            if *delta != Tick::ZERO {
                exec(app, "timeline.slip", json!({"clip": clip.0, "delta": delta.0}));
            }
        }
        ClipEdit::Slide { clip, delta, .. } => {
            if *delta != Tick::ZERO {
                exec(app, "timeline.slide", json!({"clip": clip.0, "delta": delta.0}));
            }
        }
        ClipEdit::Cut { clip, at, all_tracks, .. } => {
            let caption = app.session.active_sequence().is_some_and(|seq| is_caption(seq, clip.0));
            match (caption, *all_tracks) {
                (true, true) => exec(app, "captions.split", json!({"time": at.0})),
                (true, false) => exec(app, "captions.split", json!({"caption": clip.0, "time": at.0})),
                (false, true) => exec(app, "timeline.razor", json!({"time": at.0})),
                (false, false) => exec(app, "timeline.razor", json!({"time": at.0, "clip": clip.0})),
            }
        }
        ClipEdit::Select { clips, add, .. } => {
            let mut ids: Vec<u64> = clips.iter().map(|c| c.0).collect();
            if *add {
                let state = &app.session.state;
                ids.extend(state.selection.iter().map(|c| c.0));
                ids.extend(state.caption_selection.iter().map(|c| c.0));
                ids.sort_unstable();
                ids.dedup();
            }
            set_selection(app, ids, false);
        }
        _ => {}
    }
}

/// Replaces the selection with `ids`; the caption ids go to the caption selection.
fn set_selection(app: &mut FilmcraftApp, ids: Vec<u64>, unlinked: bool) {
    let (clips, captions) = split_captions(app.session.active_sequence(), ids);
    // Each command replaces the other kind of selection (`captions.select` without `add` clears the clips), so the clips
    // go first, and the captions join them.
    if !clips.is_empty() || captions.is_empty() {
        exec(app, "timeline.select", json!({"clips": clips, "linked": !unlinked}));
    }
    if !captions.is_empty() {
        exec(app, "captions.select", json!({"captions": captions, "add": !clips.is_empty()}));
    }
}

fn select(app: &mut FilmcraftApp, change: &SelectionChange<craft::timeline::ClipId>, unlinked: bool) {
    match change {
        SelectionChange::Set(ids) => set_selection(app, ids.iter().map(|c| c.0).collect(), unlinked),
        SelectionChange::Toggle(id) => {
            let caption = app.session.active_sequence().is_some_and(|seq| is_caption(seq, id.0));
            if caption {
                exec(app, "captions.select", json!({"captions": [id.0], "add": true, "toggle": true}));
            } else {
                exec(app, "timeline.select", json!({"clips": [id.0], "toggle": true, "linked": !unlinked}));
            }
        }
        SelectionChange::Clear => exec(app, "edit.deselectAll", json!({})),
        _ => {}
    }
}

fn open_clip(app: &mut FilmcraftApp, clip: craft::timeline::ClipId) {
    let Some(seq) = app.session.active_sequence() else { return };
    if is_caption(seq, clip.0) {
        app.show_panel(PanelKind::Text);
        app.ui.text_tab = "Captions".into();
        exec(app, "captions.goTo", json!({"caption": clip.0}));
        return;
    }
    let Some((_, item)) = seq.find_item(ClipId(clip.0)) else { return };
    if app.session.project.sequence(item.item).is_some() {
        exec(app, "timeline.select", json!({"clips": [clip.0]}));
        exec(app, "sequence.revealNested", json!({}));
        return;
    }
    // graphic clips have no source to show
    let has_source = app.session.project.item(item.item).is_some_and(|i| !matches!(i.kind, ItemKind::Sequence(_) | ItemKind::Graphic { .. }));
    if has_source {
        exec(app, "source.open", json!({"clip": clip.0}));
    }
}

fn playhead(app: &mut FilmcraftApp, event: &EditEvent<Tick>) {
    match event {
        EditEvent::Begin { .. } => {
            // the Source monitor runs on its own clock; `stop_for_scrub` leaves it alone
            app.stop_source();
            app.stop_for_scrub();
        }
        EditEvent::Cancel { .. } => {
            if let Some(before) = event.landed() {
                exec(app, "playhead.set", json!({"time": before.0}));
            }
        }
        _ => {
            if let Some(t) = event.value() {
                app.stop_for_scrub();
                exec(app, "playhead.set", json!({"time": (*t).max(Tick::ZERO).0}));
            }
        }
    }
}

fn work_area(app: &mut FilmcraftApp, event: &DragEvent<craft::timeline::TimeRange>) {
    let Some(end_limit) = app.session.active_sequence().map(|seq| seq.duration()) else { return };
    let (range, clamp) = match event {
        DragEvent::Commit(r) => (r, false),
        DragEvent::Set(r) => (r, true),
        _ => return,
    };
    let (start, end) = (range.start, if clamp { range.end().min(end_limit) } else { range.end() });
    // a double click past the end of the sequence leaves the bar as it is
    if end > start {
        exec(app, "sequence.setWorkArea", json!({"start": start.0, "end": end.0}));
    }
}

fn master_volume(app: &mut FilmcraftApp, event: &EditEvent<f32>) {
    let now = app.session.playhead();
    match event {
        EditEvent::Update { value, .. } => exec(app, "mixer.touch", json!({"strip": "Mix", "lane": LANE_VOLUME, "value": value, "time": now.0})),
        EditEvent::Commit { .. } => exec(app, "mixer.release", json!({"strip": "Mix", "lane": LANE_VOLUME, "time": now.0})),
        // Escape takes the touch back, samples recorded in a running pass included, as the Track Mixer's faders do
        EditEvent::Cancel { .. } => exec(app, "mixer.release", json!({"strip": "Mix", "lane": LANE_VOLUME, "time": now.0, "cancel": true})),
        EditEvent::Set { after, .. } => exec(app, "mixer.setValue", json!({"strip": "Mix", "lane": LANE_VOLUME, "value": after})),
        _ => {}
    }
}

fn transition(app: &mut FilmcraftApp, event: &EditEvent<TransitionEdit>) {
    let Some(edit) = committed(event) else { return };
    match edit {
        TransitionEdit::Span { id, span, .. } => {
            exec(app, "sequence.setTransition", json!({"transition": id, "start": span.start.0, "duration": span.duration.0}));
        }
        TransitionEdit::Roll { id, delta, .. } => {
            if *delta == Tick::ZERO {
                return;
            }
            let ends = app
                .session
                .active_sequence()
                .and_then(|seq| seq.all_tracks().find_map(|tr| tr.transitions.iter().find(|x| x.id == TransitionId(*id))))
                .and_then(|x| Some((x.from?, x.to?)));
            if let Some((left, right)) = ends {
                exec(app, "timeline.roll", json!({"left": left.0, "right": right.0, "delta": delta.0}));
            }
        }
        _ => {}
    }
}

/// The eye or mute of one track, and its solo: the switches that decide whether it is seen or heard.
#[derive(Clone, Copy, PartialEq)]
struct Shown {
    track: u64,
    /// `None` for a submix, which only counts for its solo.
    value: Option<bool>,
    /// Always off for a video track.
    solo: bool,
}

/// The track an Alt click left as the only one on, and how the switches of its kind stood before it.
pub(crate) struct ShownOnly {
    project: std::sync::Arc<()>,
    sequence: Option<filmcraft_project::ItemId>,
    key: &'static str,
    track: u64,
    before: Vec<Shown>,
    /// The stamp of the project as the click left it. This one counts while that is the project or undo can bring it
    /// back: undo past the click, an edit that replaces what was undone or a step the history let go leaves it out.
    after: filmcraft_project::EditStamp,
}

impl ShownOnly {
    /// How late in the history the project this click left stands: the undo steps before it, or none when it is
    /// neither the project nor one undo can bring back.
    fn at(&self, session: &filmcraft_engine::Session) -> Option<usize> {
        if self.after.same(session.project.edit_stamp) {
            return Some(session.history.undo.len());
        }
        session.history.undo.iter().rposition(|step| self.after.same(step.1.edit_stamp))
    }
}

/// What an Alt click on the switch `key` of `track` makes of the tracks in `now` (`on` is the value of a track that is
/// seen or heard): only `track` on, and when it is already the only one, every track back to what it was before, or
/// all on when that is not known. With it, the state to keep for a second Alt click when this one leaves `track` the
/// only one on.
fn show_only(app: &FilmcraftApp, key: &'static str, now: &[Shown], track: u64, on: bool) -> (Vec<Shown>, Option<Vec<Shown>>) {
    // the solo of another track or of a submix silences this one, whatever the mutes say
    let only = |shown: u64| now.iter().all(|t| t.value.is_none_or(|value| (value == on) == (t.track == shown)) && (!t.solo || t.track == shown));
    let sequence = app.session.state.active_sequence;
    let project = app.session.project_instance.clone();
    let same_tracks = |kept: &ShownOnly| {
        std::sync::Arc::ptr_eq(&kept.project, &project)
            && kept.sequence == sequence
            && kept.key == key
            && kept.before.len() == now.len()
            && kept.before.iter().zip(now).all(|(a, b)| a.track == b.track)
    };
    // What the latest Alt click that the undo history still holds kept, when the tracks stand as it left them. Each one
    // stays kept: undo can bring the state it left back.
    let before = app
        .shown_only
        .iter()
        .filter(|kept| same_tracks(kept) && only(kept.track))
        .filter_map(|kept| Some((kept.at(&app.session)?, kept)))
        .max_by_key(|(at, _)| *at)
        .map(|(_, kept)| kept.before.clone());
    if only(track) {
        let then = match before {
            Some(before) if before != now => before,
            _ => now.iter().map(|t| Shown { value: t.value.map(|_| on), solo: false, ..*t }).collect(),
        };
        return (then, None);
    }
    // from one track to the next, the state before the first click is the one to go back to
    let before = before.unwrap_or_else(|| now.to_vec());
    (now.iter().map(|t| Shown { value: t.value.map(|_| (t.track == track) == on), solo: t.solo && t.track == track, ..*t }).collect(), Some(before))
}

/// Keeps `before` for the Alt click on the switch `key` of `track` that has just made the project, and lets go of
/// what was kept for clicks the history no longer holds or of another project.
fn keep_shown_only(app: &mut FilmcraftApp, key: &'static str, track: u64, before: Vec<Shown>) {
    let project = app.session.project_instance.clone();
    let session = &app.session;
    app.shown_only.retain(|kept| std::sync::Arc::ptr_eq(&kept.project, &project) && kept.at(session).is_some());
    let (sequence, after) = (app.session.state.active_sequence, app.session.project.edit_stamp);
    app.shown_only.push(ShownOnly { project, sequence, key, track, before, after });
}

/// Which tracks a click on a track switch changes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    One,
    /// Alt: the clicked track against the others of its kind.
    Only,
    /// Shift: every track of its kind.
    Every,
    /// Cmd: the tracks from the one the last Cmd-click set ([`FilmcraftApp::switch_anchor`]) to this one take the value
    /// that click gave; with no such track, this one switches and becomes it.
    Range,
}

/// A Cmd-click on the switch `switch` of `track`, in a Timeline header or the Track Mixer, asking for `value`.
pub(crate) fn switch_range(app: &mut FilmcraftApp, track: u64, switch: TrackSwitch, value: bool) {
    switch_track(app, craft::timeline::TrackId(track), switch, value, Reach::Range);
}

fn switch_track(app: &mut FilmcraftApp, track: craft::timeline::TrackId, switch: TrackSwitch, value: bool, reach: Reach) {
    // any click on a switch ends the range a Cmd-click began; only a Cmd-click that starts one names a track again
    let anchor = app.switch_anchor.take();
    let Some(seq) = app.session.active_sequence() else { return };
    if seq.caption_tracks.iter().any(|t| t.id.0 == track.0) {
        let key = match switch {
            TrackSwitch::Locked => "locked",
            TrackSwitch::Enabled => "enabled",
            _ => return,
        };
        exec(app, "captions.setTrack", json!({"track": track.0, key: value}));
        return;
    }
    let (command, key) = match switch {
        TrackSwitch::Locked => ("timeline.setTrack", "locked"),
        TrackSwitch::SyncLock => ("timeline.setTrack", "syncLock"),
        TrackSwitch::Enabled => ("timeline.setTrack", "enabled"),
        TrackSwitch::Muted => ("timeline.setTrack", "muted"),
        TrackSwitch::Solo => ("timeline.setTrack", "solo"),
        TrackSwitch::Targeted => ("timeline.setTargeting", "targeted"),
        TrackSwitch::SourcePatch => ("timeline.setTargeting", "sourcePatch"),
        _ => return,
    };
    let kind = seq.track(TrackId(track.0)).map(|t| t.kind);
    let same_kind: Vec<&filmcraft_project::Track> = seq.all_tracks().filter(|t| Some(t.kind) == kind).collect();
    // the command and its parameters for everything this click changes
    let set = |id: u64, value: bool| (command, json!({"track": id, key: value}));
    let index = |id: u64| same_kind.iter().position(|t| t.id.0 == id);
    // the tracks from the one the last Cmd-click set to this one, and the value that click gave them
    let range = match (reach, anchor) {
        (Reach::Range, Some((from, on, given))) if on == switch && switch != TrackSwitch::SourcePatch => {
            index(from).zip(index(track.0)).filter(|(a, b)| a != b).map(|(a, b)| (a.min(b)..=a.max(b), given))
        }
        _ => None,
    };
    // what an Alt click on an eye or mute keeps for a second one
    let mut keep = None;
    let changes: Vec<(&str, Value)> = match (reach, switch) {
        (Reach::Range, _) => match range {
            Some((between, given)) => same_kind[between].iter().map(|t| set(t.id.0, given)).collect(),
            None => {
                app.switch_anchor = Some((track.0, switch, value));
                vec![set(track.0, value)]
            }
        },
        // A source goes to one track only, so a source patch is never set on all of them.
        (Reach::One, _) | (Reach::Every, TrackSwitch::SourcePatch) => vec![set(track.0, value)],
        (Reach::Every, _) => same_kind.iter().map(|t| set(t.id.0, value)).collect(),
        // Not the click's value: on a mute that would mute the track that was clicked.
        (Reach::Only, TrackSwitch::Enabled | TrackSwitch::Muted) => {
            let mute = matches!(switch, TrackSwitch::Muted);
            let tracks = same_kind.iter().map(|t| Shown { track: t.id.0, value: Some(if mute { t.muted } else { t.enabled }), solo: mute && t.solo });
            let submixes = seq.submix_tracks.iter().filter(|_| mute).map(|t| Shown { track: t.id.0, value: None, solo: t.solo });
            let now: Vec<Shown> = tracks.chain(submixes).collect();
            let (then, before) = show_only(app, key, &now, track.0, !mute);
            keep = before;
            let changed = now.iter().zip(&then).flat_map(|(was, is)| {
                let value = is.value.filter(|_| was.value != is.value).map(|value| set(is.track, value));
                // the mixer's command, as a submix is no track of the Timeline
                value.into_iter().chain((was.solo != is.solo).then(|| ("mixer.setStrip", json!({"strip": is.track, "solo": is.solo}))))
            });
            changed.collect()
        }
        // this track takes the value and every other track of its kind the opposite
        (Reach::Only, _) => same_kind.iter().map(|t| set(t.id.0, if t.id.0 == track.0 { value } else { !value })).collect(),
    };
    let grouped = app.session.edit_group("Track Settings", |session| {
        for (command, params) in changes {
            session.execute(command, params)?;
        }
        Ok(())
    });
    match grouped {
        Ok(()) => {
            if let Some(before) = keep {
                keep_shown_only(app, key, track.0, before);
            }
        }
        Err(error) => app.ui.status = error.to_string(),
    }
}

/// A drag of a clip's Volume line, or of one of its keyframes, that began with Shift held (`shift`) on one of several
/// selected audio clips: their levels move together by the decibels the pointer moved, as one undo step. Whether `event`
/// is of such a drag.
fn volumes(app: &mut FilmcraftApp, owner: LineOwner, event: &EditEvent<ValueLineEdit>, shift: bool) -> bool {
    use craft::behavior::Mixed;
    let db = |position: f32| FADER_SCALE.value_at(&FADER_RANGE, f64::from(position));
    let position = |edit: &ValueLineEdit| match edit {
        ValueLineEdit::Level { position, .. } | ValueLineEdit::MoveKey { position, .. } => Some(*position),
        _ => None,
    };
    if let (LineOwner::Clip(clip), true, EditEvent::Begin { id, before: Mixed::Same(edit), .. }) = (owner, shift, event)
        && let Some(from) = position(edit)
    {
        app.volumes_drag = VolumesDrag::begin(&app.session, *id, ClipId(clip.0), db(from));
    }
    let Some(drag) = app.volumes_drag.clone().filter(|drag| event.id() == Some(drag.id)) else { return false };
    match event {
        EditEvent::Update { value, .. } => {
            let Some(to) = position(value) else { return true };
            let by = drag.change(db(to));
            let levels: Vec<Value> = drag
                .levels
                .iter()
                .map(|(clip, (time, level))| {
                    let value = (level + by).clamp(*FADER_RANGE.start(), *FADER_RANGE.end());
                    json!({"clip": clip.0, "mediaTime": time.map(|t| t.0), "value": value})
                })
                .collect();
            // a key of its own for each gesture: the first update starts a new undo step
            let key = format!("{:?}", drag.id);
            if let Err(error) = crate::value_edit::run(app, event, "effects.setVolumes", json!({"levels": levels}), &key) {
                app.ui.status = error;
            }
        }
        // the others run no command: they open, forget or revert the undo mark
        _ => {
            crate::value_edit::track(app, event);
            if !matches!(event, EditEvent::Begin { .. }) {
                app.volumes_drag = None;
            }
        }
    }
    true
}

/// A value line's gesture: the engine command that sets what the line shows, as one undo step.
fn line(app: &mut FilmcraftApp, owner: LineOwner, event: &EditEvent<ValueLineEdit>) {
    let db = |position: f32| FADER_SCALE.value_at(&FADER_RANGE, f64::from(position));
    match (owner, event) {
        // a drag between two keyframes moves both by the change of the level under the pointer
        (
            LineOwner::Clip(clip),
            EditEvent::Begin { id, before: craft::behavior::Mixed::Same(ValueLineEdit::Level { between: Some((a, b)), position, .. }), .. },
        ) => {
            let keys = app
                .session
                .active_sequence()
                .and_then(|seq| seq.find_item(ClipId(clip.0)))
                .map(|(_, it)| crate::panels::timeline_volume::keys_at(it, &[*a, *b]));
            app.line_grabs.insert(*id, (db(*position), keys.unwrap_or_default()));
        }
        // a dragged key: the media time it sits at now, which each update moves on from
        (LineOwner::Clip(clip), EditEvent::Begin { id, before: craft::behavior::Mixed::Same(ValueLineEdit::MoveKey { from, position, .. }), .. }) => {
            let keys = app
                .session
                .active_sequence()
                .and_then(|seq| seq.find_item(ClipId(clip.0)))
                .map(|(_, it)| crate::panels::timeline_volume::keys_at(it, &[*from]));
            app.line_grabs.insert(*id, (db(*position), keys.unwrap_or_default()));
        }
        // a track's segment or keyframe: the lane's keys it grabbed, at their times (sequence ticks) and values
        (
            LineOwner::Track(track),
            EditEvent::Begin {
                id,
                before:
                    craft::behavior::Mixed::Same(
                        ValueLineEdit::Level { between: Some((a, b)), position, .. } | ValueLineEdit::MoveKey { from: a @ b, position, .. },
                    ),
                ..
            },
        ) => {
            let grabbed = app.session.active_sequence().and_then(|seq| seq.track(TrackId(track.0))).map(|tr| {
                let lane = app.ui.timeline.track_lanes.get(&track.0).cloned().unwrap_or_else(|| LANE_VOLUME.to_string());
                let level = super::super::timeline_automation::denorm(tr, &lane, *position);
                let keys =
                    tr.lane_keyframes(&lane).iter().filter(|k| k.time == *a || k.time == *b).map(|k| (k.time, k.value.as_f64().unwrap_or(level))).collect();
                (level, keys)
            });
            app.line_grabs.insert(*id, grabbed.unwrap_or_default());
        }
        (_, EditEvent::Commit { id, .. } | EditEvent::Cancel { id, .. }) => {
            app.line_grabs.remove(id);
        }
        _ => {}
    }
    // Begin, Commit and Cancel run no command: they only open, forget and revert the undo mark
    let edit = event.value().filter(|_| matches!(event, EditEvent::Update { .. } | EditEvent::Set { .. }));
    let Some(edit) = edit else {
        crate::value_edit::track(app, event);
        return;
    };
    // A key of its own for each gesture: the first update starts a new undo step instead of joining the one before.
    let gesture = |key: String| event.id().map_or(key.clone(), |id| format!("{key}:{id:?}"));
    if let (LineOwner::Clip(clip), ValueLineEdit::Level { between: Some(_), position, .. }) = (owner, edit) {
        let Some((from, keys)) = event.id().and_then(|id| app.line_grabs.get(&id)).cloned() else { return };
        let key = gesture(format!("line:clip:{}", clip.0));
        let delta = db(*position) - from;
        for (time, level) in keys {
            let value = (level + delta).clamp(*FADER_RANGE.start(), *FADER_RANGE.end());
            let params = json!({"clip": clip.0, "effect": "volume", "param": "level", "mediaTime": time.0, "value": value});
            if let Err(error) = crate::value_edit::run(app, event, "effects.setKeyframe", params, &key) {
                app.ui.status = error;
                break;
            }
        }
        return;
    }
    // The engine names a clip's keyframe by its media time: the key the line shows at `from` (or `at`).
    if let LineOwner::Clip(clip) = owner
        && let ValueLineEdit::MoveKey { from: shown, .. } | ValueLineEdit::DeleteKey { at: shown, .. } = edit
    {
        let Some((_, it)) = app.session.active_sequence().and_then(|seq| seq.find_item(ClipId(clip.0))) else { return };
        let grabbed = event.id().and_then(|id| app.line_grabs.get(&id)).and_then(|(_, keys)| keys.first().copied());
        let Some((now, _)) = grabbed.or_else(|| crate::panels::timeline_volume::keys_at(it, &[*shown]).first().copied()) else { return };
        let base = json!({"clip": clip.0, "effect": "volume", "param": "level", "mediaTime": now.0});
        let (command, params, moved) = match edit {
            ValueLineEdit::MoveKey { to, position, .. } => {
                let to = it.moving_source_time_at(*to);
                ("effects.moveKeyframe", with(base, json!({"to": to.0, "value": db(*position)})), Some((to, db(*position))))
            }
            _ => ("effects.deleteKeyframe", base, None),
        };
        let key = gesture(format!("line:clip:{}", clip.0));
        match crate::value_edit::run(app, event, command, params, &key) {
            Ok(_) => {
                if let (Some(id), Some(moved)) = (event.id(), moved)
                    && let Some((_, keys)) = app.line_grabs.get_mut(&id)
                {
                    *keys = vec![moved];
                }
            }
            Err(error) => app.ui.status = error,
        }
        return;
    }
    let Some(seq) = app.session.active_sequence() else { return };
    let (command, params, key) = match owner {
        LineOwner::Clip(clip) => {
            let base = json!({"clip": clip.0, "effect": "volume", "param": "level"});
            let key = format!("line:clip:{}", clip.0);
            match edit {
                ValueLineEdit::Level { between: None, position, .. } => ("effects.setParam", with(base, json!({"value": db(*position)})), key),
                ValueLineEdit::AddKey { at, position, .. } => ("effects.addKeyframe", with(base, json!({"time": at.0, "value": db(*position)})), key),
                _ => return,
            }
        }
        LineOwner::Track(track) => {
            let Some(tr) = seq.track(TrackId(track.0)) else { return };
            let lane = app.ui.timeline.track_lanes.get(&track.0).cloned().unwrap_or_else(|| LANE_VOLUME.to_string());
            let value = |position: f32| super::super::timeline_automation::denorm(tr, &lane, position);
            // the track by its id: a name can be another strip's ("Mix", "A2")
            let base = json!({"strip": tr.id.0, "lane": lane});
            let key = format!("line:track:{}:{lane}", track.0);
            let grabbed = event.id().and_then(|id| app.line_grabs.get(&id)).cloned();
            match edit {
                ValueLineEdit::Level { between: None, position, .. } => ("mixer.setValue", with(base, json!({"value": value(*position)})), key),
                // a segment: both its keys, at their own times, move by the change of the level under the pointer
                ValueLineEdit::Level { between: Some(_), position, .. } => {
                    let Some((from, keys)) = grabbed.filter(|(_, keys)| !keys.is_empty()) else { return };
                    let delta = value(*position) - from;
                    let keys: Vec<Value> = keys.iter().map(|(time, level)| json!([time.0, level + delta])).collect();
                    ("mixer.setKeyframe", with(base, json!({"keys": keys})), key)
                }
                // a keyframe: from where the last update left it
                ValueLineEdit::MoveKey { from, to, position, .. } => {
                    let now = grabbed.and_then(|(_, keys)| keys.first().map(|k| k.0)).unwrap_or(*from);
                    let level = value(*position);
                    let params = with(base, json!({"time": now.0, "newTime": to.0, "value": level}));
                    match crate::value_edit::run(app, event, "mixer.moveKeyframe", params, &gesture(key)) {
                        Ok(moved) => {
                            if let (Some(id), Some(time)) = (event.id(), moved["time"].as_i64())
                                && let Some((_, keys)) = app.line_grabs.get_mut(&id)
                            {
                                *keys = vec![(Tick(time), level)];
                            }
                        }
                        Err(error) => app.ui.status = error,
                    }
                    return;
                }
                ValueLineEdit::AddKey { at, position, .. } => ("mixer.setKeyframe", with(base, json!({"time": at.0, "value": value(*position)})), key),
                ValueLineEdit::DeleteKey { at, .. } => ("mixer.deleteKeyframe", with(base, json!({"time": at.0})), key),
                _ => return,
            }
        }
        _ => return,
    };
    let key = gesture(key);
    if let Err(error) = crate::value_edit::run(app, event, command, params, &key) {
        app.ui.status = error;
    }
}

/// `base` with the fields of `more` added.
fn with(mut base: Value, more: Value) -> Value {
    if let (Some(base), Value::Object(more)) = (base.as_object_mut(), more) {
        base.extend(more);
    }
    base
}

#[cfg(test)]
mod switch_tests {
    use super::*;

    fn demo() -> FilmcraftApp {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        FilmcraftApp::new(session, &egui::Context::default())
    }

    /// (video output on, audio muted), bottom track first.
    fn switches(app: &FilmcraftApp) -> (Vec<bool>, Vec<bool>) {
        let seq = app.session.active_sequence().unwrap();
        (seq.video_tracks.iter().map(|t| t.enabled).collect(), seq.audio_tracks.iter().map(|t| t.muted).collect())
    }

    fn video(app: &FilmcraftApp, i: usize) -> craft::timeline::TrackId {
        craft::timeline::TrackId(app.session.active_sequence().unwrap().video_tracks[i].id.0)
    }

    fn audio(app: &FilmcraftApp, i: usize) -> craft::timeline::TrackId {
        craft::timeline::TrackId(app.session.active_sequence().unwrap().audio_tracks[i].id.0)
    }

    #[test]
    fn alt_on_a_video_eye_leaves_only_that_track_on_and_again_turns_all_on() {
        let mut app = demo();
        let before = switches(&app);
        let v2 = video(&app, 1);

        // the clicked eye was on, so the click would turn it off: with Alt it stays on
        switch_track(&mut app, v2, TrackSwitch::Enabled, false, Reach::Only);
        let now = switches(&app);
        assert!(now.0[1], "the clicked track stays on");
        assert_eq!(now.0.iter().filter(|on| **on).count(), 1, "the others are off: {:?}", now.0);
        assert_eq!(now.1, before.1, "audio untouched");

        switch_track(&mut app, v2, TrackSwitch::Enabled, false, Reach::Only);
        assert!(switches(&app).0.iter().all(|on| *on), "a second Alt click turns every video track on");

        app.session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(switches(&app).0.iter().filter(|on| **on).count(), 1, "one undo step");
    }

    #[test]
    fn alt_on_an_audio_mute_leaves_only_that_track_audible_whatever_value_the_click_carried() {
        for value in [true, false] {
            let mut app = demo();
            let before = switches(&app);
            let a2 = audio(&app, 1);

            switch_track(&mut app, a2, TrackSwitch::Muted, value, Reach::Only);
            let now = switches(&app);
            assert!(!now.1[1], "the clicked track is audible");
            assert_eq!(now.1.iter().filter(|muted| !**muted).count(), 1, "the others are muted: {:?}", now.1);
            assert_eq!(now.0, before.0, "video untouched");

            switch_track(&mut app, a2, TrackSwitch::Muted, value, Reach::Only);
            assert!(switches(&app).1.iter().all(|muted| !*muted), "a second Alt click makes every audio track audible");
        }
    }

    fn set(app: &mut FilmcraftApp, track: craft::timeline::TrackId, key: &str, value: bool) {
        app.session.execute("timeline.setTrack", json!({"track": track.0, key: value})).unwrap();
    }

    #[test]
    fn a_second_alt_click_puts_back_the_mutes_there_were_before() {
        let mut app = demo();
        let (a1, a2) = (audio(&app, 0), audio(&app, 1));
        set(&mut app, a1, "muted", true);
        let before = switches(&app);
        assert!(before.1.iter().any(|muted| !muted), "premise: one track muted, not all: {:?}", before.1);

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_ne!(switches(&app), before);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!(switches(&app), before, "the track muted before is muted again");
    }

    #[test]
    fn alt_clicks_on_one_track_after_another_still_lead_back_to_the_first_state() {
        let mut app = demo();
        let (v1, v2) = (video(&app, 0), video(&app, 1));
        set(&mut app, v1, "enabled", false);
        let before = switches(&app);

        switch_track(&mut app, v2, TrackSwitch::Enabled, false, Reach::Only);
        switch_track(&mut app, v1, TrackSwitch::Enabled, true, Reach::Only);
        let only = switches(&app).0;
        assert!(only[0] && only[1..].iter().all(|on| !on), "only V1 on: {only:?}");
        switch_track(&mut app, v1, TrackSwitch::Enabled, false, Reach::Only);
        assert_eq!(switches(&app), before, "V1 hidden again, as before the first click");
    }

    #[test]
    fn an_undone_alt_click_is_forgotten() {
        let mut app = demo();
        let (a1, a2) = (audio(&app, 0), audio(&app, 1));
        set(&mut app, a1, "muted", true);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        app.session.execute("edit.undo", json!({})).unwrap();
        set(&mut app, a1, "muted", false);
        let before = switches(&app);

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!(switches(&app), before, "the state before the last Alt click, not before the undone one");
    }

    /// A soloed track silences the others whatever their mutes say.
    #[test]
    fn alt_on_a_mute_is_heard_past_another_tracks_solo() {
        let mut app = demo();
        let (a1, a2) = (audio(&app, 0), audio(&app, 1));
        set(&mut app, a1, "solo", true);
        let solos = |app: &FilmcraftApp| app.session.active_sequence().unwrap().audio_tracks.iter().map(|t| t.solo).collect::<Vec<_>>();
        let before = (switches(&app), solos(&app));
        let steps = app.session.history.undo.len();

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert!(switches(&app).1.iter().enumerate().all(|(i, muted)| *muted == (i != 1)), "only A2 is unmuted");
        assert!(solos(&app).iter().all(|solo| !solo), "and no other track is soloed over it");
        assert_eq!(app.session.history.undo.len(), steps + 1, "one undo step");

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!((switches(&app), solos(&app)), before, "the second click puts the solo back too");
    }

    /// A soloed submix silences the tracks that do not feed it. It has no mute to change in the Timeline.
    #[test]
    fn alt_on_a_mute_is_heard_past_a_submixs_solo() {
        let mut app = demo();
        let (a1, a2) = (audio(&app, 0), audio(&app, 1));
        app.session.execute("mixer.addSubmix", json!({})).unwrap();
        app.session.execute("mixer.setStrip", json!({"strip": "S1", "solo": true, "muted": true})).unwrap();
        app.session.execute("mixer.setStrip", json!({"strip": a1.0, "output": "S1"})).unwrap();
        let submix = |app: &FilmcraftApp| app.session.active_sequence().unwrap().submix_tracks.iter().map(|t| (t.solo, t.muted)).collect::<Vec<_>>();
        assert_eq!(submix(&app), [(true, true)], "premise");
        let before = switches(&app);
        let steps = app.session.history.undo.len();

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert!(switches(&app).1.iter().enumerate().all(|(i, muted)| *muted == (i != 1)), "only A2 is unmuted");
        assert_eq!(submix(&app), [(false, true)], "the submix is not soloed over it, and keeps its own mute");
        assert_eq!(app.session.history.undo.len(), steps + 1, "one undo step");

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!((switches(&app), submix(&app)), (before, vec![(true, true)]), "the second click puts its solo back");
    }

    #[test]
    fn an_undone_second_alt_click_can_be_made_again() {
        let mut app = demo();
        let (a1, a2, a3) = (audio(&app, 0), audio(&app, 1), audio(&app, 2));
        set(&mut app, a1, "muted", true);
        let before = switches(&app);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!(switches(&app), before, "premise");
        app.session.execute("edit.undo", json!({})).unwrap();
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!(switches(&app), before, "only A2 was on again, so this puts the others back");

        // the same after undoing an Alt click on another track
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        switch_track(&mut app, a3, TrackSwitch::Muted, true, Reach::Only);
        app.session.execute("edit.undo", json!({})).unwrap();
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!(switches(&app), before);
    }

    /// With the history full, a click drops the oldest step and the number of steps stays the same.
    #[test]
    fn a_second_alt_click_puts_the_mutes_back_with_the_undo_history_full() {
        let mut app = demo();
        let (a1, a2) = (audio(&app, 0), audio(&app, 1));
        set(&mut app, a1, "muted", true);
        let before = switches(&app);
        app.session.history.limit = app.session.history.undo.len();

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!(switches(&app), before, "the track muted before is muted again");
    }

    /// A save under a new name renames the project without an undo step: what the click kept is still this one's.
    #[test]
    fn a_second_alt_click_puts_the_mutes_back_after_save_as() {
        let mut app = demo();
        let (a1, a2) = (audio(&app, 0), audio(&app, 1));
        set(&mut app, a1, "muted", true);
        let before = switches(&app);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        let (name, steps) = (app.session.project.name.clone(), app.session.history.undo.len());
        let path = std::env::temp_dir().join(format!("alt-click-save-as-{}.fcproj", std::process::id()));
        app.session.execute("file.saveAs", json!({"path": path.to_str().unwrap()})).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_ne!(app.session.project.name, name, "premise: the project took the file's name");
        assert_eq!(app.session.history.undo.len(), steps, "premise: with no undo step");

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert_eq!(switches(&app), before, "the track muted before is muted again");
    }

    /// Undo, then a plain click that leads back to the state the undone Alt click had made: that click is gone from
    /// the history, so what it kept is not used.
    #[test]
    fn an_undone_alt_click_is_forgotten_when_a_plain_click_makes_the_same_state() {
        let mut app = demo();
        let (a1, a2, a3) = (audio(&app, 0), audio(&app, 1), audio(&app, 2));
        set(&mut app, a1, "muted", true);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        let isolated = switches(&app);
        app.session.execute("edit.undo", json!({})).unwrap();
        switch_track(&mut app, a3, TrackSwitch::Muted, true, Reach::One);
        assert_eq!(switches(&app), isolated, "premise: the tracks stand as the undone Alt click left them");

        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert!(switches(&app).1.iter().all(|muted| !muted), "what was before is not known: all on");
    }

    /// Another project can have the same sequence and track ids.
    #[test]
    fn an_alt_click_in_another_project_is_not_this_ones() {
        let mut app = demo();
        let (a1, a2) = (audio(&app, 0), audio(&app, 1));
        set(&mut app, a1, "muted", true);
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        let only = switches(&app).1;

        app.session.execute("file.openDemoProject", json!({"force": true})).unwrap();
        assert_eq!((audio(&app, 0), audio(&app, 1)), (a1, a2), "premise: the same ids");
        for (i, muted) in only.iter().enumerate() {
            let track = audio(&app, i);
            set(&mut app, track, "muted", *muted);
        }
        switch_track(&mut app, a2, TrackSwitch::Muted, true, Reach::Only);
        assert!(switches(&app).1.iter().all(|muted| !muted), "what was before is not known here: all on");
    }

    #[test]
    fn shift_gives_every_track_of_the_same_kind_the_clicked_value() {
        let mut app = demo();
        let before = switches(&app);
        assert!(before.0.len() > 1 && before.1.len() > 1, "several tracks of each kind");
        let v1 = video(&app, 0);

        switch_track(&mut app, v1, TrackSwitch::Enabled, false, Reach::Every);
        let now = switches(&app);
        assert!(now.0.iter().all(|on| !on), "every video track off: {:?}", now.0);
        assert_eq!(now.1, before.1, "audio untouched");

        app.session.execute("edit.undo", json!({})).unwrap();
        assert_eq!(switches(&app), before, "one undo step");

        let a1 = audio(&app, 0);
        switch_track(&mut app, a1, TrackSwitch::Muted, true, Reach::Every);
        let now = switches(&app);
        assert!(now.1.iter().all(|muted| *muted), "every audio track muted: {:?}", now.1);
        assert_eq!(now.0, before.0, "video untouched");

        switch_track(&mut app, v1, TrackSwitch::Locked, true, Reach::Every);
        let seq = app.session.active_sequence().unwrap();
        assert!(seq.video_tracks.iter().all(|t| t.locked), "every video track locked");
        assert!(seq.audio_tracks.iter().all(|t| !t.locked), "no audio track locked");
    }

    #[test]
    fn shift_on_a_source_patch_patches_the_clicked_track() {
        let mut app = demo();
        let v1 = video(&app, 0);
        assert!(app.session.active_sequence().unwrap().video_tracks.len() > 1);
        switch_track(&mut app, v1, TrackSwitch::SourcePatch, true, Reach::Every);
        assert_eq!(app.session.targeting().video_dest, Some(TrackId(v1.0)), "one source goes to one track: the clicked one");
    }

    #[test]
    fn a_plain_click_changes_one_track() {
        let mut app = demo();
        let before = switches(&app);
        let v1 = video(&app, 0);
        switch_track(&mut app, v1, TrackSwitch::Enabled, false, Reach::One);
        let now = switches(&app);
        assert!(!now.0[0]);
        assert_eq!(now.0[1..], before.0[1..]);
    }
}
