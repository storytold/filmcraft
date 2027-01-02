//! Tests of [`crate::beat_markers`]: Markers ▸ Detect Audio Beats on generated music (120 BPM, 32 s, a beat every half second).

use std::sync::Arc;

use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource};
use filmcraft_project::{ClipId, Marker, TrackItem};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use super::*;
use crate::remix_tests::{SR, item, music, session};

const DETECT: &str = "markers.detectBeats";

fn secs(s: f64) -> Tick {
    Tick::from_seconds_f64(s)
}

fn markers(s: &Session) -> Vec<Marker> {
    s.active_sequence().unwrap().markers.clone()
}

fn change_clip(s: &mut Session, c: ClipId, change: impl Fn(&mut TrackItem)) {
    s.edit_sequence("Change Clip", |q, _, _| {
        change(q.find_item_mut(c).unwrap().1);
        Ok(())
    })
    .unwrap();
}

/// Every marker is on a frame inside the clip, within a frame of a beat. Beats are `beat` apart, the first at the clip's start.
fn assert_on_beats(s: &Session, c: ClipId, beat: Tick) {
    let (clip, rate) = (item(s, c), s.sequence_rate());
    for m in markers(s) {
        assert_eq!(rate.snap(m.start), m.start, "{} is between frames", m.name);
        assert!(m.start >= clip.start && m.start < clip.end(), "{} is outside the clip", m.name);
        let into_beat = (m.start - clip.start).0.rem_euclid(beat.0);
        let off = Tick(into_beat.min(beat.0 - into_beat));
        assert!(off <= rate.frame_duration(), "{} is {:.3} s from a beat", m.name, off.seconds());
    }
}

/// The error of a detection that must leave the project and its history alone.
fn refusal(s: &mut Session, params: Value) -> String {
    let (project, steps) = (s.project.to_json(), s.history.undo.len());
    let error = s.execute(DETECT, params).unwrap_err().to_string();
    assert_eq!((s.project.to_json(), s.history.undo.len()), (project, steps));
    error
}

#[test]
fn every_beat_gets_a_marker_in_one_undo_step() {
    let (mut s, c) = session(&music().0, None);
    let (before, steps) = (s.project.to_json(), s.history.undo.len());
    let clip = item(&s, c);
    let r = s.execute(DETECT, json!({})).unwrap();
    let added = markers(&s);
    assert_eq!(added.len(), 64, "32 s at 120 BPM");
    assert_eq!((added[0].start, added[0].name.as_str(), added[63].name.as_str()), (Tick::ZERO, "Beat 1", "Beat 64"));
    assert_on_beats(&s, c, secs(0.5));
    assert_eq!(r["count"], 64);
    assert_eq!(r["markers"], json!(added.iter().map(|m| m.id.0).collect::<Vec<_>>()));
    assert!((r["clips"][0]["bpm"].as_f64().unwrap() - 120.0).abs() < 0.5, "{r}");
    assert_eq!(item(&s, c), clip);
    assert_eq!(s.history.undo.len(), steps + 1);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.project.to_json(), before);
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(markers(&s), added);
}

/// A deep kick on every beat and a short, sharp sound halfway between: the markers are on the kicks.
#[test]
fn soft_kicks_count_more_than_the_hats_between_them() {
    let beat = SR as usize * 6 / 10;
    let hit = |k: usize| {
        let (t, hat) = (k as f32 / SR as f32, (k + beat / 2) % beat);
        let kick = 0.8 * (-t / 0.12).exp() * (std::f32::consts::TAU * 60.0 * t).sin();
        kick + 0.15 * (-(hat as f32) / SR as f32 * 120.0).exp() * if hat % 2 == 0 { 1.0 } else { -1.0 }
    };
    let song: Vec<f32> = (0..40 * beat).map(|i| hit(i % beat)).collect();
    let (mut s, c) = session(&[song.clone(), song], None);
    let r = s.execute(DETECT, json!({})).unwrap();
    assert!(r["count"].as_u64().unwrap() >= 39, "{r}");
    assert_on_beats(&s, c, secs(0.6));
}

