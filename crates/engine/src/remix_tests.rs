//! Tests of [`crate::remix`]: Clip ▸ Remix on generated rhythmic music (120 BPM, 16 bars, 32 s).

use std::sync::Arc;

use filmcraft_audio_dsp::remix as dsp;
use filmcraft_project::{ClipId, TrackItem};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use super::*;

const SR: u32 = 48_000;

/// Generated music (stereo planar) and its analysis.
fn music() -> (Vec<Vec<f32>>, dsp::Analysis) {
    let (m, _) = dsp::test_music(SR, 120.0, 16, 3);
    let refs: Vec<&[f32]> = m.iter().map(Vec::as_slice).collect();
    let a = dsp::analyze(&refs, SR).unwrap();
    (m, a)
}

/// A session with `music` on A1 at 0 s (and optionally a second clip at `next` s), the music
/// clip selected.
fn session(m: &[Vec<f32>], next: Option<f64>) -> (Session, ClipId) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "remix", "audio": 2, "video": 1})).unwrap();
    let inter: Vec<f32> = (0..m[0].len()).flat_map(|i| [m[0][i], m[1][i]]).collect();
    let bytes: Arc<[u8]> = crate::previews::write_wav_f32(&inter, SR).into();
    let item = crate::commands::import_bytes(&mut s, "/music.wav", bytes, None).unwrap();
    let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let c = ClipId(r["clips"][0].as_u64().unwrap());
    if let Some(at) = next {
        s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": at})).unwrap();
    }
    s.execute("timeline.select", json!({"clips": [c.0]})).unwrap();
    (s, c)
}

fn item(s: &Session, c: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(c).unwrap().1.clone()
}

fn beat() -> Tick {
    Tick::from_seconds_f64(0.5)
}

/// Every cut of the report lies on a detected beat of the music.
fn assert_cuts_on_beats(r: &Value, a: &dsp::Analysis) {
    for cut in r["cuts"].as_array().unwrap() {
        for k in ["out", "in"] {
            let t = Tick(cut[k].as_i64().unwrap());
            let smp = t.to_units_floor(SR as i64);
            assert!(a.beats.contains(&smp), "cut {k} at sample {smp} is not a detected beat");
        }
    }
}

#[test]
fn menu_commands_and_disabled_reasons() {
    let (m, _) = music();
    let (mut s, c) = session(&m, None);
    let pos = |id: &str| crate::commands::command_specs().iter().position(|c| c.id == id).unwrap();
    assert!(pos("clip.remix.enable") < pos("clip.remix.properties") && pos("clip.remix.properties") < pos("clip.remix.revert"));
    let spec = crate::commands::find("clip.remix.enable").unwrap();
    assert_eq!(spec.menu, &["Clip", "Remix"]);
    // not remixed yet: properties / revert are disabled
    assert!(s.execute("clip.remix.revert", json!({})).is_err());
    assert!(s.execute("clip.remix.properties", json!({})).is_err());
    // nothing selected: enable is disabled with a reason
    s.execute("edit.deselectAll", json!({})).unwrap();
    let why = (crate::commands::find("clip.remix.enable").unwrap().enabled)(&s).unwrap_err();
    assert!(why.contains("audio clip"), "{why}");
    s.execute("timeline.select", json!({"clips": [c.0]})).unwrap();
    assert!((spec.enabled)(&s).is_ok());
    // agents must say what duration they want
    assert!(s.execute("clip.remix", json!({"clip": c.0})).is_err());
}

