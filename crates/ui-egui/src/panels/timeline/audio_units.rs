//! Edit Audio Between Frames: audio edited in audio time units.
//!
//! While the switch is on ([`Extras::audio_between_frames`]), the clips of an audio track are dragged on the audio
//! samples of the sequence instead of its frames ([`grid`]). A picture can only start and end on a frame, so an edit
//! that takes more than audio clips is brought back to frames before it is shown or applied ([`held`]): the preview of
//! a drag and its commit read the same edit.
//!
//! [`Extras::audio_between_frames`]: crate::panels::menu_commands::Extras::audio_between_frames

use craft::timeline::{ClipEdit, TrimKind};
use filmcraft_project::{ClipId, Sequence, TrackId, TrackKind};
use filmcraft_time::{FrameRate, Tick};

use crate::FilmcraftApp;
use crate::state::Tool;

/// The grid the clips of `track` are dragged on, when that is not the frames of the sequence: its audio samples for an
/// audio track while the switch is on.
pub(super) fn grid(app: &FilmcraftApp, seq: &Sequence, track: TrackId) -> Option<FrameRate> {
    let audio = seq.track(track).is_some_and(|track| track.kind == TrackKind::Audio);
    (app.ui.extras.audio_between_frames && audio && seq.settings.sample_rate > 0).then(|| FrameRate::new(i64::from(seq.settings.sample_rate), 1))
}

/// The grid the keys Effect Controls shows are dragged on, when that is not the frames: the audio samples of the
/// sequence while the switch is on and every key a drag takes belongs to an audio clip. A drag takes the selected keys,
/// or the key it presses, which the press selects before the drag moves; with none selected yet, every clip `shown`
/// counts. A picture's keys stay on frames, so a key of a video clip among them keeps the frames for all.
pub(crate) fn key_grid(app: &FilmcraftApp, shown: &[ClipId]) -> Option<FrameRate> {
    let seq = app.session.active_sequence()?;
    let selected: Vec<ClipId> = app.ui.keyframe_selection.iter().map(|key| ClipId(key.clip)).collect();
    let taken = if selected.is_empty() { shown } else { &selected };
    let track = |clip: &ClipId| seq.find_item(*clip).map(|(track, _)| track);
    let first = track(taken.first()?)?;
    taken.iter().all(|clip| track(clip).is_some_and(|track| grid(app, seq, track).is_some())).then(|| grid(app, seq, first)).flatten()
}

/// `edit` as it is shown and applied: on frames again where it takes anything but audio clips. An edit that moves what
/// comes after it on other tracks (a ripple trim, an insert, a track select drag, a cut through all tracks) takes
/// pictures and captions with it, so it stays on frames too. An insert lands on a frame, switch on or off: it cuts every
/// sync-locked track where its first clip lands, and that clip may start between frames. A move that takes a picture
/// goes by whole frames, switch on or off: a snap onto an audio edge left between frames would put it between them.
pub(super) fn held(app: &FilmcraftApp, edit: &ClipEdit) -> ClipEdit {
    let mut edit = edit.clone();
    let Some(seq) = app.session.active_sequence() else { return edit };
    let rate = seq.settings.frame_rate;
    if let ClipEdit::Move { clips, delta, track_delta, insert: true, .. } = &mut edit {
        // the time the first moved clip lands at goes on a frame, not only the distance: a clip that starts between
        // frames would otherwise open the gap, and cut the pictures, between them
        let first = clips.iter().filter_map(|clip| seq.find_item(ClipId(clip.0))).map(|(_, item)| item.start).min();
        if (*delta != Tick::ZERO || *track_delta != 0)
            && let Some(first) = first
        {
            *delta = rate.snap_nearest(first + *delta) - first;
        }
        return edit;
    }
    let between_frames = app.ui.extras.audio_between_frames;
    let audio_only = |clips: &[ClipId]| {
        clips.iter().all(|clip| seq.find_item(*clip).and_then(|(track, _)| seq.track(track)).is_some_and(|track| track.kind == TrackKind::Audio))
    };
    let with_links = |clips: &[ClipId]| filmcraft_engine::commands::with_links(&app.session, clips);
    match &mut edit {
        // switch on or off: an audio edge left between frames while the switch was on is still a snap target once it is
        // off, and a picture snapped onto it would land between frames
        ClipEdit::Move { clips, delta, copy, .. } => {
            // a clip's group and linked partners count with it while linked selection is on, so the audio of a picture is
            // held to frames even when the drag names the audio alone; a copy (Alt) takes only what it names
            let named: Vec<ClipId> = clips.iter().map(|clip| ClipId(clip.0)).collect();
            let moved =
                if app.session.state.linked_selection && !*copy { filmcraft_engine::commands::with_groups_and_links(&app.session, &named) } else { named };
            let all_tracks = matches!(app.ui.tool, Tool::TrackSelectForward | Tool::TrackSelectBackward);
            if all_tracks || !audio_only(&moved) {
                *delta = rate.snap_nearest(*delta);
            }
        }
        // with the switch off every other edit is left as it came
        _ if !between_frames => {}
        ClipEdit::Trim { clip, kind, delta, linked, .. } => {
            let taken = if *linked { with_links(&[ClipId(clip.0)]) } else { vec![ClipId(clip.0)] };
            if matches!(kind, TrimKind::Ripple) || !audio_only(&taken) {
                *delta = rate.snap_nearest(*delta);
            }
        }
        ClipEdit::Roll { left, right, delta, .. } => {
            if !audio_only(&with_links(&[ClipId(left.0), ClipId(right.0)])) {
                *delta = rate.snap_nearest(*delta);
            }
        }
        ClipEdit::Slip { clip, delta, .. } | ClipEdit::Slide { clip, delta, .. } => {
            if !audio_only(&with_links(&[ClipId(clip.0)])) {
                *delta = rate.snap_nearest(*delta);
            }
        }
        ClipEdit::Cut { clip, at, all_tracks, .. } if *all_tracks || !audio_only(&with_links(&[ClipId(clip.0)])) => {
            *at = rate.snap_nearest(*at);
        }
        _ => {}
    }
    edit
}