#[test]
fn a_trimmed_and_moved_clip_gets_markers_only_where_it_plays() {
    let (mut s, c) = session(&music().0, None);
    change_clip(&mut s, c, |it| {
        it.start = secs(5.0);
        it.source_in = secs(1.0);
        it.duration = secs(10.0);
    });
    s.execute(DETECT, json!({"clip": c.0})).unwrap();
    assert_eq!(markers(&s).len(), 20);
    assert_on_beats(&s, c, secs(0.5));
}

#[test]
fn beats_follow_speed_and_reverse() {
    for (speed, reverse) in [(0.8, false), (1.0, true), (0.9, true)] {
        let (mut s, c) = session(&music().0, None);
        change_clip(&mut s, c, |it| {
            it.speed = speed;
            it.reverse = reverse;
            it.duration = secs(20.0);
        });
        let r = s.execute(DETECT, json!({})).unwrap();
        assert!((r["clips"][0]["bpm"].as_f64().unwrap() - 120.0 * speed).abs() < 0.5, "{speed} {reverse}: {r}");
        assert!(markers(&s).len() as f64 >= 40.0 * speed - 2.0, "{speed} {reverse}: {r}");
        assert_on_beats(&s, c, secs(0.5 / speed));
    }
}

/// Effects run on the reversed sound, so an echo comes after the beat it repeats.
#[test]
fn an_echo_on_a_reversed_clip_is_marked_where_it_plays() {
    for reverse in [false, true] {
        let (mut s, c) = session(&music().0, None);
        change_clip(&mut s, c, |it| {
            it.reverse = reverse;
            it.duration = secs(20.0);
        });
        s.execute("effects.apply", json!({"clips": [c.0], "effect": "delay"})).unwrap();
        let echo = item(&s, c).effects.len() - 1;
        for (param, value) in [("delay", 0.1), ("feedback", 0.0), ("mix", 100.0)] {
            s.execute("effects.setParam", json!({"clip": c.0, "effect": echo, "param": param, "value": value})).unwrap();
        }
        s.execute(DETECT, json!({})).unwrap();
        assert!(markers(&s).len() >= 38, "{reverse}: {}", markers(&s).len());
        for m in markers(&s) {
            let after_beat = m.start.seconds().rem_euclid(0.5);
            assert!((after_beat - 0.1).abs() < 0.05, "{reverse}: {} is {after_beat:.3} s after a beat", m.name);
        }
    }
}

#[test]
fn a_remixed_clip_gets_the_beats_it_plays() {
    let (mut s, c) = session(&music().0, None);
    s.execute("clip.remix", json!({"seconds": 18.0})).unwrap();
    s.execute(DETECT, json!({})).unwrap();
    let forwards: Vec<Tick> = markers(&s).iter().map(|m| m.start).collect();
    assert!(forwards.len() >= 34, "{}", forwards.len());
    assert_on_beats(&s, c, secs(0.5));

    s.execute("edit.undo", json!({})).unwrap();
    change_clip(&mut s, c, |it| it.reverse = true);
    s.execute(DETECT, json!({})).unwrap();
    assert_eq!(markers(&s).iter().map(|m| m.start).collect::<Vec<_>>(), forwards, "a remixed clip never plays backwards");
}

#[test]
fn a_clip_that_starts_between_two_frames_keeps_its_first_beat() {
    let (mut s, c) = session(&music().0, None);
    let frame = s.sequence_rate().frame_duration();
    for part in [3, 2] {
        change_clip(&mut s, c, |it| it.start = frame * 10 + frame / part);
        s.execute(DETECT, json!({})).unwrap();
        assert_eq!(markers(&s).len(), 64);
        assert_eq!(markers(&s)[0].start, s.sequence_rate().snap_nearest(frame * 11));
        s.execute("edit.undo", json!({})).unwrap();
    }
}

