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

use super::preview::carried_move;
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
        TimelineEdit::Switch { track, switch, value, exclusive, .. } => switch_track(app, *track, *switch, *value, *exclusive),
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
            let (moves, captions, delta, changes_track) = {
                let Some(seq) = app.session.active_sequence() else { return };
                let mut seen = std::collections::HashSet::new();
                let named: Vec<ClipId> = clips.iter().map(|c| ClipId(c.0)).collect();
                let carried = carried_move(app, seq, &named, *delta, *track_delta, copy, insert);
                let delta = carried.delta;
                let changes_track = carried.clips.iter().any(|&(c, to)| to.is_some() && seq.find_item(c).map(|(tid, _)| tid) != to);
                let to: std::collections::HashMap<u64, Option<TrackId>> = carried.clips.iter().map(|&(c, to)| (c.0, to)).collect();
                let ids: Vec<u64> = carried.clips.iter().map(|(c, _)| c.0).filter(|c| seen.insert(*c)).collect();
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
                        let landing = to.get(c).copied().flatten().unwrap_or(tid);
                        // A clip that stays where it is: placing it again would drop the transitions at its edges.
                        let stays = landing == tid && delta == Tick::ZERO;
                        // An insert would open a gap on its track for it too, unless the track is sync-locked: there the
                        // gap opens anyway, and the clip is placed to stay in sync.
                        let pushed = insert && seq.track(tid).is_some_and(|t| t.sync_lock);
                        if stays && !*new_track && !copy && !pushed {
                            return None;
                        }
                        let to = if *new_track { json!("new") } else { json!(landing.0) };
                        Some(json!({"clip": c, "track": to, "time": (it.start + delta).max(Tick::ZERO).0}))
                    })
                    .collect();
                (moves, caption_ids, delta, changes_track)
            };
            // held at the start, or at the outer track: nothing moves, and a copy would only replace its original
            if delta == Tick::ZERO && !*new_track && !changes_track {
                return;
            }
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
mod move_tests {
    use craft::behavior::{EditEvent, GestureId, Mixed};
    use craft::timeline::ClipId as WidgetClip;

    use super::*;

    /// The demo project with nothing selected, and a linked pair on V1 and A1.
    fn demo() -> (FilmcraftApp, ClipId, ClipId) {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        session.state.selection.clear();
        let seq = session.active_sequence().unwrap();
        let video = seq.video_tracks[0].items.iter().find(|i| i.link.is_some()).unwrap();
        let audio = seq.audio_tracks[0].items.iter().find(|i| i.link == video.link).unwrap();
        let (video, audio) = (video.id, audio.id);
        (FilmcraftApp::new(session, &egui::Context::default()), video, audio)
    }

    /// Where a clip is: its track's place among its kind, and its start.
    fn place(app: &FilmcraftApp, id: ClipId) -> (usize, Tick) {
        let seq = app.session.active_sequence().unwrap();
        let (track, item) = seq.find_item(id).unwrap();
        let index = |tracks: &[filmcraft_project::Track]| tracks.iter().position(|t| t.id == track);
        (index(&seq.video_tracks).or_else(|| index(&seq.audio_tracks)).unwrap(), item.start)
    }

    /// The commit the widget sends for a Shift drag of `id`, one track up: no selection change went before it.
    fn drag_up(app: &mut FilmcraftApp, id: ClipId, copy: bool) {
        let edit =
            ClipEdit::Move { clips: vec![WidgetClip(id.0)], delta: Tick::ZERO, origin_track: None, track_delta: 1, new_track: false, copy, insert: false };
        clip(app, &EditEvent::commit(GestureId::new(1), Mixed::Same(edit.clone()), edit));
    }

    #[test]
    fn a_dragged_clip_that_is_not_selected_still_carries_its_linked_audio() {
        let (mut app, video, audio) = demo();
        let (start_v, start_a) = (place(&app, video).1, place(&app, audio).1);
        drag_up(&mut app, video, false);
        assert_eq!(place(&app, video), (1, start_v), "video one track up, same time");
        assert_eq!(place(&app, audio), (1, start_a), "its audio goes with it");
        assert!(app.session.state.selection.is_empty(), "nothing was selected by the move");
    }

    /// The demo's linked pair with a second linked audio on A2 under the first, in a sequence whose last audio track
    /// is that one.
    fn with_two_audio_partners() -> (FilmcraftApp, ClipId, [ClipId; 2]) {
        let (mut app, video, audio) = demo();
        let second = app
            .session
            .edit_group("Set up", |session| {
                session.edit_sequence("Set up", |seq, _, _| {
                    let first = seq.audio_tracks[0].items.iter().find(|i| i.id == audio).unwrap().clone();
                    let id = ClipId(seq.all_tracks().flat_map(|t| &t.items).map(|i| i.id.0).max().unwrap() + 1);
                    seq.audio_tracks.truncate(2);
                    seq.audio_tracks[1].items = vec![filmcraft_project::TrackItem { id, ..first }];
                    Ok(id)
                })
            })
            .unwrap();
        (app, video, [audio, second])
    }