#[cfg(test)]
mod tests {
    use craft::timeline::{ClipEdge, ClipId as FwClip};
    use filmcraft_project::TrackItem;

    use super::*;

    /// The demo with the switch on, its music (an audio clip with no picture) and the audio linked to its first picture.
    fn demo() -> (FilmcraftApp, TrackItem, TrackItem) {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let seq = s.active_sequence().unwrap().clone();
        let music = seq.audio_tracks.iter().flat_map(|t| &t.items).find(|i| i.name.contains("Ambient")).unwrap().clone();
        let picture = &seq.video_tracks[0].items[0];
        let linked = seq.audio_tracks[0].items.iter().find(|i| i.link.is_some() && i.link == picture.link).unwrap().clone();
        let mut app = FilmcraftApp::new(s, &egui::Context::default());
        app.ui.extras.audio_between_frames = true;
        (app, music, linked)
    }

    /// A distance of a few samples: on the audio grid of the demo, on no frame of it.
    fn fine(app: &FilmcraftApp) -> Tick {
        let settings = &app.session.active_sequence().unwrap().settings;
        let fine = FrameRate::new(i64::from(settings.sample_rate), 1).tick_of(7);
        assert_ne!(settings.frame_rate.snap_nearest(fine), fine, "premise: seven samples are no whole frame");
        fine
    }

    fn on_frames(app: &FilmcraftApp, t: Tick) -> bool {
        app.session.active_sequence().unwrap().settings.frame_rate.snap_nearest(t) == t
    }

    fn trim(clip: &TrackItem, kind: TrimKind, delta: Tick, linked: bool) -> ClipEdit {
        ClipEdit::Trim { clip: FwClip(clip.id.0), edge: ClipEdge::Out, kind, delta, linked }
    }

    fn delta_of(edit: &ClipEdit) -> Tick {
        match edit {
            ClipEdit::Trim { delta, .. } | ClipEdit::Move { delta, .. } | ClipEdit::Slip { delta, .. } => *delta,
            ClipEdit::Cut { at, .. } => *at,
            _ => panic!("an edit with no distance"),
        }
    }

    #[test]
    fn audio_tracks_alone_get_the_sample_grid_and_only_while_the_switch_is_on() {
        let (mut app, ..) = demo();
        let seq = app.session.active_sequence().unwrap().clone();
        let (video, audio) = (seq.video_tracks[0].id, seq.audio_tracks[0].id);
        assert_eq!(grid(&app, &seq, audio), Some(FrameRate::new(i64::from(seq.settings.sample_rate), 1)));
        assert_eq!(grid(&app, &seq, video), None, "a video track keeps the frames");
        app.ui.extras.audio_between_frames = false;
        assert_eq!(grid(&app, &seq, audio), None, "off: an audio track keeps the frames too");
    }