#[test]
fn a_subclip_gets_the_beats_it_plays() {
    let (mut s, c) = session(&music().0, None);
    let media = item(&s, c).item;
    let sub = s.execute("clip.makeSubclip", json!({"item": media.0, "startFrame": 0, "endFrame": 240})).unwrap()["item"].clone();
    let placed = s.execute("timeline.place", json!({"item": sub, "audioTrack": "A2", "seconds": 0.0})).unwrap();
    let c = ClipId(placed["clips"][0].as_u64().unwrap());
    s.execute(DETECT, json!({"clip": c.0})).unwrap();
    assert!(markers(&s).len() >= 16, "{}", markers(&s).len());
    assert_on_beats(&s, c, secs(0.5));
}

#[test]
fn detecting_again_adds_only_the_missing_markers() {
    let (mut s, c) = session(&music().0, Some(40.0));
    s.execute("markers.add", json!({"time": secs(1.0).0, "name": "Chorus"})).unwrap();
    s.execute(DETECT, json!({})).unwrap();
    let first = markers(&s);
    assert_eq!(first.len(), 64, "63 beats and the marker that was there");
    assert!(first.iter().any(|m| m.name == "Chorus"));
    let steps = s.history.undo.len();
    assert_eq!(s.execute(DETECT, json!({"clip": c.0})).unwrap()["count"], 0);
    assert_eq!((markers(&s), s.history.undo.len()), (first, steps));

    let second = s.active_sequence().unwrap().audio_tracks[0].items[1].id;
    s.execute(DETECT, json!({"clip": second.0})).unwrap();
    let names: std::collections::HashSet<String> = markers(&s).into_iter().map(|m| m.name).collect();
    assert_eq!(names.len(), 128, "no name twice");
    assert!(names.contains("Beat 64") && names.contains("Beat 127"));
}

/// Places `sound` on `track` at `at` seconds.
fn place(s: &mut Session, name: &str, sound: &[f32], track: &str, at: f64) -> ClipId {
    let stereo: Vec<f32> = sound.iter().flat_map(|v| [*v, *v]).collect();
    let bytes: Arc<[u8]> = crate::previews::write_wav_f32(&stereo, SR).into();
    let media = crate::commands::import_bytes(s, &format!("/{name}.wav"), bytes, None).unwrap();
    let placed = s.execute("timeline.place", json!({"item": media.0, "audioTrack": track, "seconds": at})).unwrap();
    ClipId(placed["clips"][0].as_u64().unwrap())
}

fn select(s: &mut Session, clips: &[ClipId]) {
    s.execute("timeline.select", json!({"clips": clips.iter().map(|c| c.0).collect::<Vec<_>>()})).unwrap();
}

fn tone() -> Vec<f32> {
    (0..SR as usize * 20).map(|i| (i as f32 * 0.05).sin() * 0.3).collect()
}

fn messages(s: &mut Session) -> Vec<String> {
    s.drain_events().into_iter().filter_map(|e| if let crate::Event::Toast { message, .. } = e { Some(message) } else { None }).collect()
}

#[test]
fn every_selected_clip_gets_markers_in_one_undo_step() {
    let (mut s, first) = session(&music().0, Some(40.25));
    let second = s.active_sequence().unwrap().audio_tracks[0].items[1].id;
    select(&mut s, &[second, first]);
    messages(&mut s);
    let steps = s.history.undo.len();
    let r = s.execute(DETECT, json!({})).unwrap();
    assert_eq!((r["count"].as_u64(), s.history.undo.len()), (Some(128), steps + 1));
    assert_eq!((&r["clips"][0]["clip"], &r["clips"][1]["clip"], &r["skipped"]), (&json!(first.0), &json!(second.0), &json!([])));
    assert_eq!(messages(&mut s), Vec::<String>::new());
    let all = markers(&s);
    assert_eq!(all.iter().map(|m| m.name.clone()).collect::<Vec<_>>(), (1..=128).map(|n| format!("Beat {n}")).collect::<Vec<_>>());
    for (part, offset) in [(&all[..64], 0.0), (&all[64..], 40.25)] {
        for (beat, marker) in part.iter().enumerate() {
            let off = (marker.start.seconds() - offset - beat as f64 * 0.5).abs();
            assert!(off <= s.sequence_rate().frame_duration().seconds(), "{} is {off:.3} s from its beat", marker.name);
        }
    }
}