#[test]
fn remix_shorter_and_longer_hits_target_at_beats_with_undo() {
    let (m, a) = music();
    let (mut s, c) = session(&m, None);
    let before = item(&s, c);
    let r = s.execute("clip.remix.enable", json!({})).unwrap();
    assert_eq!(r["remixed"], true);
    let enabled = item(&s, c);
    assert!((before.duration - enabled.duration).abs() < Tick::from_units(1, SR as i64), "enable keeps the duration");
    let n0 = s.history.undo.len();
    for secs in [12.0, 20.0, 26.5, 45.0, 70.0] {
        let r = s.execute("clip.remix", json!({"seconds": secs})).unwrap();
        let d = item(&s, c).duration;
        let err = (d - Tick::from_seconds_f64(secs)).abs();
        assert!(err <= beat(), "{secs} s: off by {:.3} s", err.seconds());
        assert_eq!(Tick(r["duration"].as_i64().unwrap()), d);
        assert_cuts_on_beats(&r, &a);
        assert!(!r["cuts"].as_array().unwrap().is_empty());
        eprintln!("remix to {secs} s: {:.4} s, {} cuts, {:.1} BPM", d.seconds(), r["cuts"].as_array().unwrap().len(), r["bpm"].as_f64().unwrap());
    }
    assert_eq!(s.history.undo.len(), n0 + 5, "one undo step per remix");
    // properties: read and change the sliders (keeps the target)
    let p = s.execute("clip.remix.properties", json!({})).unwrap();
    assert_eq!(p["targetSeconds"].as_f64().unwrap(), 70.0);
    let few = s.execute("clip.remix.properties", json!({"segments": 0.0})).unwrap();
    let many = s.execute("clip.remix.properties", json!({"segments": 100.0})).unwrap();
    assert!(few["pieces"].as_array().unwrap().len() < many["pieces"].as_array().unwrap().len());
    // determinism
    let again = s.execute("clip.remix.properties", json!({"segments": 100.0})).unwrap();
    assert_eq!(again["pieces"], many["pieces"]);
    // undo / redo
    let cur = item(&s, c);
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("edit.redo", json!({})).unwrap();
    assert_eq!(item(&s, c), cur);
    // revert restores the clip exactly
    s.execute("clip.remix.revert", json!({})).unwrap();
    assert_eq!(item(&s, c), before);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(item(&s, c), cur);
}

/// A cut or a trim leaves the rest of the remixed music where it is on the timeline, and past the ends of the remix the
/// media plays on.
#[test]
fn edits_leave_remixed_music_at_its_place_on_the_timeline() {
    let (m, _) = music();
    let (mut s, c) = session(&m, None);
    let rate = s.sequence_rate();
    let frame = |seconds: f64| rate.snap(Tick::from_seconds_f64(seconds));
    let at = |t: Tick| t.to_units_floor(SR as i64) as usize;
    let trim = |s: &mut Session, edge: &str, delta: Tick| {
        s.execute("timeline.trim", json!({"clip": c.0, "edge": edge, "mode": "regular", "delta": delta.0})).unwrap();
    };
    let mix = |s: &Session| {
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 0, m[0].len(), &provider).channels.swap_remove(0)
    };
    let source = mix(&s);
    trim(&mut s, "in", frame(4.0));
    trim(&mut s, "out", -frame(4.0));
    let (start, out) = (at(item(&s, c).start), at(item(&s, c).end()));
    s.execute("clip.remix", json!({"clip": c.0, "seconds": 18.0})).unwrap();
    let (remixed, end) = (mix(&s), at(item(&s, c).end()));
    assert_ne!(remixed[start..end], source[start..end]);

    trim(&mut s, "in", frame(1.0));
    let trimmed = at(item(&s, c).start);
    let edited = mix(&s);
    assert!(edited[..trimmed].iter().all(|v| *v == 0.0) && edited[trimmed..] == remixed[trimmed..], "the head trimmed");
    trim(&mut s, "in", -frame(3.0));
    trim(&mut s, "out", frame(2.0));
    let (pulled, edited) = (at(item(&s, c).start), mix(&s));
    assert!(pulled < start && edited[pulled..start] == source[pulled..start], "the head pulled out");
    assert!(edited[start..end] == remixed[start..end], "what is between the ends");
    let more = at(item(&s, c).end()) - end;
    assert!(more > 0 && edited[end..end + more] == source[out..out + more], "the tail pulled out");

    s.execute("timeline.slip", json!({"clip": c.0, "delta": frame(1.0).0})).unwrap();
    for time in [frame(6.0), frame(19.0)] {
        s.execute("timeline.razor", json!({"time": time.0})).unwrap();
    }
    assert_eq!(s.active_sequence().unwrap().audio_tracks[0].items.len(), 3);
    assert!(mix(&s) == edited, "cut in three");
    // a crossfade over the first cut: both sides play the same there, and Constant Gain adds up to one
    s.execute("sequence.applyAudioTransition", json!({"clip": c.0, "edge": "out", "effect": "constant_gain", "frames": 24})).unwrap();
    let off = mix(&s).iter().zip(&edited).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(off < 1e-5, "crossfaded at the cut: off by {off}");
}