    #[test]
    fn an_edit_of_audio_alone_keeps_its_distance_and_one_that_takes_a_picture_goes_back_to_frames() {
        let (app, music, linked) = demo();
        let fine = fine(&app);
        // the music has no picture: a trim, a slip and a cut of it keep the samples
        for edit in [
            trim(&music, TrimKind::Trim, -fine, true),
            ClipEdit::Slip { clip: FwClip(music.id.0), delta: fine },
            ClipEdit::Cut { clip: FwClip(music.id.0), at: music.start + fine, all_tracks: false },
            ClipEdit::Move { clips: vec![FwClip(music.id.0)], delta: fine, track_delta: 0, new_track: false, copy: false, insert: false },
        ] {
            assert_eq!(delta_of(&held(&app, &edit)), delta_of(&edit), "{edit:?} stays between frames");
        }
        // the audio of a picture goes with it, on frames; alone (Alt, unlinked) it may go between them
        assert!(on_frames(&app, delta_of(&held(&app, &trim(&linked, TrimKind::Trim, -fine, true)))), "a linked trim is on frames");
        assert_eq!(delta_of(&held(&app, &trim(&linked, TrimKind::Trim, -fine, false))), -fine, "an unlinked trim of the audio keeps the samples");
        // what moves the other tracks stays on frames, whatever clip it starts on
        for edit in [
            trim(&music, TrimKind::Ripple, -fine, true),
            ClipEdit::Cut { clip: FwClip(music.id.0), at: music.start + fine, all_tracks: true },
            ClipEdit::Move { clips: vec![FwClip(music.id.0)], delta: fine, track_delta: 0, new_track: false, copy: false, insert: true },
            ClipEdit::Move { clips: vec![FwClip(linked.id.0)], delta: fine, track_delta: 0, new_track: false, copy: false, insert: false },
        ] {
            assert!(on_frames(&app, delta_of(&held(&app, &edit))), "{edit:?} is on frames");
        }
    }

    #[test]
    fn an_insert_of_audio_that_starts_between_frames_lands_on_a_frame_switch_on_or_off() {
        let (mut app, music, _) = demo();
        let fine = fine(&app);
        let rate = app.session.active_sequence().unwrap().settings.frame_rate;
        let (track, _) = app.session.active_sequence().unwrap().find_item(music.id).unwrap();
        let moves = serde_json::json!([{"clip": music.id.0, "track": track.0, "time": (music.start + fine).0}]);
        app.session.execute("timeline.move", serde_json::json!({"moves": moves, "insert": false, "linked": false})).unwrap();
        let start = app.session.active_sequence().unwrap().find_item(music.id).unwrap().1.start;
        assert!(!on_frames(&app, start), "premise: the music starts between frames");
        for switch in [true, false] {
            app.ui.extras.audio_between_frames = switch;
            for asked in [rate.tick_of(-150), rate.tick_of(80), rate.tick_of(5) + fine] {
                let edit = ClipEdit::Move { clips: vec![FwClip(music.id.0)], delta: asked, track_delta: 0, new_track: false, copy: false, insert: true };
                let delta = delta_of(&held(&app, &edit));
                assert!(on_frames(&app, start + delta), "switch {switch}: an insert by {asked:?} lands at {:?}, between frames", start + delta);
                assert!(delta - asked <= rate.tick_of(1) && asked - delta <= rate.tick_of(1), "switch {switch}: {delta:?} stays within a frame of {asked:?}");
            }
        }
    }

    #[test]
    fn with_the_switch_off_an_edit_is_left_as_it_came() {
        let (mut app, music, _) = demo();
        let fine = fine(&app);
        app.ui.extras.audio_between_frames = false;
        let edit = trim(&music, TrimKind::Ripple, -fine, true);
        assert_eq!(held(&app, &edit), edit);
    }

    #[test]
    fn with_the_switch_off_a_move_that_carries_a_picture_still_lands_on_a_frame() {
        let (mut app, ..) = demo();
        let fine = fine(&app);
        app.ui.extras.audio_between_frames = false;
        let seq = app.session.active_sequence().unwrap();
        let (rate, picture) = (seq.settings.frame_rate, seq.video_tracks[0].items[0].clone());
        assert!(on_frames(&app, picture.start), "premise: the picture starts on a frame");
        // a distance off the frames comes from a snap onto an audio edge left between frames while the switch was on
        for asked in [fine, rate.tick_of(5) + fine, rate.tick_of(40) - fine] {
            let edit = ClipEdit::Move { clips: vec![FwClip(picture.id.0)], delta: asked, track_delta: 0, new_track: false, copy: false, insert: false };
            let delta = delta_of(&held(&app, &edit));
            assert!(on_frames(&app, picture.start + delta), "a move by {asked:?} lands at {:?}, between frames", picture.start + delta);
            assert!(delta - asked <= rate.tick_of(1) && asked - delta <= rate.tick_of(1), "{delta:?} stays within a frame of {asked:?}");
        }
    }
}