/// The tracks of one song play together: a beat gets one marker, not one of each track.
#[test]
fn clips_that_play_together_get_one_marker_a_beat() {
    let (song, _) = music();
    // 0.05 s later is more than a frame, as with a track that plays behind the beat.
    for (at, seconds, expected) in [(0.0, 32.0, 64), (0.05, 31.0, 64), (16.05, 32.0, 96)] {
        let (mut s, first) = session(&song, None);
        let second = place(&mut s, "drums", &song[0][..(seconds * f64::from(SR)) as usize], "A2", at);
        select(&mut s, &[second, first]);
        let r = s.execute(DETECT, json!({})).unwrap();
        assert!(r["count"].as_u64().unwrap().abs_diff(expected) <= 1, "at {at}: {}", r["count"]);
        let starts: Vec<Tick> = markers(&s).iter().map(|m| m.start).collect();
        assert!(starts.windows(2).all(|pair| (pair[1] - pair[0]).seconds() > 0.4), "at {at}: {starts:?}");
    }
}

/// Exported tracks of a song are as long as the song, with silence where the instrument rests.
#[test]
fn a_silent_part_of_the_first_track_hides_no_beats() {
    let (song, _) = music();
    for silent in [0..12, 12..20, 20..32] {
        let mut part = song.clone();
        for channel in &mut part {
            channel[silent.start * SR as usize..silent.end * SR as usize].fill(0.0);
        }
        let (mut s, first) = session(&part, None);
        let whole = place(&mut s, "song", &song[0], "A2", 0.0);
        select(&mut s, &[first, whole]);
        s.execute(DETECT, json!({})).unwrap();
        assert_eq!(markers(&s).len(), 64, "silent in {silent:?}");
        assert_on_beats(&s, whole, secs(0.5));
    }
}

/// Two clips that overlap in part lose no beat where the first one ends, and get none twice. The second one can play
/// a frame early or late.
#[test]
fn clips_that_overlap_in_part_keep_every_beat() {
    let (song, _) = music();
    for end in [10.0, 10.02, 10.045, 10.25] {
        for late in [-1, 0, 1] {
            let (mut s, first) = session(&song, None);
            change_clip(&mut s, first, |it| it.duration = secs(end));
            let second = place(&mut s, "drums", &song[0], "A2", 5.0);
            let frame = s.sequence_rate().frame_duration();
            change_clip(&mut s, second, |it| it.start += Tick(frame.0 * late));
            select(&mut s, &[first, second]);
            s.execute(DETECT, json!({})).unwrap();
            let starts: Vec<f64> = markers(&s).iter().map(|m| m.start.seconds()).collect();
            let case = format!("first clip ends at {end}, second {late} frames late: {starts:?}");
            assert_eq!(starts.len(), 74, "{case}");
            assert!(starts.iter().enumerate().all(|(beat, t)| (t - beat as f64 * 0.5).abs() < 0.1), "{case}");
        }
    }
}

/// A track alone, after all tracks together: its beats are marked already, some of them a frame beside.
#[test]
fn one_track_after_the_other_gets_no_double_markers() {
    let (song, _) = music();
    let (mut s, first) = session(&song, None);
    let second = place(&mut s, "drums", &song[0], "A2", 0.0);
    let frame = s.sequence_rate().frame_duration();
    change_clip(&mut s, second, |it| it.start = frame);
    select(&mut s, &[first, second]);
    let r = s.execute(DETECT, json!({})).unwrap();
    assert_eq!(r["count"], 64);
    assert_eq!(s.execute(DETECT, json!({"clip": second.0})).unwrap()["count"], 0);

    change_clip(&mut s, second, |it| it.start = secs(0.25));
    assert_eq!(s.execute(DETECT, json!({"clip": second.0})).unwrap()["count"], 64, "these are other beats");
}