    #[test]
    fn partners_with_no_track_to_go_to_stay_on_theirs_and_none_is_lost() {
        let (mut app, video, audio) = with_two_audio_partners();
        let starts = audio.map(|a| place(&app, a));
        drag_up(&mut app, video, false);
        assert_eq!(place(&app, video).0, 1, "the video goes up");
        assert_eq!(audio.map(|a| place(&app, a)), starts, "A2 is the last track: both keep theirs, neither is overwritten");
    }

    /// Placing a clip again where it is would drop the transitions at its edges.
    #[test]
    fn a_partner_that_stays_where_it_is_keeps_its_crossfade() {
        let (mut app, video, audio) = demo();
        app.session.execute("sequence.applyAudioTransition", json!({"clip": audio.0})).unwrap();
        app.session
            .edit_sequence("Set up", |seq, _, _| {
                seq.audio_tracks.truncate(1);
                Ok(())
            })
            .unwrap();
        let sound = |app: &FilmcraftApp| app.session.active_sequence().unwrap().audio_tracks[0].clone();
        let before = sound(&app);
        assert!(!before.transitions.is_empty(), "premise: the sound has a crossfade");
        drag_up(&mut app, video, false);
        assert_eq!(place(&app, video).0, 1, "the video goes up");
        assert_eq!(sound(&app), before, "the sound has no track to go to and is left alone");
    }

    /// The clip under the pointer is no exception: a group clip on the top video track keeps it on its own track, and
    /// only its sound has one to go to.
    #[test]
    fn a_dragged_clip_its_group_holds_in_place_keeps_its_transition() {
        let (mut app, video, audio) = demo();
        app.session
            .edit_group("Set up", |session| {
                session.edit_sequence("Set up", |seq, _, _| {
                    let high = ClipId(seq.all_tracks().flat_map(|t| &t.items).map(|i| i.id.0).max().unwrap() + 1);
                    seq.video_tracks.truncate(2);
                    let low = seq.video_tracks[0].items.iter_mut().find(|i| i.id == video).unwrap();
                    low.group = Some(7);
                    let after = filmcraft_project::TrackItem { id: high, start: low.end(), link: None, ..low.clone() };
                    seq.video_tracks[1].items = vec![after];
                    seq.video_tracks[1].transitions.clear();
                    Ok(())
                })
            })
            .unwrap();
        app.session.execute("sequence.applyVideoTransition", json!({"clip": video.0})).unwrap();
        let pictures = |app: &FilmcraftApp| app.session.active_sequence().unwrap().video_tracks.clone();
        let before = pictures(&app);
        assert!(!before[0].transitions.is_empty(), "premise: the dragged clip has a transition");
        drag_up(&mut app, video, false);
        assert_eq!(place(&app, audio).0, 1, "the sound goes to the next track");
        assert!(pictures(&app) == before, "the pictures have no track to go to and are left alone");
    }

    /// Nor is a clip of the selection: the sound of a selected pair with one audio track stays on it.
    #[test]
    fn a_selected_clip_that_stays_where_it_is_keeps_its_crossfade() {
        let (mut app, video, audio) = demo();
        app.session.execute("sequence.applyAudioTransition", json!({"clip": audio.0})).unwrap();
        app.session
            .edit_sequence("Set up", |seq, _, _| {
                seq.audio_tracks.truncate(1);
                Ok(())
            })
            .unwrap();
        app.session.execute("timeline.select", json!({"clips": [video.0, audio.0]})).unwrap();
        let sound = |app: &FilmcraftApp| app.session.active_sequence().unwrap().audio_tracks[0].clone();
        let before = sound(&app);
        assert!(!before.transitions.is_empty(), "premise: the sound has a crossfade");
        let clips = vec![WidgetClip(video.0), WidgetClip(audio.0)];
        let edit = ClipEdit::Move { clips, delta: Tick::ZERO, origin_track: None, track_delta: 1, new_track: false, copy: false, insert: false };
        clip(&mut app, &EditEvent::commit(GestureId::new(1), Mixed::Same(edit.clone()), edit));
        assert_eq!(place(&app, video).0, 1, "the video goes up");
        assert!(sound(&app) == before, "the sound has no track to go to and is left alone");
    }

    /// An insert opens a gap on the tracks it places clips on and on the sync-locked ones: a partner that stays is
    /// left alone where no gap opens, and stays under its picture where one does.
    #[test]
    fn an_insert_leaves_a_partner_that_stays_under_its_picture() {
        for sync_lock in [false, true] {
            let (mut app, video, audio) = demo();
            app.session.execute("sequence.applyAudioTransition", json!({"clip": audio.0})).unwrap();
            app.session
                .edit_sequence("Set up", |seq, _, _| {
                    seq.audio_tracks.truncate(1);
                    seq.audio_tracks[0].sync_lock = sync_lock;
                    Ok(())
                })
                .unwrap();
            let sound = |app: &FilmcraftApp| app.session.active_sequence().unwrap().audio_tracks[0].clone();
            let before = sound(&app);
            let edit = ClipEdit::Move {
                clips: vec![WidgetClip(video.0)],
                delta: Tick::ZERO,
                origin_track: None,
                track_delta: 1,
                new_track: false,
                copy: false,
                insert: true,
            };
            clip(&mut app, &EditEvent::commit(GestureId::new(1), Mixed::Same(edit.clone()), edit));
            assert_eq!(place(&app, video).0, 1, "the video goes up");
            assert_eq!(place(&app, audio).1, place(&app, video).1, "the pair stays in sync (sync lock {sync_lock})");
            if !sync_lock {
                assert!(sound(&app) == before, "nothing is inserted on a track that no clip goes to");
            }
        }
    }