/// The speed and the direction of a clip do not apply to its remix, but a cut moves the In point by them.
#[test]
fn remixed_music_plays_on_after_a_cut_at_any_speed() {
    let (m, _) = music();
    for (speed, reverse) in [(200.0, false), (33.33, false), (100.0, true), (50.0, true)] {
        let (mut s, c) = session(&m, None);
        s.execute("clip.remix", json!({"clip": c.0, "seconds": 18.0})).unwrap();
        s.execute("clip.speedDuration", json!({"clips": [c.0], "speed": speed, "reverse": reverse})).unwrap();
        let mix = |s: &Session| {
            let provider = s.media.provider(s.project.clone(), s.services.clone());
            filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 0, m[0].len(), &provider).channels
        };
        let before = mix(&s);
        s.execute("timeline.razor", json!({"time": s.sequence_rate().tick_of(119).0})).unwrap();
        assert_eq!(s.active_sequence().unwrap().audio_tracks[0].items.len(), 2);
        assert!(mix(&s) == before, "at {speed} %, reversed: {reverse}");
    }
}

#[test]
fn mixed_audio_is_the_source_pieces() {
    let (m, a) = music();
    let (mut s, c) = session(&m, None);
    let r = s.execute("clip.remix", json!({"seconds": 18.0})).unwrap();
    assert_cuts_on_beats(&r, &a);
    let it = item(&s, c);
    let rm = filmcraft_render::remix::Remix::of(&it).unwrap();
    let plan = rm.plan_at(SR);
    let total = it.duration.to_units_floor(SR as i64) as usize;
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let q = s.active_sequence().unwrap();
    let mix = filmcraft_render::audio::mix_sequence(&s.project, q, 0, total, &provider);
    let mut d = 0usize;
    let mut checked = 0;
    let mut worst = 0f32;
    for p in &plan.pieces {
        for k in (plan.xfade as usize..p.len as usize - plan.xfade as usize).step_by(31) {
            let want = m[0][p.src as usize + k];
            worst = worst.max((mix.channels[0][d + k] - want).abs());
            checked += 1;
        }
        d += p.len as usize;
    }
    assert!(worst < 1e-5, "mix differs from the pieces by {worst}");
    assert!(checked > 10_000);
}

#[test]
fn overlaps_are_refused_and_noise_cannot_be_remixed() {
    let (m, _) = music();
    let (mut s, c) = session(&m, Some(40.0));
    let err = s.execute("clip.remix", json!({"seconds": 50.0})).unwrap_err().to_string();
    assert!(err.contains("room"), "{err}");
    assert!(s.execute("clip.remix", json!({"seconds": 39.0})).is_ok());
    let _ = c;
    // a steady tone has no beat
    let tone: Vec<f32> = (0..SR as usize * 20).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
    let (mut s, _) = session(&[tone.clone(), tone], None);
    let err = s.execute("clip.remix.enable", json!({})).unwrap_err().to_string();
    assert!(err.contains("beat") || err.contains("short"), "{err}");
}