/// The reply names a clip that is left out because another one plays the same beats.
#[test]
fn a_clip_inside_another_one_is_reported() {
    let (song, _) = music();
    let (mut s, first) = session(&song, None);
    let inside = place(&mut s, "drums", &song[0][..SR as usize * 10], "A2", 8.0);
    select(&mut s, &[first, inside]);
    let r = s.execute(DETECT, json!({})).unwrap();
    assert_eq!((&r["clips"][0]["clip"], r["clips"].as_array().unwrap().len()), (&json!(first.0), 1));
    assert_eq!((&r["covered"], &r["skipped"], &r["count"]), (&json!([inside.0]), &json!([]), &json!(64)));
}

/// A song that was cut in two keeps one marker a beat, wherever the cut is.
#[test]
fn a_cut_song_gets_the_markers_of_the_whole_one() {
    for cut in [10.0, 10.02, 10.04, 9.98, 10.25] {
        let (mut s, first) = session(&music().0, Some(40.0));
        let second = s.active_sequence().unwrap().audio_tracks[0].items[1].id;
        change_clip(&mut s, first, |it| it.duration = secs(cut));
        change_clip(&mut s, second, |it| (it.start, it.source_in, it.duration) = (secs(cut), secs(cut), secs(32.0 - cut)));
        select(&mut s, &[first, second]);
        s.execute(DETECT, json!({})).unwrap();
        let starts: Vec<f64> = markers(&s).iter().map(|m| m.start.seconds()).collect();
        assert_eq!(starts.len(), 64, "cut at {cut}: {starts:?}");
        let frame = s.sequence_rate().frame_duration().seconds();
        assert!(starts.iter().enumerate().all(|(beat, t)| (t - beat as f64 * 0.5).abs() <= frame), "cut at {cut}: {starts:?}");
    }
}

/// At few frames a second, beats on neighbouring frames are beats of their own.
#[test]
fn a_low_frame_rate_keeps_every_beat() {
    for (fps, expected) in [(2, 64), (3, 64), (1, 32)] {
        let (mut s, _) = session(&music().0, None);
        s.edit_sequence("Change Rate", |q, _, _| {
            q.settings.frame_rate = FrameRate::new(fps, 1);
            Ok(())
        })
        .unwrap();
        let r = s.execute(DETECT, json!({})).unwrap();
        assert_eq!(r["count"], expected, "{fps} fps");
    }
}

#[test]
fn a_selected_clip_without_beats_is_skipped_and_named() {
    let (mut s, song) = session(&music().0, None);
    for at in [0.0, 40.0] {
        let voice = place(&mut s, "voice", &tone(), "A2", at);
        select(&mut s, &[voice, song]);
        messages(&mut s);
        let r = s.execute(DETECT, json!({})).unwrap();
        assert_eq!((r["count"].as_u64(), &r["clips"][0]["clip"]), (Some(64), &json!(song.0)));
        if at > 0.0 {
            assert_eq!(r["skipped"], json!([{"clip": voice.0, "reason": "no steady beat found in this clip"}]));
            let said = messages(&mut s);
            assert!(said.len() == 1 && said[0].contains("voice") && said[0].contains("no steady beat"), "{said:?}");
        }
        s.execute("edit.undo", json!({})).unwrap();
        select(&mut s, &[voice]);
        assert!(refusal(&mut s, json!({})).contains("no steady beat"));
        s.execute("edit.undo", json!({})).unwrap();
    }
}

#[test]
fn sound_without_a_beat_is_refused() {
    let tone = tone();
    for sound in [vec![0.0; SR as usize * 20], tone] {
        let (mut s, _) = session(&[sound.clone(), sound], None);
        let error = refusal(&mut s, json!({}));
        assert!(error.contains("no steady beat"), "{error}");
    }
}