    /// Clips of a group go up together or not at all: the top one has no track to go to.
    #[test]
    fn a_group_at_the_top_track_keeps_its_rows() {
        let (mut app, low, _) = demo();
        let second = Tick(filmcraft_time::TICKS_PER_SECOND);
        let high = app
            .session
            .edit_group("Set up", |session| {
                session.edit_sequence("Set up", |seq, _, _| {
                    let high = ClipId(seq.all_tracks().flat_map(|t| &t.items).map(|i| i.id.0).max().unwrap() + 1);
                    let mut first = seq.video_tracks[0].items.iter().find(|i| i.id == low).unwrap().clone();
                    (first.link, first.group) = (None, Some(7));
                    let after = filmcraft_project::TrackItem { id: high, start: first.end() + second, ..first.clone() };
                    seq.video_tracks.truncate(2);
                    seq.video_tracks[0].items = vec![first];
                    seq.video_tracks[1].items = vec![after];
                    for track in &mut seq.video_tracks {
                        track.transitions.clear();
                    }
                    Ok(high)
                })
            })
            .unwrap();
        let before = app.session.active_sequence().unwrap().clone();
        drag_up(&mut app, low, false);
        assert_eq!((place(&app, low).0, place(&app, high).0), (0, 1), "one below the other, as before");
        assert!(*app.session.active_sequence().unwrap() == before);
    }

    /// A selected group dragged up with a clip already on the top track: neither goes up, or one would delete the other.
    #[test]
    fn a_selected_group_at_the_top_track_loses_no_clip() {
        for copy in [false, true] {
            let (mut app, low, _) = demo();
            let high = app
                .session
                .edit_group("Set up", |session| {
                    session.edit_sequence("Set up", |seq, _, _| {
                        let high = ClipId(seq.all_tracks().flat_map(|t| &t.items).map(|i| i.id.0).max().unwrap() + 1);
                        let mut first = seq.video_tracks[0].items.iter().find(|i| i.id == low).unwrap().clone();
                        (first.link, first.group) = (None, Some(7));
                        let above = filmcraft_project::TrackItem { id: high, ..first.clone() };
                        seq.video_tracks.truncate(2);
                        seq.video_tracks[0].items = vec![first];
                        seq.video_tracks[1].items = vec![above];
                        for track in &mut seq.video_tracks {
                            track.transitions.clear();
                        }
                        Ok(high)
                    })
                })
                .unwrap();
            app.session.execute("timeline.select", json!({"clips": [low.0, high.0]})).unwrap();
            let before = app.session.active_sequence().unwrap().clone();
            let clips = vec![WidgetClip(low.0), WidgetClip(high.0)];
            let edit = ClipEdit::Move { clips, delta: Tick::ZERO, origin_track: None, track_delta: 1, new_track: false, copy, insert: false };
            clip(&mut app, &EditEvent::commit(GestureId::new(1), Mixed::Same(edit.clone()), edit));
            assert!(*app.session.active_sequence().unwrap() == before, "both stay where they are (copy {copy})");
        }
    }

    #[test]
    fn a_partner_that_starts_earlier_holds_the_move_at_the_start_so_the_pair_stays_in_sync() {
        let (mut app, video, audio) = demo();
        // a J-cut: the sound starts one second before the picture, and the picture's start is the only one the widget sees
        let second = Tick(filmcraft_time::TICKS_PER_SECOND);
        app.session
            .edit_sequence("Set up", |seq, _, _| {
                for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks) {
                    track.items.retain(|i| i.id == video || i.id == audio);
                    for item in &mut track.items {
                        item.start = if item.id == video { second } else { Tick::ZERO };
                    }
                }
                Ok(())
            })
            .unwrap();
        let edit = ClipEdit::Move {
            clips: vec![WidgetClip(video.0)],
            delta: Tick(-second.0),
            origin_track: None,
            track_delta: 1,
            new_track: false,
            copy: false,
            insert: false,
        };
        clip(&mut app, &EditEvent::commit(GestureId::new(1), Mixed::Same(edit.clone()), edit));
        assert_eq!(place(&app, audio).1, Tick::ZERO);
        assert_eq!(place(&app, video).1, second, "still one second after its sound");
    }

    #[test]
    fn a_selected_clip_moves_exactly_what_the_widget_names() {
        let (mut app, video, audio) = demo();
        app.session.execute("timeline.select", json!({"clips": [video.0], "linked": false})).unwrap();
        drag_up(&mut app, video, false);
        assert_eq!(place(&app, video).0, 1);
        assert_eq!(place(&app, audio).0, 0, "an Alt-selected clip moves alone");
    }
}
