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
use crate::panels::keyboard::{MAX_TRACK_H, MIN_TRACK_H};
use crate::panels::mixer::{FADER_RANGE, FADER_SCALE};
use crate::panels::timeline_volume::{self, ClipLaneSpec, VolumesDrag};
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
        TimelineEdit::Switch { track, switch, value, exclusive, .. } => switch_track(app, *track, *switch, *value, *exclusive),
        TimelineEdit::Label { track, label, .. } => {
            // A `MarkerColor` is an index into `Label::ALL`.
            let name = label.and_then(|c| filmcraft_project::Label::ALL.get(c.0 as usize).map(|l| l.name())).unwrap_or("");
            exec(app, "timeline.setTrack", json!({"track": track.0, "label": name}));
        }
        // A cancelled drag goes back to the height(s) before it. Holding Shift scales both video
        // and audio tracks together by the drag delta.
        TimelineEdit::TrackHeight { track, height, from, .. } => {
            let shift = ctx.input(|i| i.modifiers.shift);
            match height {
                DragEvent::Begin(h) => {
                    if shift {
                        let initial = (app.ui.timeline.video_track_h, app.ui.timeline.audio_track_h);
                        app.tl.all_tracks_drag = Some(initial);
                        let d = *h - *from;
                        app.ui.timeline.video_track_h = (initial.0 + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
                        app.ui.timeline.audio_track_h = (initial.1 + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
                    } else {
                        app.tl.all_tracks_drag = None;
                        set_track_half_height(app, TrackId(track.0), *h);
                    }
                }
                DragEvent::Update(h) => {
                    if let Some((v0, a0)) = app.tl.all_tracks_drag {
                        let d = *h - *from;
                        app.ui.timeline.video_track_h = (v0 + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
                        app.ui.timeline.audio_track_h = (a0 + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
                    } else {
                        set_track_half_height(app, TrackId(track.0), *h);
                    }
                }
                DragEvent::Commit(h) => {
                    if let Some((v0, a0)) = app.tl.all_tracks_drag.take() {
                        let d = *h - *from;
                        app.ui.timeline.video_track_h = (v0 + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
                        app.ui.timeline.audio_track_h = (a0 + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
                    } else {
                        set_track_half_height(app, TrackId(track.0), *h);
                    }
                }
                DragEvent::Set(h) => {
                    app.tl.all_tracks_drag = None;
                    if shift {
                        let d = *h - *from;
                        app.ui.timeline.video_track_h = (app.ui.timeline.video_track_h + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
                        app.ui.timeline.audio_track_h = (app.ui.timeline.audio_track_h + d).clamp(MIN_TRACK_H, MAX_TRACK_H);
                    } else {
                        set_track_half_height(app, TrackId(track.0), *h);
                    }
                }
                DragEvent::Cancel => {
                    if let Some((v0, a0)) = app.tl.all_tracks_drag.take() {
                        app.ui.timeline.video_track_h = v0;
                        app.ui.timeline.audio_track_h = a0;
                    } else {
                        set_track_half_height(app, TrackId(track.0), *from);
                    }
                }
                _ => {}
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
        TimelineEdit::Line { owner, edit, .. } => line(app, ctx, *owner, edit),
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

fn switch_track(app: &mut FilmcraftApp, track: craft::timeline::TrackId, switch: TrackSwitch, value: bool, exclusive: bool) {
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
    // Alt: this track takes the value and every other track of its kind the opposite
    let others: Vec<u64> = if exclusive {
        let kind = seq.track(TrackId(track.0)).map(|t| t.kind);
        seq.all_tracks().filter(|t| Some(t.kind) == kind && t.id.0 != track.0).map(|t| t.id.0).collect()
    } else {
        Vec::new()
    };
    exec(app, command, json!({"track": track.0, key: value}));
    for other in others {
        exec(app, command, json!({"track": other, key: !value}));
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
        && app.session.active_sequence().and_then(|seq| timeline_volume::active_lane(&app.ui.timeline, seq, ClipId(clip.0))) == Some(ClipLaneSpec::AudioVolume)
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
fn line(app: &mut FilmcraftApp, ctx: &egui::Context, owner: LineOwner, event: &EditEvent<ValueLineEdit>) {
    let clip_spec = |app: &FilmcraftApp, clip: ClipId| app.session.active_sequence().and_then(|seq| timeline_volume::active_lane(&app.ui.timeline, seq, clip));
    match (owner, event) {
        // a drag between two keyframes moves both by the change of the value under the pointer,
        // unless Cmd/Ctrl is held, in which case we insert and pull a single new keyframe at press time.
        (
            LineOwner::Clip(clip),
            EditEvent::Begin { id, before: craft::behavior::Mixed::Same(ValueLineEdit::Level { between: Some((a, b)), position, .. }), .. },
        ) => {
            if let Some(spec) = clip_spec(app, ClipId(clip.0)) {
                let adding = ctx.input(|i| i.modifiers.command || i.modifiers.ctrl);
                let press_x = ctx.input(|i| i.pointer.press_origin().or_else(|| i.pointer.interact_pos())).map(|p| p.x);
                let keys = app.session.active_sequence().and_then(|seq| seq.find_item(ClipId(clip.0))).map(|(tr, it)| {
                    if adding
                        && let (Some(axis), Some(px)) = (app.tl.axis, press_x)
                        && let Some(row) = app.tl.rows.iter().find(|r| r.track.0 == tr.0)
                    {
                        let at = axis.tick_at(px, row.lane_left).clamp(it.start, (it.end() - Tick(1)).max(it.start));
                        let mt = it.effect_time_at(at);
                        let existing = it
                            .effect(spec.effect())
                            .and_then(|e| e.param(spec.param()))
                            .and_then(|p| p.keyframes.iter().find(|k| k.time == mt))
                            .and_then(|k| k.value.as_f64());
                        return match existing {
                            Some(v) => vec![(mt, v)],
                            None => vec![(at, f64::NAN)],
                        };
                    }
                    timeline_volume::keys_at_for(it, spec, &[*a, *b])
                });
                app.line_grabs.insert(*id, (spec.value_at(*position), keys.unwrap_or_default()));
            }
        }
        // a dragged key: the media time it sits at now, which each update moves on from
        (LineOwner::Clip(clip), EditEvent::Begin { id, before: craft::behavior::Mixed::Same(ValueLineEdit::MoveKey { from, position, .. }), .. }) => {
            if let Some(spec) = clip_spec(app, ClipId(clip.0)) {
                let keys =
                    app.session.active_sequence().and_then(|seq| seq.find_item(ClipId(clip.0))).map(|(_, it)| timeline_volume::keys_at_for(it, spec, &[*from]));
                app.line_grabs.insert(*id, (spec.value_at(*position), keys.unwrap_or_default()));
            }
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
        let Some(spec) = clip_spec(app, ClipId(clip.0)) else { return };
        let Some((from, keys)) = event.id().and_then(|id| app.line_grabs.get(&id)).cloned() else { return };
        let key = gesture(format!("line:clip:{}:{}", clip.0, spec.key_suffix()));
        let delta = spec.value_at(*position) - from;
        if let [(at, level)] = keys.as_slice()
            && level.is_nan()
        {
            let value = spec.clamp(spec.value_at(*position));
            let params = json!({"clip": clip.0, "effect": spec.effect(), "param": spec.param(), "time": at.0, "value": value});
            match crate::value_edit::run(app, event, "effects.addKeyframe", params, &key) {
                Ok(_) => {
                    let mt = app.session.active_sequence().and_then(|seq| seq.find_item(ClipId(clip.0))).map(|(_, it)| it.effect_time_at(*at));
                    if let (Some(id), Some(mt)) = (event.id(), mt)
                        && let Some((_, grabbed)) = app.line_grabs.get_mut(&id)
                    {
                        *grabbed = vec![(mt, from)];
                    }
                }
                Err(error) => app.ui.status = error,
            }
            return;
        }
        for (time, level) in keys {
            let value = spec.clamp(level + delta);
            let params = json!({"clip": clip.0, "effect": spec.effect(), "param": spec.param(), "mediaTime": time.0, "value": value});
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
        let Some(spec) = clip_spec(app, ClipId(clip.0)) else { return };
        let Some((_, it)) = app.session.active_sequence().and_then(|seq| seq.find_item(ClipId(clip.0))) else { return };
        let grabbed = event.id().and_then(|id| app.line_grabs.get(&id)).and_then(|(_, keys)| keys.first().copied());
        let Some((now, _)) = grabbed.or_else(|| timeline_volume::keys_at_for(it, spec, &[*shown]).first().copied()) else { return };
        let base = json!({"clip": clip.0, "effect": spec.effect(), "param": spec.param(), "mediaTime": now.0});
        let (command, params, moved) = match edit {
            ValueLineEdit::MoveKey { to, position, .. } => {
                let to = it.moving_source_time_at(*to);
                let val = spec.value_at(*position);
                ("effects.moveKeyframe", with(base, json!({"to": to.0, "value": val})), Some((to, val)))
            }
            _ => ("effects.deleteKeyframe", base, None),
        };
        let key = gesture(format!("line:clip:{}:{}", clip.0, spec.key_suffix()));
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
            let Some(spec) = timeline_volume::active_lane(&app.ui.timeline, seq, ClipId(clip.0)) else { return };
            let base = json!({"clip": clip.0, "effect": spec.effect(), "param": spec.param()});
            let key = format!("line:clip:{}:{}", clip.0, spec.key_suffix());
            match edit {
                ValueLineEdit::Level { between: None, position, .. } => ("effects.setParam", with(base, json!({"value": spec.value_at(*position)})), key),
                ValueLineEdit::AddKey { at, position, .. } => {
                    ("effects.addKeyframe", with(base, json!({"time": at.0, "value": spec.value_at(*position)})), key)
                }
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

fn set_track_half_height(app: &mut FilmcraftApp, track: TrackId, h: f32) {
    let h = h.clamp(MIN_TRACK_H, MAX_TRACK_H);
    let video = app.session.active_sequence().and_then(|seq| seq.track(track)).map(|t| t.kind == TrackKind::Video);
    match video {
        Some(true) => app.ui.timeline.video_track_h = h,
        Some(false) => app.ui.timeline.audio_track_h = h,
        None => {}
    }
}