#[test]
fn clips_that_cannot_be_analysed_are_refused() {
    let (mut s, c) = session(&music().0, None);
    assert!(refusal(&mut s, json!({"clip": 999_999})).contains("no such clip"));
    change_clip(&mut s, c, |it| it.duration = secs(3.0));
    assert!(refusal(&mut s, json!({})).contains("too short"));
    change_clip(&mut s, c, |it| it.duration = secs(601.0));
    assert!(refusal(&mut s, json!({})).contains("up to 10 minutes"));
    change_clip(&mut s, c, |it| (it.duration, it.speed) = (secs(20.0), 31.0));
    assert!(refusal(&mut s, json!({})).contains("up to 10 minutes"), "20 s that play more than ten minutes of media");
    change_clip(&mut s, c, |it| (it.audio_stream, it.speed) = (7, 1.0));
    change_clip(&mut s, c, |it| it.duration = secs(20.0));
    assert!(refusal(&mut s, json!({})).contains("cannot read"));
    s.execute("edit.deselectAll", json!({})).unwrap();
    assert!(refusal(&mut s, json!({})).contains("select an audio clip"));
}

#[test]
fn a_clip_of_ten_minutes_is_analysed() {
    let (mut s, c) = session(&music().0, None);
    change_clip(&mut s, c, |it| it.duration = secs(600.0));
    assert!(s.execute(DETECT, json!({})).is_ok());
}

#[test]
fn numbers_go_on_after_the_highest_one() {
    let named = |number: u64| {
        let (mut s, _) = session(&music().0, None);
        s.execute("markers.add", json!({"time": secs(0.25).0, "name": format!("Beat {number}")})).unwrap();
        s
    };
    for last in [4_294_967_296, u64::MAX - 64] {
        let mut s = named(last);
        assert_eq!(s.execute(DETECT, json!({})).unwrap()["count"], 64);
        let names: Vec<String> = markers(&s).into_iter().map(|m| m.name).collect();
        assert!(names.contains(&format!("Beat {}", last + 1)) && names.contains(&format!("Beat {}", last + 64)), "{names:?}");
    }
    assert!(refusal(&mut named(u64::MAX - 63), json!({})).contains("no numbers are left"));
}

/// Media whose sound can be read up to `readable` samples.
struct Damaged {
    whole: Arc<dyn MediaSource>,
    readable: i64,
    slate: bool,
}

impl MediaSource for Damaged {
    fn info(&self) -> &MediaInfo {
        self.whole.info()
    }
    fn is_offline_slate(&self) -> bool {
        self.slate
    }
    fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        Err(MediaError::NoStream("video"))
    }
    fn audio(&self, start: i64, frames: usize, rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        if start + frames as i64 > self.readable { Err(MediaError::NoStream("audio")) } else { self.whole.audio(start, frames, rate) }
    }
}

#[test]
fn unreadable_media_is_not_taken_for_music_without_a_beat() {
    let twenty_seconds = 20 * i64::from(SR);
    for (readable, slate, reason) in [(twenty_seconds, false, "cannot read"), (i64::MAX, true, "offline")] {
        let (mut s, c) = session(&music().0, None);
        let media = item(&s, c).item;
        let whole = s.media.full_res_source(&s.project, media, &*s.services).unwrap();
        s.media.insert(media, Arc::new(Damaged { whole, readable, slate }));
        let error = refusal(&mut s, json!({}));
        assert!(error.contains(reason), "{error}");
    }
}

/// A disabled Remix leaves its length behind, but playback reads the clip's own range again.
#[test]
fn a_disabled_remix_does_not_ask_for_sound_that_is_not_played() {
    for enabled in [true, false] {
        let (mut s, c) = session(&music().0, None);
        s.execute("clip.remix", json!({"seconds": 18.0})).unwrap();
        change_clip(&mut s, c, |it| it.effects.iter_mut().for_each(|e| e.enabled = enabled));
        let media = item(&s, c).item;
        let whole = s.media.full_res_source(&s.project, media, &*s.services).unwrap();
        s.media.insert(media, Arc::new(Damaged { whole, readable: 20 * i64::from(SR), slate: false }));
        assert_eq!(s.execute(DETECT, json!({})).is_ok(), !enabled, "enabled: {enabled}");
    }
}

#[test]
fn a_video_clip_is_refused() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let video = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    assert!(refusal(&mut s, json!({"clip": video.0})).contains("audio clip"));
}
