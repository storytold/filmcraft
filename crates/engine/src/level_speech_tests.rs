//! Level Speech (`clip.levelSpeech`): every claim about a level is checked on the rendered mix,
//! and where it matters against the samples of the source file, never by reading a parameter back.

use std::sync::Arc;

use filmcraft_audio_dsp::LoudnessMeter;
use filmcraft_project::{ClipId, TrackItem};
use serde_json::{Value, json};

use super::*;
use crate::level_speech::{MAX_BOOST_DB, MAX_KEYFRAMES, MAX_RUN_S, PEAK_CEILING_DB, QUIET_CLIP_LU, SPEECH_FLOOR_LUFS};

const SR: u32 = 48_000;
const CMD: &str = "clip.levelSpeech";

/// A speech-like signal: a voiced source (gliding f0 ≈ 110–160 Hz, harmonics falling 6 dB/oct up
/// to 4 kHz) under a syllable envelope (~4.5 syllables/s), only where `active(t)`.
fn speech(secs: f64, amp: f32, active: impl Fn(f64) -> bool) -> Vec<f32> {
    let n = (secs * SR as f64) as usize;
    let mut phase = 0.0f64;
    (0..n)
        .map(|i| {
            let t = i as f64 / SR as f64;
            if !active(t) {
                return 0.0;
            }
            let f0 = 135.0 + 25.0 * (2.0 * std::f64::consts::PI * 0.7 * t).sin();
            phase += f0 / SR as f64;
            let mut v = 0.0;
            let mut k = 1;
            while k as f64 * f0 < 4000.0 {
                v += (2.0 * std::f64::consts::PI * phase * k as f64).sin() / k as f64;
                k += 1;
            }
            let syl = 0.6 - 0.4 * (2.0 * std::f64::consts::PI * 4.5 * t).cos();
            (v * syl * 0.5) as f32 * amp
        })
        .collect()
}

/// A new session with one sequence of `audio` audio tracks (`track_type` as `file.newSequence`
/// takes it: "Standard", "Mono").
fn session(audio: usize, track_type: &str) -> Session {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "level", "audio": audio, "video": 1, "trackType": track_type})).unwrap();
    s
}

/// A two-channel file with `sig` on both sides.
fn stereo_wav(sig: &[f32]) -> Arc<[u8]> {
    let inter: Vec<f32> = sig.iter().flat_map(|v| [*v, *v]).collect();
    crate::previews::write_wav_f32(&inter, SR).into()
}

/// [`session`] with the sequence's Mix named too (`mix` as `file.newSequence` takes it: "Stereo", "Mono").
fn session_mix(audio: usize, track_type: &str, mix: &str) -> Session {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "level", "audio": audio, "video": 1, "trackType": track_type, "mix": mix})).unwrap();
    s
}

/// A one-channel file.
fn mono_wav(sig: &[f32]) -> Arc<[u8]> {
    filmcraft_media::wav::write_wav16(sig, 1, SR).into()
}

/// Import `wav` and place it on `track` at `seconds`.
fn place(s: &mut Session, name: &str, wav: Arc<[u8]>, track: &str, seconds: f64) -> ClipId {
    let item = crate::commands::import_bytes(s, &format!("/{name}.wav"), wav, None).unwrap();
    let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": track, "seconds": seconds})).unwrap();
    s.execute("edit.deselectAll", json!({})).unwrap();
    ClipId(r["clips"][0].as_u64().unwrap())
}

fn item(s: &Session, c: ClipId) -> TrackItem {
    s.active_sequence().unwrap().find_item(c).unwrap().1.clone()
}

/// The full sequence mix (what plays and what an export writes) from `start_s` for `secs` seconds.
fn mix(s: &Session, start_s: f64, secs: f64) -> [Vec<f32>; 2] {
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let seq = s.active_sequence().unwrap();
    let a = (start_s * SR as f64).round() as i64;
    let n = (secs * SR as f64).round() as usize;
    let mut out = [Vec::new(), Vec::new()];
    let mut pos = a;
    while pos < a + n as i64 {
        let m = 48_000.min((a + n as i64 - pos) as usize);
        let b = filmcraft_render::audio::mix_sequence(&s.project, seq, pos, m, &provider);
        out[0].extend_from_slice(&b.channels[0]);
        out[1].extend_from_slice(&b.channels[1]);
        pos += m as i64;
    }
    out
}

/// What the Mix meter reads for a two-channel buffer.
fn lufs(x: &[Vec<f32>; 2]) -> f64 {
    let mut m = LoudnessMeter::new(SR as f64, 2);
    m.process(&[&x[0], &x[1]]);
    m.integrated()
}

/// What a one-channel meter reads for the samples of a file.
fn lufs_one(x: &[f32]) -> f64 {
    let mut m = LoudnessMeter::new(SR as f64, 1);
    m.process(&[x]);
    m.integrated()
}

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-12).log10()
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt()
}

fn rows(r: &Value) -> Vec<Value> {
    r["clips"].as_array().unwrap().clone()
}

fn row(r: &Value, c: ClipId) -> &Value {
    r["clips"].as_array().unwrap().iter().find(|x| x["clip"] == c.0).unwrap_or_else(|| panic!("no row for clip {}", c.0))
}

fn num(v: &Value, key: &str) -> f64 {
    v[key].as_f64().unwrap_or_else(|| panic!("`{key}` is not a number in {v}"))
}

/// Three sentences of very different loudness on A1 at 0, 5 and 10 s (4 s each, two-channel
/// files), placed out of order so clip ids do not follow the timeline.
fn three_sentences() -> (Session, [ClipId; 3]) {
    let mut s = session(2, "Standard");
    let loud = place(&mut s, "loud", stereo_wav(&speech(4.0, 0.9, |_| true)), "A1", 10.0);
    let quiet = place(&mut s, "quiet", stereo_wav(&speech(4.0, 0.1, |_| true)), "A1", 0.0);
    let mid = place(&mut s, "mid", stereo_wav(&speech(4.0, 0.3, |_| true)), "A1", 5.0);
    (s, [quiet, mid, loud])
}

const STARTS: [f64; 3] = [0.0, 5.0, 10.0];

#[test]
fn levelled_clips_play_at_the_target_in_the_rendered_mix() {
    let (mut s, c) = three_sentences();
    let before: Vec<f64> = STARTS.iter().map(|t| lufs(&mix(&s, *t, 4.0))).collect();
    println!("before: {before:?}");
    assert!(before[2] - before[0] > 10.0, "the fixture's clips must be far apart: {before:?}");
    let target = -20.0;
    // named out of timeline order on purpose
    let r = s.execute(CMD, json!({"clips": [c[2].0, c[0].0, c[1].0], "target": target})).unwrap();
    assert_eq!(r["changed"], 3, "{r}");
    let order: Vec<u64> = rows(&r).iter().map(|x| x["clip"].as_u64().unwrap()).collect();
    assert_eq!(order, [c[0].0, c[1].0, c[2].0], "rows come in timeline order");
    let after: Vec<f64> = STARTS.iter().map(|t| lufs(&mix(&s, *t, 4.0))).collect();
    println!("after: {after:?}");
    for (k, clip) in c.iter().enumerate() {
        let x = row(&r, *clip);
        assert!((after[k] - target).abs() <= 0.5, "clip {k} plays at {} LUFS in the mix, target {target}", after[k]);
        assert!((after[k] - num(x, "resultLufs")).abs() <= 0.5, "clip {k}: the mix reads {} LUFS, the row says {}", after[k], x["resultLufs"]);
        assert!((num(x, "measuredLufs") - before[k]).abs() <= 0.5, "clip {k}: measured {} LUFS, the mix read {} before", x["measuredLufs"], before[k]);
        assert!((item(&s, *clip).gain_db - num(x, "gainDb")).abs() < 1e-9, "clip {k}: the row's gainDb is the clip gain");
        assert!((num(x, "gainChangeDb") - (target - before[k])).abs() <= 0.5, "clip {k}: change {} dB", x["gainChangeDb"]);
    }
    let spread = after.iter().cloned().fold(f64::NEG_INFINITY, f64::max) - after.iter().cloned().fold(f64::INFINITY, f64::min);
    assert!(spread < 1.0, "the clips are within 1 LU of each other after: {after:?}");
}

/// The trap of 2026-12-07: a clip set to -3 dB played 6.02 dB under its file (a Mono track pans the
/// centre 3.01 dB down per side). So the level is compared with the samples of the source file.
#[test]
fn the_mix_plays_what_the_row_says_on_mono_and_standard_tracks() {
    let sig = speech(6.0, 0.3, |_| true);
    let src_rms = db(rms(&sig));
    let src_lufs = lufs_one(&sig);
    let target = -20.0;
    println!("source file: {src_rms:.2} dBFS RMS, {src_lufs:.2} LUFS (one channel)");

    // Case A: a one-channel file on a Mono track, Volume at -3 dB.
    let mut s = session(2, "Mono");
    let c = place(&mut s, "voice", mono_wav(&sig), "A1", 0.0);
    s.execute("effects.setVolumes", json!({"levels": [{"clip": c.0, "value": -3.0}]})).unwrap();
    let left_before = db(rms(&mix(&s, 0.0, 6.0)[0])) - src_rms;
    println!("mono track, Volume -3: each side plays {left_before:.2} dB from the file");
    assert!((left_before - -6.02).abs() <= 0.1, "the trap: Volume -3 on a Mono track plays {left_before} dB from the file, not -3");
    let dry = s.execute(CMD, json!({"clips": [c.0], "target": target, "dryRun": true})).unwrap();
    let measured = num(row(&dry, c), "measuredLufs");
    assert!((measured - (src_lufs - 3.0)).abs() <= 0.2, "Volume is counted: measured {measured} LUFS, the file reads {src_lufs}");
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target})).unwrap();
    let x = row(&r, c);
    let gain = num(x, "gainDb");
    let m = mix(&s, 0.0, 6.0);
    let left_after = db(rms(&m[0])) - src_rms;
    println!("after: gain {gain:.2} dB, each side {left_after:.2} dB from the file, mix {:.2} LUFS", lufs(&m));
    assert!(
        (left_after - (gain - 3.0 - 3.01)).abs() <= 0.2,
        "each side plays {left_after} dB from the file; clip gain {gain} - 3 (Volume) - 3.01 (Mono track)"
    );
    assert!((lufs(&m) - num(x, "resultLufs")).abs() <= 0.3, "the mix reads {} LUFS, the row says {}", lufs(&m), x["resultLufs"]);
    assert!((lufs(&m) - target).abs() <= 0.5, "the mix reads {} LUFS, target {target}", lufs(&m));

    // Case B: the same file on a Standard track, Volume at 0.
    let mut s = session(2, "Standard");
    let c = place(&mut s, "voice", mono_wav(&sig), "A1", 0.0);
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target})).unwrap();
    let x = row(&r, c);
    let gain = num(x, "gainDb");
    let m = mix(&s, 0.0, 6.0);
    let left_after = db(rms(&m[0])) - src_rms;
    println!("standard track: gain {gain:.2} dB, each side {left_after:.2} dB from the file, mix {:.2} LUFS", lufs(&m));
    assert!((left_after - gain).abs() <= 0.2, "each side plays {left_after} dB from the file, clip gain is {gain}");
    let over = lufs(&m) - num(x, "resultLufs");
    assert!(over.abs() <= 0.3, "in a stereo sequence the row reads what the Mix meter reads, on a Standard track too; the meter reads {over} LU above it");
    assert!((lufs(&m) - target).abs() <= 0.5, "the mix reads {} LUFS, target {target}", lufs(&m));
    assert_eq!(r["measuredAs"], "stereo", "{r}");
}

/// The reading goes by the sequence. In a stereo sequence a row reads what the Mix meter reads: a one-channel clip
/// that plays on both sides of a Standard track reads about 3 LU above its file. In a mono sequence a clip counts as
/// one channel: the same clip reads what its file reads.
#[test]
fn the_reading_goes_by_the_mix_of_the_sequence() {
    let sig = speech(6.0, 0.3, |_| true);
    let file = lufs_one(&sig);
    let read = |master: &str| {
        let mut s = session_mix(2, "Standard", master);
        let c = place(&mut s, "voice", mono_wav(&sig), "A1", 0.0);
        let dry = s.execute(CMD, json!({"clips": [c.0], "target": -20.0, "dryRun": true})).unwrap();
        (num(row(&dry, c), "measuredLufs"), dry["measuredAs"].as_str().unwrap_or_default().to_string(), lufs(&mix(&s, 0.0, 6.0)))
    };
    let (stereo, said, meter) = read("Stereo");
    assert_eq!(said, "stereo");
    assert!((stereo - meter).abs() <= 0.3, "stereo sequence: the row reads {stereo} LUFS, the Mix meter {meter}");
    assert!(stereo > file + 2.0, "stereo sequence: both sides count, {stereo} LUFS against the file's {file}");
    let (mono, said, _) = read("Mono");
    assert_eq!(said, "mono");
    assert!((mono - file).abs() <= 0.3, "mono sequence: the clip counts as one channel, {mono} LUFS against the file's {file}");
}

#[test]
fn dry_run_changes_nothing_and_reports_the_same_rows() {
    let (mut s, c) = three_sentences();
    let ids = json!([c[0].0, c[1].0, c[2].0]);
    let before = s.project.clone();
    let steps = s.history.undo.len();
    let dry = s.execute(CMD, json!({"clips": ids, "target": -20.0, "dryRun": true})).unwrap();
    assert!(*s.project == *before, "a dry run leaves the project as it was");
    assert_eq!(s.history.undo.len(), steps, "a dry run adds no undo step");
    assert_eq!(dry["dryRun"], true);
    assert_eq!(dry["changed"], 3);
    let real = s.execute(CMD, json!({"clips": ids, "target": -20.0})).unwrap();
    assert_eq!(real["dryRun"], false);
    assert_eq!(dry["clips"], real["clips"], "the dry run reports the rows of the real run");
    assert!(*s.project != *before, "the real run changed the project");

    // a silent clip: the dry run still answers (the dialog needs the row), the real run is refused
    let mut s = session(2, "Standard");
    let silent = place(&mut s, "silence", stereo_wav(&vec![0.0; 2 * SR as usize]), "A1", 0.0);
    let before = s.project.clone();
    let steps = s.history.undo.len();
    let dry = s.execute(CMD, json!({"clips": [silent.0], "dryRun": true})).unwrap();
    assert_eq!(dry["changed"], 0);
    let x = row(&dry, silent);
    assert_eq!(x["skipped"], "no speech found", "{x}");
    assert_eq!(num(x, "gainDb"), 0.0, "a silent clip never gets a gain: {x}");
    let e = s.execute(CMD, json!({"clips": [silent.0]})).unwrap_err();
    assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains("nothing to change")), "{e}");
    assert!(*s.project == *before, "a refused run changes nothing");
    assert_eq!(s.history.undo.len(), steps, "a refused run adds no undo step");
}

#[test]
fn one_undo_step_puts_every_clip_back() {
    let (mut s, c) = three_sentences();
    let before = s.project.clone();
    let steps = s.history.undo.len();
    s.execute(CMD, json!({"clips": [c[0].0, c[1].0, c[2].0], "target": -20.0})).unwrap();
    assert_eq!(s.history.undo.len(), steps + 1, "one run is one undo step");
    assert_eq!(s.history.undo.last().map(|u| u.0.as_str()), Some("Level Speech"));
    assert!(c.iter().all(|x| item(&s, *x).gain_db != 0.0), "every clip got a gain");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(*s.project == *before, "one undo puts every clip back");
}

#[test]
fn level_speech_refuses_what_it_cannot_do() {
    let (mut s, c) = three_sentences();
    let before = s.project.clone();
    let steps = s.history.undo.len();
    let refused = |s: &mut Session, p: Value, word: &str| {
        let e = s.execute(CMD, p.clone()).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains(word)), "{p}: expected a refusal that names `{word}`, got: {e}");
    };
    // nothing selected and nothing named; a clip id that is not in the sequence
    refused(&mut s, json!({}), "audio clips");
    refused(&mut s, json!({"clips": [987_654]}), "audio clips");
    // the target must be a number inside the allowed range
    refused(&mut s, json!({"clips": [c[0].0], "target": -3.0}), "target");
    refused(&mut s, json!({"clips": [c[0].0], "target": -41.0}), "target");
    refused(&mut s, json!({"clips": [c[0].0], "target": "x"}), "target");
    refused(&mut s, json!({"clips": [c[0].0], "target": -3.0, "dryRun": true}), "target");
    assert!(*s.project == *before, "a refused run changes nothing");
    assert_eq!(s.history.undo.len(), steps);
    // without a sequence the command is not available
    assert!(matches!(Session::default().execute(CMD, json!({})), Err(EngineError::Disabled(..))));
}

// ------------------------------------------------------------------ slice 2: what is left alone

/// Deterministic xorshift noise in [-amp, amp).
fn noise(secs: f64, amp: f32) -> Vec<f32> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..(secs * SR as f64) as usize)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (((x >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0) * amp
        })
        .collect()
}

/// What a two-channel meter reads for a file with `sig` on both sides.
fn lufs_both(sig: &[f32]) -> f64 {
    let mut m = LoudnessMeter::new(SR as f64, 2);
    m.process(&[sig, sig]);
    m.integrated()
}

fn scaled(sig: &[f32], by_db: f64) -> Vec<f32> {
    let g = 10f64.powf(by_db / 20.0) as f32;
    sig.iter().map(|v| v * g).collect()
}

fn peak_db(x: &[Vec<f32>; 2]) -> f64 {
    db(x.iter().flat_map(|c| c.iter()).fold(0.0f64, |m, v| m.max(v.abs() as f64)))
}

fn skipped(r: &Value, c: ClipId) -> &str {
    row(r, c)["skipped"].as_str().unwrap_or_else(|| panic!("clip {} was not left alone: {}", c.0, row(r, c)))
}

#[test]
fn clips_that_are_not_speech_are_left_alone() {
    let voice = speech(4.0, 0.5, |_| true);
    let voice_lufs = lufs_both(&voice);
    // room noise, its level set by measuring: far enough under the quieter sentence to count as
    // "much quieter", and clear of the floor, so it can only be left alone for that reason
    let raw = noise(4.0, 0.1);
    let room = scaled(&raw, voice_lufs - QUIET_CLIP_LU - 6.0 - lufs_both(&raw));
    let room_lufs = lufs_both(&room);
    println!("voice {voice_lufs:.2} LUFS, room noise {room_lufs:.2} LUFS");
    assert!(room_lufs > SPEECH_FLOOR_LUFS + 2.0, "fixture: the noise ({room_lufs} LUFS) must be clear of the floor");
    assert!(voice_lufs - room_lufs > QUIET_CLIP_LU + 2.0, "fixture: the noise must be much quieter than the voice");

    let mut s = session(3, "Standard");
    let one = place(&mut s, "one", stereo_wav(&voice), "A1", 0.0);
    let two = place(&mut s, "two", stereo_wav(&speech(4.0, 0.9, |_| true)), "A1", 5.0);
    let silent = place(&mut s, "silent", stereo_wav(&vec![0.0; 2 * SR as usize]), "A1", 10.0);
    let room_clip = place(&mut s, "room", stereo_wav(&room), "A1", 13.0);
    let muted = place(&mut s, "muted", stereo_wav(&voice), "A1", 18.0);
    s.execute("essentialSound.setType", json!({"clips": [muted.0], "type": "dialogue"})).unwrap();
    s.execute("essentialSound.set", json!({"clips": [muted.0], "key": "mute", "value": true})).unwrap();
    let music = place(&mut s, "music", stereo_wav(&voice), "A1", 23.0);
    s.execute("essentialSound.setType", json!({"clips": [music.0], "type": "music"})).unwrap();
    let off = place(&mut s, "off", stereo_wav(&voice), "A1", 28.0);
    s.execute("clip.enable", json!({"clips": [off.0]})).unwrap();
    assert!(!item(&s, off).enabled, "fixture: the clip is disabled");
    let gone = place(&mut s, "gone", stereo_wav(&voice), "A1", 33.0);
    s.execute("media.makeOffline", json!({"items": [item(&s, gone).item.0]})).unwrap();
    // after every other clip, so it does not play under a sentence whose level the test reads
    let locked = place(&mut s, "locked", stereo_wav(&voice), "A2", 40.0);
    s.execute("timeline.setTrack", json!({"track": "A2", "locked": true})).unwrap();

    // one sentence and the room noise alone: the noise is still not pulled up
    let pair = s.execute(CMD, json!({"clips": [one.0, room_clip.0], "target": -20.0, "dryRun": true})).unwrap();
    assert_eq!(skipped(&pair, room_clip), "much quieter than the other clips");
    assert!(row(&pair, one)["skipped"].is_null(), "the sentence is levelled: {}", row(&pair, one));

    let left = [silent, room_clip, muted, music, off, gone, locked];
    let before: Vec<TrackItem> = left.iter().map(|c| item(&s, *c)).collect();
    let all: Vec<u64> = [one, two].iter().chain(&left).map(|c| c.0).collect();
    let r = s.execute(CMD, json!({"clips": all, "target": -20.0})).unwrap();
    assert_eq!(r["changed"], 2, "{r}");
    assert_eq!(skipped(&r, silent), "no speech found");
    assert_eq!(skipped(&r, room_clip), "much quieter than the other clips");
    assert_eq!(skipped(&r, muted), "does not play");
    assert_eq!(skipped(&r, off), "does not play");
    assert_eq!(skipped(&r, music), "audio type is not dialogue");
    assert_eq!(skipped(&r, gone), "no audio");
    assert_eq!(skipped(&r, locked), "track is locked");
    for (c, was) in left.iter().zip(&before) {
        assert!(item(&s, *c) == *was, "clip `{}` was left alone, so nothing of it changed", was.name);
    }
    for (c, at) in [(one, 0.0), (two, 5.0)] {
        let got = lufs(&mix(&s, at, 4.0));
        assert!((got - -20.0).abs() <= 0.5, "the sentence at {at} s plays at {got} LUFS, target -20");
        assert!(row(&r, c)["skipped"].is_null());
    }

    // a clip on a 5.1 track is not measured today
    let mut s = session(2, "5.1");
    let wide = place(&mut s, "wide", stereo_wav(&voice), "A1", 0.0);
    let r = s.execute(CMD, json!({"clips": [wide.0], "dryRun": true})).unwrap();
    assert_eq!(skipped(&r, wide), "5.1 track");
}

#[test]
fn a_boost_stops_under_the_peak_ceiling() {
    // quiet speech with one short loud burst (a cough, a knock on the desk)
    let with_burst = |burst_amp: f32| {
        let mut sig = speech(4.0, 0.05, |_| true);
        for (i, v) in sig.iter_mut().enumerate().skip(2 * SR as usize).take(SR as usize / 50) {
            *v = burst_amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / SR as f32).sin();
        }
        sig
    };
    let target = -10.0;
    let mut s = session(2, "Standard");
    let c = place(&mut s, "burst", stereo_wav(&with_burst(0.5)), "A1", 0.0);
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target})).unwrap();
    let x = row(&r, c);
    assert_eq!(x["limitedBy"], "peak", "{x}");
    let m = mix(&s, 0.0, 4.0);
    println!("peak-limited: change {} dB, mix peak {:.2} dBFS, mix {:.2} LUFS", x["gainChangeDb"], peak_db(&m), lufs(&m));
    assert!(num(x, "gainChangeDb") > 1.0, "the clip is still turned up as far as its peak allows: {x}");
    assert!(peak_db(&m) <= PEAK_CEILING_DB + 0.1, "the mix peaks at {} dBFS, the ceiling is {PEAK_CEILING_DB}", peak_db(&m));
    assert!(peak_db(&m) >= PEAK_CEILING_DB - 1.0, "the boost goes up to the ceiling, the mix peaks at {} dBFS", peak_db(&m));
    assert!(num(x, "resultLufs") < target - 1.0, "the row shows the level it really reached: {x}");
    assert!((lufs(&m) - num(x, "resultLufs")).abs() <= 0.5, "the mix reads {} LUFS, the row says {}", lufs(&m), x["resultLufs"]);

    // a peak already over the ceiling: a clip under the target is never turned down for it
    let mut s = session(2, "Standard");
    let c = place(&mut s, "hot", stereo_wav(&with_burst(0.99)), "A1", 0.0);
    let before = s.project.clone();
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target, "dryRun": true})).unwrap();
    let x = row(&r, c);
    assert!(num(x, "measuredLufs") < target && num(x, "peakDb") > PEAK_CEILING_DB, "fixture: under the target, peak over the ceiling: {x}");
    assert_eq!(num(x, "gainDb"), 0.0, "a boost never turns into a cut: {x}");
    assert_eq!(x["limitedBy"], "peak", "the row says why the clip stays under the target: {x}");
    assert!(s.execute(CMD, json!({"clips": [c.0], "target": target})).is_err(), "nothing to change");
    assert!(*s.project == *before);

    // a very quiet clip alone: the boost stops at MAX_BOOST_DB
    let target = -20.0;
    let base = speech(4.0, 0.3, |_| true);
    let quiet = scaled(&base, target - MAX_BOOST_DB - 5.0 - lufs_both(&base));
    assert!(lufs_both(&quiet) > SPEECH_FLOOR_LUFS + 2.0, "fixture: clear of the floor");
    let mut s = session(2, "Standard");
    let c = place(&mut s, "far", stereo_wav(&quiet), "A1", 0.0);
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target})).unwrap();
    let x = row(&r, c);
    assert_eq!(x["limitedBy"], "boost", "{x}");
    assert_eq!(num(x, "gainChangeDb"), MAX_BOOST_DB);
    assert!(num(x, "resultLufs") < target - 1.0, "{x}");
    let got = lufs(&mix(&s, 0.0, 4.0));
    assert!((got - num(x, "resultLufs")).abs() <= 0.5, "the mix reads {got} LUFS, the row says {}", x["resultLufs"]);
}

/// A one-channel clip panned to one side plays at full level there: it is measured on that side,
/// so the boost stops under the peak ceiling of the side it plays on. A mono sequence counts one channel, so the
/// panned clip reads as the centred one does; in a stereo sequence it reads lower, as the Mix meter does with one
/// side silent, but by that one side and not by the 6 dB of a clip folded to the middle.
#[test]
fn a_panned_one_channel_clip_is_measured_on_the_side_it_plays_on() {
    let sig = speech(4.0, 0.25, |_| true);
    let target = -12.0;
    let run_in = |master: &str, balance: Option<f64>| {
        let mut s = session_mix(2, "Standard", master);
        let c = place(&mut s, "voice", mono_wav(&sig), "A1", 0.0);
        if let Some(balance) = balance {
            s.execute("effects.setParam", json!({"clip": c.0, "effect": "panner", "param": "balance", "value": balance})).unwrap();
        }
        let r = s.execute(CMD, json!({"clips": [c.0], "target": target})).unwrap();
        (num(row(&r, c), "measuredLufs"), mix(&s, 0.0, 4.0))
    };
    let (centred, _) = run_in("Stereo", None);
    let (left, m) = run_in("Stereo", Some(-100.0));
    assert!(rms(&m[1]) < 1e-4 && rms(&m[0]) > 0.01, "fixture: the clip plays on the left side only");
    assert!(left < centred - 1.0 && left > centred - 4.5, "stereo sequence: panned hard left the clip reads {left} LUFS, centred {centred}");
    assert!(peak_db(&m) <= PEAK_CEILING_DB + 0.1, "the left side peaks at {} dBFS, the ceiling is {PEAK_CEILING_DB}", peak_db(&m));
    let run = |balance: Option<f64>| {
        let mut s = session_mix(2, "Standard", "Mono");
        let c = place(&mut s, "voice", mono_wav(&sig), "A1", 0.0);
        if let Some(balance) = balance {
            s.execute("effects.setParam", json!({"clip": c.0, "effect": "panner", "param": "balance", "value": balance})).unwrap();
        }
        let r = s.execute(CMD, json!({"clips": [c.0], "target": target})).unwrap();
        (num(row(&r, c), "measuredLufs"), mix(&s, 0.0, 4.0))
    };
    let (centred, _) = run(None);
    let (left, m) = run(Some(-100.0));
    assert!(rms(&m[1]) < 1e-4 && rms(&m[0]) > 0.01, "fixture: the clip plays on the left side only");
    assert!((left - centred).abs() <= 0.3, "panned hard left the clip reads {left} LUFS, centred {centred}: the side it plays on is as loud");
    assert!(peak_db(&m) <= PEAK_CEILING_DB + 0.1, "the left side peaks at {} dBFS, the ceiling is {PEAK_CEILING_DB}", peak_db(&m));
}

/// The dialog asks for the plan again at every change of a field: a clip is listened to once, and
/// again when the project has changed.
#[test]
fn a_dry_run_listens_to_a_clip_once_until_the_project_changes() {
    let (mut s, clips) = three_sentences();
    let ids: Vec<u64> = clips.iter().map(|c| c.0).collect();
    let plan = |s: &mut Session, target: f64| s.execute(CMD, json!({"clips": ids, "target": target, "dryRun": true})).unwrap();
    let first = plan(&mut s, -20.0);
    let heard = s.level_speech_heard.len();
    assert!(heard >= clips.len(), "each clip was listened to");
    let second = plan(&mut s, -17.0);
    assert_eq!(s.level_speech_heard.len(), heard, "another target is planned from what was heard");
    for c in clips {
        assert_eq!(row(&first, c)["measuredLufs"], row(&second, c)["measuredLufs"]);
        assert!((num(row(&second, c), "gainChangeDb") - num(row(&first, c), "gainChangeDb") - 3.0).abs() <= 0.02, "the plan follows the new target");
    }
    // an edit between two runs is heard
    s.execute("effects.setVolumes", json!({"levels": [{"clip": clips[0].0, "value": -6.0}]})).unwrap();
    let third = plan(&mut s, -20.0);
    let (was, now) = (num(row(&first, clips[0]), "measuredLufs"), num(row(&third, clips[0]), "measuredLufs"));
    assert!((was - now - 6.0).abs() <= 0.3, "the clip turned down by 6 dB read {was} LUFS and reads {now}");
    // the run that changes the project makes a new one: what was heard of the old project no longer counts
    let before = s.level_speech_heard.len();
    s.execute(CMD, json!({"clips": ids, "target": -20.0})).unwrap();
    let after = plan(&mut s, -20.0);
    assert!(s.level_speech_heard.len() <= before, "what was heard of the old project is dropped");
    assert!(after["changed"].as_u64().unwrap_or_default() == 0, "a second run changes nothing: {after}");
}

fn renders() -> usize {
    crate::level_speech::RENDERS.with(|n| n.get())
}

/// OK after the dialog's dry run listens to nothing again: the plan the user saw is the one that is written. A run
/// that is refused keeps what was heard for the next change of a field.
#[test]
fn the_run_goes_by_what_the_dry_run_just_heard() {
    let (mut s, clips) = three_sentences();
    let ids: Vec<u64> = clips.iter().map(|c| c.0).collect();
    let dry = s.execute(CMD, json!({"clips": ids, "target": -20.0, "strength": 50, "dryRun": true})).unwrap();
    let heard = renders();
    assert!(heard >= clips.len(), "premise: the dry run listened to each clip");
    let real = s.execute(CMD, json!({"clips": ids, "target": -20.0, "strength": 50})).unwrap();
    assert_eq!(renders(), heard, "the run that writes listened to nothing again");
    assert_eq!(dry["clips"], real["clips"], "and wrote the plan the dry run showed");

    // a run that is refused: what was heard stays for the next dry run
    let mut s = session(2, "Standard");
    let silent = place(&mut s, "silence", stereo_wav(&vec![0.0; 2 * SR as usize]), "A1", 0.0);
    s.execute(CMD, json!({"clips": [silent.0], "dryRun": true})).unwrap();
    let heard = renders();
    assert!(s.execute(CMD, json!({"clips": [silent.0]})).is_err(), "premise: nothing to change");
    s.execute(CMD, json!({"clips": [silent.0], "dryRun": true})).unwrap();
    assert_eq!(renders(), heard, "the clip is not listened to again after a refused run");
}

/// What was heard of a clip is the sound of the file as the pool read it then. A file read again after it changed on
/// disk, or a relink, is another sound under the same project: the run listens to it again, and writes the gain for
/// what plays now.
#[test]
fn a_file_read_again_is_listened_to_again() {
    let mut s = session(2, "Standard");
    let clip = place(&mut s, "take", stereo_wav(&speech(4.0, 0.1, |_| true)), "A1", 0.0);
    let dry = s.execute(CMD, json!({"clips": [clip.0], "target": -20.0, "dryRun": true})).unwrap();
    let quiet_gain = num(row(&dry, clip), "gainDb");
    let heard = renders();
    // the same item now reads a louder recording: the project is as it was
    let media = item(&s, clip).item;
    let louder = s.media.open_bytes("take.wav", stereo_wav(&speech(4.0, 0.4, |_| true))).unwrap();
    s.media.insert(media, louder);
    let real = s.execute(CMD, json!({"clips": [clip.0], "target": -20.0})).unwrap();
    assert!(renders() > heard, "the clip is listened to again");
    let gain = num(row(&real, clip), "gainDb");
    assert!(gain < quiet_gain - 6.0, "the louder recording gets less gain than the quiet one was planned: {gain} dB against {quiet_gain} dB");
}

/// A source whose sound from one second on is still on its way until `loaded`, as a file read in the browser.
struct StillLoading {
    file: filmcraft_media::SharedSource,
    loaded: std::sync::atomic::AtomicBool,
}

impl filmcraft_media::MediaSource for StillLoading {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.file.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.file.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sr: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        if start + frames as i64 > i64::from(sr) && !self.loaded.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(filmcraft_media::MediaError::Io(filmcraft_media::pending::would_block().to_string()));
        }
        self.file.audio(start, frames, sr)
    }
}

/// On the web a clip's sound can still be loading, and what is missing reads as silence. Such a level is not the
/// clip's: the dry run and the run are refused and write nothing, and once the sound is there the clip is listened to
/// again and gets the level of its file. A clip that was there from the start is not listened to again.
#[test]
fn a_clip_still_loading_is_refused_not_measured_as_silence() {
    let (mut s, [here, late, _]) = three_sentences();
    let ask = |dry: bool| json!({"clips": [here.0, late.0], "target": -20.0, "dryRun": dry});
    let media = item(&s, late).item;
    let source = Arc::new(StillLoading { file: s.media.cached(media).unwrap(), loaded: Default::default() });
    // what the two clips read with everything there, heard in a project of its own
    let whole = rows(&s.execute(CMD, ask(true)).unwrap());
    s.media.insert(media, source.clone());
    let project = s.project.clone();
    for dry in [true, false] {
        let refused = s.execute(CMD, ask(dry)).expect_err("a clip that is still loading has no level yet");
        assert!(refused.to_string().contains("still loading"), "dry run {dry}: {refused}");
        assert!(Arc::ptr_eq(&s.project, &project), "dry run {dry}: nothing is written");
        assert!(!filmcraft_media::pending::is_set(), "dry run {dry}: the deferral is answered, not left for another reader");
        // a list that has to wait is no error, and it is asked for again and again; a run that was to write and did not is one
        assert_eq!(s.log.count(crate::panels::Level::Error), usize::from(!dry), "dry run {dry}: {:?}", s.log.entries);
    }
    source.loaded.store(true, std::sync::atomic::Ordering::Relaxed);
    let heard = renders();
    assert_eq!(rows(&s.execute(CMD, ask(true)).unwrap()), whole, "the levels of the whole files");
    assert_eq!(renders() - heard, 1, "only the clip that was loading is listened to again");
}

/// A source read as the browser reads a large file: only the last `HELD` seconds that came in are kept, and a read that
/// needs another one asks for it and is put off.
struct SmallCache {
    file: filmcraft_media::SharedSource,
    held: std::sync::Mutex<Vec<i64>>,
    asked: std::sync::Mutex<Vec<i64>>,
}

impl SmallCache {
    const HELD: usize = 3;

    /// What was asked for comes in, and pushes out what came in first.
    fn arrive(&self) {
        let mut held = self.held.lock().unwrap();
        held.append(&mut self.asked.lock().unwrap());
        let over = held.len().saturating_sub(Self::HELD);
        held.drain(..over);
    }
}

impl filmcraft_media::MediaSource for SmallCache {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.file.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.file.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sr: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        let sr_i = i64::from(sr);
        let missing = (start.max(0) / sr_i..=(start + frames as i64 - 1).max(0) / sr_i).find(|s| !self.held.lock().unwrap().contains(s));
        if let Some(second) = missing {
            let mut asked = self.asked.lock().unwrap();
            if !asked.contains(&second) {
                asked.push(second);
            }
            return Err(filmcraft_media::MediaError::Io(filmcraft_media::pending::would_block().to_string()));
        }
        self.file.audio(start, frames, sr)
    }
}

/// A clip with more sound than the browser keeps of its file is never there as a whole. Each run goes on from where the
/// one before had to stop, so it is levelled all the same, and to the values the whole file gives. An audio effect of the
/// clip and the stretching that keeps its pitch go on from there too: what they were given while the sound was missing is
/// no part of the clip.
#[test]
fn a_clip_longer_than_the_browser_keeps_is_measured_over_several_runs() {
    for (effect, speed) in [(None, 100.0), (Some("dynamics"), 100.0), (None, 80.0), (Some("denoise"), 80.0)] {
        measured_over_several_runs(effect, speed);
    }
}

fn measured_over_several_runs(effect: Option<&str>, speed: f64) {
    let mut s = session(2, "Standard");
    let sig = speech(20.0, 0.1, |t| t % 5.0 < 3.5);
    let sig: Vec<f32> = sig.iter().enumerate().map(|(i, v)| if (i / (5 * SR as usize)).is_multiple_of(2) { *v } else { v * 0.3 }).collect();
    let clip = place(&mut s, "take", stereo_wav(&sig), "A1", 0.0);
    if let Some(effect) = effect {
        s.execute("effects.apply", json!({"clips": [clip.0], "effect": effect})).unwrap();
    }
    if speed != 100.0 {
        s.execute("clip.speedDuration", json!({"clips": [clip.0], "speed": speed, "maintainPitch": true})).unwrap();
        assert!(item(&s, clip).maintain_pitch, "premise: the clip keeps its pitch");
    }
    let ask = json!({"clips": [clip.0], "target": -20.0, "strength": 100, "dryRun": true});
    let whole = rows(&s.execute(CMD, ask.clone()).unwrap());
    assert!(
        whole[0]["keyframes"].as_array().is_some_and(|k| !k.is_empty()),
        "{effect:?}: premise: the clip gets a curve, so it is listened to twice: {whole:?}"
    );
    let media = item(&s, clip).item;
    let source = Arc::new(SmallCache { file: s.media.cached(media).unwrap(), held: Default::default(), asked: Default::default() });
    s.media.insert(media, source.clone());
    for _ in 0..200 {
        match s.execute(CMD, ask.clone()) {
            Ok(r) => return assert_eq!(rows(&r), whole, "{effect:?} at {speed} %: the values of the whole file"),
            Err(e) => assert!(e.to_string().contains("still loading"), "{effect:?}: {e}"),
        }
        source.arrive();
    }
    panic!("{effect:?}: the clip is still refused as loading after 200 runs");
}

/// A read deferred before the run is another reader's: it does not refuse the run, and stays flagged for its reader.
#[test]
fn a_read_deferred_before_the_run_is_left_for_its_reader() {
    let (mut s, clips) = three_sentences();
    filmcraft_media::pending::mark();
    let r = s.execute(CMD, json!({"clips": [clips[0].0], "target": -20.0, "dryRun": true}));
    assert!(filmcraft_media::pending::take(), "the earlier deferral is still flagged");
    assert!(r.is_ok(), "{r:?}");
}

/// A file whose opening is still loading plays the silent slate for now: that is no clip without sound.
#[test]
fn a_clip_whose_file_is_still_being_opened_is_refused_not_left_out() {
    struct Fetching(std::sync::atomic::AtomicBool);
    impl crate::Services for Fetching {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            crate::FsServices.read_file(path)
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            crate::FsServices.write_file(path, data)
        }
        fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
            if self.0.load(std::sync::atomic::Ordering::Relaxed) { crate::FsServices.reader(path) } else { Some(Err(filmcraft_media::pending::would_block())) }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("take.wav");
    std::fs::write(&file, &*stereo_wav(&speech(4.0, 0.1, |_| true))).unwrap();
    let mut s = session(2, "Standard");
    let media = crate::commands::import_streamed(&mut s, &file.to_string_lossy(), None).unwrap();
    let r = s.execute("timeline.place", json!({"item": media.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let ask = json!({"clips": r["clips"], "target": -20.0, "dryRun": true});
    let host = Arc::new(Fetching(Default::default()));
    s.services = host.clone();
    s.media.remove(media);
    let refused = s.execute(CMD, ask.clone()).expect_err("the clip is not there yet");
    assert!(refused.to_string().contains("still loading"), "{refused}");
    host.0.store(true, std::sync::atomic::Ordering::Relaxed);
    let row = &rows(&s.execute(CMD, ask).unwrap())[0];
    assert!(row["skipped"].is_null() && row["measuredLufs"].is_number(), "measured once it opens: {row}");
}

/// With proxies on, a proxy that cannot be opened falls back to the original and is tried again at the next read. Once
/// it opens, the clip plays the proxy's sound under the same project and the same proxies setting: the run listens to
/// it again instead of reusing what was heard of the original.
#[test]
fn a_proxy_that_opens_later_is_listened_to_again() {
    let dir = std::env::temp_dir().join(format!("fc-level-speech-late-proxy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (file, proxy, away) = (dir.join("quiet.wav"), dir.join("loud.wav"), dir.join("loud.away"));
    std::fs::write(&file, &*stereo_wav(&speech(4.0, 0.1, |_| true))).unwrap();
    std::fs::write(&proxy, &*stereo_wav(&speech(4.0, 0.8, |_| true))).unwrap();
    let mut s = session(2, "Standard");
    let media = crate::commands::import_streamed(&mut s, &file.to_string_lossy(), None).unwrap();
    s.execute("media.attachProxies", json!({"item": media.0, "path": proxy.to_string_lossy()})).unwrap();
    let r = s.execute("timeline.place", json!({"item": media.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let clip = r["clips"][0].as_u64().unwrap();
    let measured = |s: &mut Session| num(&s.execute(CMD, json!({"clips": [clip], "dryRun": true})).unwrap()["clips"][0], "measuredLufs");
    let original = measured(&mut s);
    // the proxy cannot be opened while proxies are switched on: the original plays
    std::fs::rename(&proxy, &away).unwrap();
    s.media.set_use_proxies(true);
    let fell_back = measured(&mut s);
    assert!((fell_back - original).abs() < 0.5, "premise: the original is read while the proxy cannot be opened: {original} {fell_back}");
    // it can again, and nothing else changed
    std::fs::rename(&away, &proxy).unwrap();
    let now = measured(&mut s);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(now > fell_back + 10.0, "the louder proxy is heard once it opens: {fell_back} -> {now}");
}

/// A run given the rows a dry run listed (`expect`, as the dialog's OK sends them) writes only when the clips still
/// sound as listed. A proxy that opens between the dry run and the run is another sound with nothing in the project
/// changed: the run is refused and writes nothing, and the rows listed again are written.
#[test]
fn a_run_writes_only_the_rows_it_was_shown() {
    let dir = std::env::temp_dir().join(format!("fc-level-speech-expect-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (file, proxy, away) = (dir.join("quiet.wav"), dir.join("loud.wav"), dir.join("loud.away"));
    std::fs::write(&file, &*stereo_wav(&speech(4.0, 0.1, |_| true))).unwrap();
    std::fs::write(&proxy, &*stereo_wav(&speech(4.0, 0.8, |_| true))).unwrap();
    let mut s = session(2, "Standard");
    let media = crate::commands::import_streamed(&mut s, &file.to_string_lossy(), None).unwrap();
    s.execute("media.attachProxies", json!({"item": media.0, "path": proxy.to_string_lossy()})).unwrap();
    let r = s.execute("timeline.place", json!({"item": media.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let clip = ClipId(r["clips"][0].as_u64().unwrap());
    std::fs::rename(&proxy, &away).unwrap();
    s.media.set_use_proxies(true);
    let ask = |dry: bool| json!({"clips": [clip.0], "target": -20.0, "strength": 50, "dryRun": dry});
    // the rows as a client gets them: written out and read back
    let listed = |s: &mut Session| -> Value { serde_json::from_str(&s.execute(CMD, ask(true)).unwrap()["clips"].to_string()).unwrap() };
    let with = |expect: &Value| {
        let mut p = ask(false);
        p["expect"] = expect.clone();
        p
    };
    let original = listed(&mut s);
    // the proxy opens after the list was made: the clip plays it now
    std::fs::rename(&away, &proxy).unwrap();
    let (gain, project) = (item(&s, clip).gain_db, s.project.clone());
    assert!(s.execute(CMD, with(&original)).is_err(), "a run whose rows differ from the ones it was shown is refused");
    assert!(Arc::ptr_eq(&s.project, &project) && item(&s, clip).gain_db == gain, "and writes nothing");
    let now = listed(&mut s);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(num(&now[0], "gainDb") < num(&original[0], "gainDb"), "premise: the louder proxy is listed with less gain");
    let done = s.execute(CMD, with(&now)).unwrap();
    assert_eq!(done["clips"], now, "the rows it was shown are written");
    assert_eq!(item(&s, clip).gain_db, num(&now[0], "gainDb"), "with the gain the list shows");
}

/// Setting a strength after the dialog opened (its first plan has none) listens only to the clips with their new
/// curve: the clips as they are were heard already.
#[test]
fn a_strength_set_later_does_not_listen_to_the_clips_as_they_are_again() {
    let (mut s, clips) = three_sentences();
    let ids: Vec<u64> = clips.iter().map(|c| c.0).collect();
    s.execute(CMD, json!({"clips": ids, "target": -20.0, "dryRun": true})).unwrap();
    let heard = renders();
    let plan = s.execute(CMD, json!({"clips": ids, "target": -20.0, "strength": 50, "dryRun": true})).unwrap();
    let curves = rows(&plan).iter().filter(|x| x["curve"] == "written").count();
    assert_eq!(renders() - heard, curves, "one render for each clip with a new curve, none for a clip as it is");
}

/// A dry run changes nothing, so it is no edit: it is not written to the command journal (the dialog asks for one at
/// every change of a field), and with that it does not end a running trim or a held switching pass as an edit does.
#[test]
fn a_dry_run_is_no_edit() {
    let (mut s, clips) = three_sentences();
    let ids: Vec<u64> = clips.iter().map(|c| c.0).collect();
    let journal = s.journal.len();
    s.execute(CMD, json!({"clips": ids, "target": -20.0, "dryRun": true})).unwrap();
    assert_eq!(s.journal.len(), journal, "the dry run is not journaled");
    s.execute(CMD, json!({"clips": ids, "target": -20.0})).unwrap();
    assert_eq!(s.journal.len(), journal + 1, "the run that levels is");
}

/// A clip too short for a loudness value (under 0.4 s) says so; it is not passed off as a clip without speech.
#[test]
fn a_clip_too_short_to_measure_says_so() {
    let mut s = session(2, "Standard");
    let yes = place(&mut s, "yes", stereo_wav(&speech(0.35, 0.5, |_| true)), "A1", 0.0);
    let sentence = place(&mut s, "sentence", stereo_wav(&speech(3.0, 0.5, |_| true)), "A1", 2.0);
    let r = s.execute(CMD, json!({"clips": [yes.0, sentence.0], "target": -20.0, "dryRun": true})).unwrap();
    assert_eq!(skipped(&r, yes), "too short to measure");
    assert!(row(&r, sentence)["skipped"].is_null(), "the sentence beside it is levelled: {}", row(&r, sentence));
}

/// A fade-out drawn by hand: two keyframes on the Volume level.
fn fade_out(s: &mut Session, c: ClipId, from_s: f64, to_s: f64) {
    for (t, v) in [(from_s, 0.0), (to_s, -18.0)] {
        let time = filmcraft_time::Tick::from_seconds_f64(t).0;
        s.execute("effects.setParam", json!({"clip": c.0, "effect": "volume", "param": "level", "value": v, "time": time, "keyframe": true})).unwrap();
    }
    assert_eq!(item(s, c).effect("volume").unwrap().param("level").unwrap().keyframes.len(), 2, "fixture: a fade of two keyframes");
}

#[test]
fn his_volume_keyframes_survive_strength_zero() {
    let mut s = session(2, "Standard");
    let c = place(&mut s, "fade", stereo_wav(&speech(6.0, 0.3, |_| true)), "A1", 0.0);
    fade_out(&mut s, c, 4.0, 6.0);
    let before = item(&s, c);
    let faded = lufs(&mix(&s, 0.0, 6.0));
    let target = -24.0;
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target})).unwrap();
    let after = item(&s, c);
    assert_eq!(after.effects, before.effects, "Volume and its keyframes are as they were");
    let mut same = after.clone();
    same.gain_db = before.gain_db;
    assert!(same == before, "only the clip gain changed");
    assert!(after.gain_db != before.gain_db);
    assert!((num(row(&r, c), "measuredLufs") - faded).abs() <= 0.5, "the fade is counted in the measure");
    let got = lufs(&mix(&s, 0.0, 6.0));
    assert!((got - target).abs() <= 0.5, "with its fade the clip plays at {got} LUFS, target {target}");
}

#[test]
fn a_second_run_changes_nothing() {
    let (mut s, c) = three_sentences();
    let ids = json!([c[0].0, c[1].0, c[2].0]);
    s.execute(CMD, json!({"clips": ids, "target": -20.0})).unwrap();
    let after_first = s.project.clone();
    let steps = s.history.undo.len();
    let dry = s.execute(CMD, json!({"clips": ids, "target": -20.0, "dryRun": true})).unwrap();
    assert_eq!(dry["changed"], 0);
    for clip in c {
        assert_eq!(skipped(&dry, clip), "no change needed");
        assert!((num(row(&dry, clip), "gainDb") - item(&s, clip).gain_db).abs() < 1e-9, "the row still shows the clip's gain");
        assert!((num(row(&dry, clip), "measuredLufs") - -20.0).abs() <= 0.1, "and its level");
    }
    let e = s.execute(CMD, json!({"clips": ids, "target": -20.0})).unwrap_err();
    assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains("nothing to change")), "{e}");
    assert!(*s.project == *after_first, "the second run changed nothing");
    assert_eq!(s.history.undo.len(), steps, "and added no undo step");
}

#[test]
fn a_whole_track_can_be_named() {
    let (mut s, c) = three_sentences();
    let other = place(&mut s, "other", stereo_wav(&speech(4.0, 0.3, |_| true)), "A2", 0.0);
    let by_clips = s.execute(CMD, json!({"clips": [c[0].0, c[1].0, c[2].0], "target": -20.0, "dryRun": true})).unwrap();
    let by_track = s.execute(CMD, json!({"track": "A1", "target": -20.0, "dryRun": true})).unwrap();
    assert_eq!(by_track["clips"], by_clips["clips"], "naming the track is naming its clips");
    assert!(rows(&by_track).iter().all(|x| x["clip"] != other.0 && x["track"] == "A1"));
    let refused = |s: &mut Session, p: Value, word: &str| {
        let e = s.execute(CMD, p.clone()).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains(word)), "{p}: expected a refusal that names `{word}`, got: {e}");
    };
    refused(&mut s, json!({"track": "A9", "dryRun": true}), "A9");
    refused(&mut s, json!({"track": "A1", "clips": [c[0].0], "dryRun": true}), "either");
    // more audio than one run takes: refused before anything is measured
    let long = place(&mut s, "long", stereo_wav(&speech(40.0, 0.3, |t| t < 1.0)), "A2", 10.0);
    s.execute("clip.speedDuration", json!({"clips": [long.0], "speed": 1.0})).unwrap();
    assert!(item(&s, long).duration.seconds() > MAX_RUN_S, "fixture: the slowed clip is longer than one run takes");
    refused(&mut s, json!({"clips": [long.0], "dryRun": true}), "60 minutes");
}

// ------------------------------------------------------------------ slice 3: the curve inside a clip

/// A voice that speaks at `amp` inside each `(from_s, to_s, amp)` part and is silent between them.
fn voice_parts(secs: f64, parts: &[(f64, f64, f32)]) -> Vec<f32> {
    let full = speech(secs, 1.0, |t| parts.iter().any(|(a, b, _)| (*a..*b).contains(&t)));
    full.iter()
        .enumerate()
        .map(|(i, v)| {
            let t = i as f64 / SR as f64;
            v * parts.iter().find(|(a, b, _)| (*a..*b).contains(&t)).map_or(0.0, |p| p.2)
        })
        .collect()
}

/// One sentence in two phrases: a loud one in 0.2–2.2 s, a pause of 1.2 s, and one 6 dB quieter
/// in 3.4–5.4 s; 5.6 s in all.
fn two_phrases() -> Vec<f32> {
    voice_parts(5.6, &[(0.2, 2.2, 0.4), (3.4, 5.4, 0.2)])
}

fn add(a: &[f32], b: &[f32]) -> Vec<f32> {
    a.iter().zip(b).map(|(x, y)| x + y).collect()
}

/// RMS level (dB) of the left side of the mix over `[a, b)` seconds.
fn span_db(s: &Session, a: f64, b: f64) -> f64 {
    db(rms(&mix(s, a, b - a)[0]))
}

fn level_keys(s: &Session, c: ClipId) -> usize {
    item(s, c).effect("volume").unwrap().param("level").unwrap().keyframes.len()
}

#[test]
fn strength_evens_out_phrases_inside_a_clip() {
    // faint room noise under everything, so the pause has a level that can be compared
    let sig = add(&two_phrases(), &noise(5.6, 0.001));
    let mut s = session(2, "Standard");
    let c = place(&mut s, "sentence", stereo_wav(&sig), "A1", 0.0);
    let before = s.project.clone();
    // the inner part of each phrase and of the pause
    let (loud, soft, pause) = ((0.4, 2.0), (3.6, 5.2), (2.4, 3.2));
    let was = [span_db(&s, loud.0, loud.1), span_db(&s, soft.0, soft.1), span_db(&s, pause.0, pause.1)];
    let gap_before = was[0] - was[1];
    assert!(gap_before > 5.0, "fixture: the second phrase is about 6 dB quieter, got {gap_before}");
    let target = -20.0;
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target, "strength": 100.0})).unwrap();
    let x = row(&r, c);
    assert_eq!(r["strength"], 100.0);
    assert_eq!(x["curve"], "written", "{x}");
    let now = [span_db(&s, loud.0, loud.1), span_db(&s, soft.0, soft.1), span_db(&s, pause.0, pause.1)];
    let gap_after = now[0] - now[1];
    println!(
        "phrase gap {gap_before:.2} dB -> {gap_after:.2} dB; changes: loud {:.2}, soft {:.2}, pause {:.2} dB",
        now[0] - was[0],
        now[1] - was[1],
        now[2] - was[2]
    );
    assert!(gap_after.abs() < gap_before / 2.0, "the phrases are closer: {gap_before} dB apart before, {gap_after} dB after");
    assert!(now[1] - was[1] > now[0] - was[0], "the quiet phrase came up against the loud one");
    let larger = (now[0] - was[0]).max(now[1] - was[1]);
    assert!(now[2] - was[2] <= larger + 0.3, "the pause rose by {} dB, more than the phrases around it ({larger} dB)", now[2] - was[2]);
    let got = lufs(&mix(&s, 0.0, 5.6));
    assert!((got - target).abs() <= 0.5, "with its curve the clip plays at {got} LUFS, target {target}");
    assert!((got - num(x, "resultLufs")).abs() <= 0.5, "the mix reads {got} LUFS, the row says {}", x["resultLufs"]);
    // the curve is ordinary Volume keyframes, listed in the row
    let listed = x["keyframes"].as_array().unwrap();
    assert_eq!(listed.len(), level_keys(&s, c), "the row lists the keyframes that were written: {x}");
    assert!(listed.len() >= 4, "two points per phrase: {x}");
    assert!(listed.iter().all(|k| k["time"].is_i64() && k["seconds"].is_f64() && k["levelDb"].is_f64()), "{x}");
    assert!(x["replacedKeyframes"].as_array().unwrap().is_empty());
    // one undo step for gain and curve together
    s.execute("edit.undo", json!({})).unwrap();
    assert!(*s.project == *before, "one undo takes the gain and the curve back");

    // strength must be a number from 0 to 100
    for bad in [json!(-1.0), json!(101.0), json!("x")] {
        let e = s.execute(CMD, json!({"clips": [c.0], "strength": bad, "dryRun": true})).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains("strength")), "{e}");
    }
}

#[test]
fn a_breath_in_a_pause_is_not_pulled_up() {
    let voice = two_phrases();
    // the level of the speech itself: the mean power of the two phrases
    let speech_db =
        db(((rms(&voice[SR as usize / 5..SR as usize * 22 / 10]).powi(2) + rms(&voice[SR as usize * 34 / 10..SR as usize * 54 / 10]).powi(2)) / 2.0).sqrt());
    // a breath of 0.4 s in the middle of the pause, 18 dB under the speech: loud enough to be
    // heard as a sound of its own, too soft to be a phrase
    let raw = noise(0.4, 0.1);
    let breath = scaled(&raw, speech_db - 18.0 - db(rms(&raw)));
    let mut sig = voice.clone();
    let at = (2.6 * SR as f64) as usize;
    for (d, b) in sig[at..].iter_mut().zip(&breath) {
        *d += b;
    }
    let mut s = session(2, "Standard");
    let c = place(&mut s, "breath", stereo_wav(&sig), "A1", 0.0);
    let (loud, soft, air) = ((0.4, 2.0), (3.6, 5.2), (2.65, 2.95));
    let was = [span_db(&s, loud.0, loud.1), span_db(&s, soft.0, soft.1), span_db(&s, air.0, air.1)];
    assert!(was[2] < was[1] - 10.0, "fixture: the breath is well under the quiet phrase");
    let r = s.execute(CMD, json!({"clips": [c.0], "target": -20.0, "strength": 100.0})).unwrap();
    assert_eq!(row(&r, c)["curve"], "written", "{}", row(&r, c));
    let now = [span_db(&s, loud.0, loud.1), span_db(&s, soft.0, soft.1), span_db(&s, air.0, air.1)];
    let change = [now[0] - was[0], now[1] - was[1], now[2] - was[2]];
    println!("changes: loud {:.2}, soft {:.2}, breath {:.2} dB", change[0], change[1], change[2]);
    assert!(change[1] - change[0] > 3.0, "the curve did its work on the phrases: {change:?}");
    assert!(change[2] <= change[0].max(change[1]) + 0.3, "the breath rose by {} dB, more than the phrases around it: {change:?}", change[2]);
    assert!(change[2] < change[1] - 1.0, "the breath did not get the quiet phrase's lift or more: {change:?}");
}

/// Clip Volume of Essential Sound is an offset inside the Volume keyframes. A curve that replaces them carries it,
/// so switching Clip Volume off leaves the curve where one made without it stands.
#[test]
fn replaced_keyframes_keep_the_clip_volume_offset() {
    let levels = |clip_volume: bool| {
        let mut s = session(2, "Standard");
        let c = place(&mut s, "offset", stereo_wav(&two_phrases()), "A1", 0.0);
        s.execute("essentialSound.setType", json!({"clips": [c.0], "type": "dialogue"})).unwrap();
        fade_out(&mut s, c, 4.4, 5.4);
        if clip_volume {
            s.execute("essentialSound.set", json!({"clips": [c.0], "values": {"volume.on": true, "volume.level_db": 6.0}})).unwrap();
        }
        let r = s.execute(CMD, json!({"clips": [c.0], "target": -22.0, "strength": 50.0, "replaceKeyframes": true})).unwrap();
        assert_eq!(row(&r, c)["curve"], "written", "{}", row(&r, c));
        if clip_volume {
            s.execute("essentialSound.set", json!({"clips": [c.0], "key": "volume.on", "value": false})).unwrap();
        }
        let keys = item(&s, c).effect("volume").unwrap().param("level").unwrap().keyframes.clone();
        keys.iter().map(|k| k.value.as_f64().unwrap()).collect::<Vec<_>>()
    };
    let (without, with) = (levels(false), levels(true));
    assert_eq!(with.len(), without.len(), "{with:?} against {without:?}");
    assert!(
        with.iter().zip(&without).all(|(a, b)| (a - b).abs() <= 0.1),
        "after Clip Volume off the curve stands where it does without it: {with:?} against {without:?}"
    );
}

#[test]
fn existing_keyframes_are_kept_unless_replace_is_asked() {
    let mut s = session(2, "Standard");
    let c = place(&mut s, "fade", stereo_wav(&two_phrases()), "A1", 0.0);
    fade_out(&mut s, c, 4.4, 5.4);
    let before = item(&s, c);
    let target = -22.0;
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target, "strength": 50.0})).unwrap();
    let x = row(&r, c);
    assert_eq!(x["curve"], "kept", "{x}");
    assert_eq!(item(&s, c).effects, before.effects, "his keyframes are as they were");
    assert!(item(&s, c).gain_db != before.gain_db, "the clip still got its gain");
    let got = lufs(&mix(&s, 0.0, 5.6));
    assert!((got - target).abs() <= 0.5, "the clip plays at {got} LUFS, target {target}");
    s.execute("edit.undo", json!({})).unwrap();

    // with the tick box: his keyframes are replaced, and the row lists what was there
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target, "strength": 50.0, "replaceKeyframes": true})).unwrap();
    let x = row(&r, c);
    assert_eq!(x["curve"], "written", "{x}");
    let replaced = x["replacedKeyframes"].as_array().unwrap();
    assert_eq!(replaced.len(), 2, "the two keyframes of the fade are listed: {x}");
    let old = &before.effect("volume").unwrap().param("level").unwrap().keyframes;
    for (listed, was) in replaced.iter().zip(old) {
        assert_eq!(listed["mediaTime"], was.time.0);
        assert_eq!(listed["levelDb"].as_f64(), was.value.as_f64());
    }
    let new = item(&s, c).effect("volume").unwrap().param("level").unwrap().keyframes.clone();
    assert!(new.len() >= 4 && new != *old, "a new curve is on the clip");
    let got = lufs(&mix(&s, 0.0, 5.6));
    assert!((got - target).abs() <= 0.5, "the clip plays at {got} LUFS, target {target}");

    // a run with the same values and the tick box on writes the same curve again: the sound stays
    let level_before = span_db(&s, 0.4, 2.0);
    let steps = s.history.undo.len();
    let again = s.execute(CMD, json!({"clips": [c.0], "target": target, "strength": 50.0, "replaceKeyframes": true})).unwrap();
    assert_eq!(row(&again, c)["curve"], "written", "the tick box asks for the curve again: {}", row(&again, c));
    assert_eq!(s.history.undo.len(), steps + 1, "a second run with the tick box writes again, as one more undo step");
    assert!((span_db(&s, 0.4, 2.0) - level_before).abs() <= 0.1, "a second run with the tick box leaves the sound as it is");
    // without the tick box the curve it wrote is kept like any other
    let dry = s.execute(CMD, json!({"clips": [c.0], "target": target, "strength": 50.0, "dryRun": true})).unwrap();
    assert_eq!(dry["changed"], 0, "{dry}");

    // a Volume effect that is bypassed would not play a curve: gain only
    let mut s = session(2, "Standard");
    let c = place(&mut s, "bypassed", stereo_wav(&two_phrases()), "A1", 0.0);
    s.execute("effects.setParam", json!({"clip": c.0, "effect": "volume", "param": "bypass", "value": true})).unwrap();
    let r = s.execute(CMD, json!({"clips": [c.0], "target": target, "strength": 50.0})).unwrap();
    assert_eq!(row(&r, c)["curve"], "volume is off", "{}", row(&r, c));
    assert_eq!(level_keys(&s, c), 0, "no keyframes are written on a Volume that does not play");
    let got = lufs(&mix(&s, 0.0, 5.6));
    assert!((got - target).abs() <= 0.5, "the clip plays at {got} LUFS, target {target}");
}

#[test]
fn the_curve_follows_a_trimmed_and_a_slowed_clip() {
    // trimmed: the file starts with 2.5 s that the clip does not show
    let file = voice_parts(8.1, &[(0.0, 4.5, 0.4), (5.7, 7.7, 0.2)]);
    let mut s = session(2, "Standard");
    let item_id = crate::commands::import_bytes(&mut s, "/trimmed.wav", stereo_wav(&file), None).unwrap();
    let cut = filmcraft_time::Tick::from_seconds_f64(2.5);
    let r = s.execute("timeline.place", json!({"item": item_id.0, "audioTrack": "A1", "seconds": 0.0, "sourceIn": cut.0})).unwrap();
    let c = ClipId(r["clips"][0].as_u64().unwrap());
    assert_eq!(item(&s, c).source_in, cut, "fixture: the clip starts 2.5 s into its file");
    // on the timeline: loud 0–2.0 s, pause, soft 3.2–5.2 s
    let (loud, soft) = ((0.2, 1.8), (3.4, 5.0));
    let gap_before = span_db(&s, loud.0, loud.1) - span_db(&s, soft.0, soft.1);
    let r = s.execute(CMD, json!({"clips": [c.0], "target": -20.0, "strength": 100.0})).unwrap();
    assert_eq!(row(&r, c)["curve"], "written", "{}", row(&r, c));
    let gap_after = span_db(&s, loud.0, loud.1) - span_db(&s, soft.0, soft.1);
    println!("trimmed: phrase gap {gap_before:.2} dB -> {gap_after:.2} dB");
    assert!(gap_before > 5.0 && gap_after.abs() < 1.5, "the curve sits on the phrases of a trimmed clip: {gap_before} dB apart before, {gap_after} dB after");

    // slowed to half speed: every time on the timeline is doubled
    let mut s = session(2, "Standard");
    let c = place(&mut s, "slow", stereo_wav(&two_phrases()), "A1", 0.0);
    s.execute("clip.speedDuration", json!({"clips": [c.0], "speed": 50.0})).unwrap();
    assert!((item(&s, c).duration.seconds() - 11.2).abs() < 0.1, "fixture: the clip is twice as long");
    let (loud, soft) = ((0.8, 4.0), (7.2, 10.4));
    let gap_before = span_db(&s, loud.0, loud.1) - span_db(&s, soft.0, soft.1);
    let r = s.execute(CMD, json!({"clips": [c.0], "target": -20.0, "strength": 100.0})).unwrap();
    assert_eq!(row(&r, c)["curve"], "written", "{}", row(&r, c));
    let gap_after = span_db(&s, loud.0, loud.1) - span_db(&s, soft.0, soft.1);
    println!("half speed: phrase gap {gap_before:.2} dB -> {gap_after:.2} dB");
    assert!(gap_before > 5.0 && gap_after.abs() < 1.5, "the curve sits on the phrases of a slowed clip: {gap_before} dB apart before, {gap_after} dB after");
}

#[test]
fn a_clip_with_too_many_phrases_gets_gain_only() {
    // more phrases than the keyframe limit allows, as short tone bursts at a low sample rate
    const RATE: u32 = 8_000;
    let phrases = MAX_KEYFRAMES / 2 + 1;
    // the gap is well over PHRASE_BRIDGE_S also after the level envelope's 50 ms window widens
    // each burst, so every burst stays a phrase of its own
    let (on, off) = (0.34, 0.45);
    let per = ((on + off) * RATE as f64) as usize;
    let sig: Vec<f32> = (0..phrases * per)
        .map(|i| {
            let t = (i % per) as f64 / RATE as f64;
            // every other burst is quieter, so a curve would have something to do
            let amp = if (i / per).is_multiple_of(2) { 0.3 } else { 0.15 };
            if t < on { amp * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / RATE as f64).sin() as f32 } else { 0.0 }
        })
        .collect();
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "long", "audio": 2, "video": 1, "sampleRate": RATE})).unwrap();
    let wav: Arc<[u8]> = filmcraft_media::wav::write_wav16(&sig, 1, RATE).into();
    let c = place(&mut s, "many", wav, "A1", 0.0);
    let r = s.execute(CMD, json!({"clips": [c.0], "target": -20.0, "strength": 100.0})).unwrap();
    let x = row(&r, c);
    assert_eq!(x["curve"], "too long", "{x}");
    assert_eq!(level_keys(&s, c), 0, "no curve is written past the limit");
    assert!(x["skipped"].is_null() && (num(x, "resultLufs") - -20.0).abs() <= 0.5, "the clip still gets its gain: {x}");
}

/// The curve lifts a soft phrase by up to `MAX_LIFT_DB`; a click in that phrase (a plosive, a lip
/// smack) goes up with it. The clip's peak must still end no higher than the ceiling, or than it
/// was before when it was over the ceiling already: an export must not clip because of the curve.
#[test]
fn a_curve_never_lifts_a_peak_over_the_ceiling() {
    // a loud phrase, a pause, a phrase 12 dB quieter with a 5 ms click in it
    let mut sig = voice_parts(5.6, &[(0.2, 2.2, 0.4), (3.4, 5.4, 0.1)]);
    let at = (4.4 * SR as f64) as usize;
    for (i, v) in sig.iter_mut().enumerate().skip(at).take(SR as usize / 200) {
        *v += 0.6 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / SR as f32).sin();
    }
    let mut s = session(2, "Standard");
    let c = place(&mut s, "click", stereo_wav(&sig), "A1", 0.0);
    let peak_before = peak_db(&mix(&s, 0.0, 5.6));
    assert!(peak_before < PEAK_CEILING_DB, "fixture: the clip's peak starts under the ceiling: {peak_before}");
    let r = s.execute(CMD, json!({"clips": [c.0], "target": -10.0, "strength": 100.0})).unwrap();
    let x = row(&r, c);
    assert_eq!(x["curve"], "written", "{x}");
    let m = mix(&s, 0.0, 5.6);
    let peak_after = peak_db(&m);
    println!("peak {peak_before:.2} dBFS -> {peak_after:.2} dBFS; change {} dB, limited by {}", x["gainChangeDb"], x["limitedBy"]);
    assert!(peak_after <= PEAK_CEILING_DB + 0.1, "with its curve the clip peaks at {peak_after} dBFS, over the ceiling {PEAK_CEILING_DB}: {x}");
    assert_eq!(x["limitedBy"], "peak", "the row says why the clip stays under the target: {x}");
    assert!((lufs(&m) - num(x, "resultLufs")).abs() <= 0.5, "the mix reads {} LUFS, the row says {}", lufs(&m), x["resultLufs"]);
}

#[test]
fn a_nested_sequence_is_left_alone() {
    let mut s = session(2, "Standard");
    let c = place(&mut s, "inner", stereo_wav(&speech(4.0, 0.3, |_| true)), "A1", 0.0);
    s.execute("timeline.select", json!({"clips": [c.0], "add": false, "toggle": false})).unwrap();
    s.execute("clip.nest", json!({"name": "Inner"})).unwrap();
    let r = s.execute(CMD, json!({"track": "A1", "dryRun": true})).unwrap();
    let all = rows(&r);
    assert!(!all.is_empty(), "fixture: the nest sits on A1: {r}");
    assert!(all.iter().all(|x| x["skipped"] == "nested sequence"), "a nest is not measured today: {r}");
}

/// The presets `clip.levelSpeech.presets` lists.
fn presets(s: &mut Session) -> Vec<Value> {
    s.execute("clip.levelSpeech.presets", json!({})).unwrap()["presets"].as_array().cloned().unwrap_or_default()
}

/// Level Speech has several built-in targets, and the user's own presets beside them: saved with a name, used by
/// name, replaced by a save under the same name and deleted. They live in the preferences, never in the project.
#[test]
fn presets_are_listed_saved_used_and_deleted() {
    let (mut s, c) = three_sentences();
    let built_in = presets(&mut s);
    assert!(built_in.len() >= 2, "several built-in presets: {built_in:?}");
    let targets: Vec<f64> = built_in.iter().map(|x| num(x, "target")).collect();
    assert!(built_in.iter().all(|x| x["builtIn"] == true), "{built_in:?}");
    assert!(targets.iter().all(|t| (-40.0..=-5.0).contains(t)), "{targets:?}");
    assert!(targets.windows(2).all(|w| w[0] != w[1]), "each built-in preset has a target of its own: {targets:?}");

    // a built-in preset by name sets the target
    let name = built_in[0]["name"].as_str().unwrap().to_string();
    let dry = s.execute(CMD, json!({"clips": [c[0].0], "preset": name, "dryRun": true})).unwrap();
    assert_eq!(num(&dry, "targetLufs"), targets[0], "{dry}");

    // his own preset holds the three values of the dialog
    let project = s.project.clone();
    s.execute("clip.levelSpeech.savePreset", json!({"name": "My voice", "target": -18.0, "strength": 40.0, "replaceKeyframes": true})).unwrap();
    assert!(Arc::ptr_eq(&project, &s.project), "saving a preset leaves the project alone");
    assert_eq!(s.prefs.level_speech.user_presets.len(), 1, "it lives in the preferences");
    let listed = presets(&mut s);
    let mine = listed.iter().find(|x| x["name"] == "My voice").expect("the saved preset is listed");
    assert_eq!(mine["builtIn"], false);
    let dry = s.execute(CMD, json!({"clips": [c[0].0], "preset": "My voice", "dryRun": true})).unwrap();
    assert_eq!((num(&dry, "targetLufs"), num(&dry, "strength")), (-18.0, 40.0), "{dry}");
    // a value named in the call wins over the preset's
    let dry = s.execute(CMD, json!({"clips": [c[0].0], "preset": "My voice", "target": -30.0, "dryRun": true})).unwrap();
    assert_eq!((num(&dry, "targetLufs"), num(&dry, "strength")), (-30.0, 40.0), "{dry}");

    // a save under the same name replaces it
    s.execute("clip.levelSpeech.savePreset", json!({"name": "my VOICE", "target": -19.0})).unwrap();
    assert_eq!(presets(&mut s).len(), listed.len(), "one preset per name");
    let dry = s.execute(CMD, json!({"clips": [c[0].0], "preset": "My voice", "dryRun": true})).unwrap();
    assert_eq!(num(&dry, "targetLufs"), -19.0, "{dry}");

    s.execute("clip.levelSpeech.deletePreset", json!({"name": "My voice"})).unwrap();
    assert_eq!(presets(&mut s).len(), built_in.len());
    assert!(s.prefs.level_speech.user_presets.is_empty());
}

/// What the preset commands refuse: a name that is empty, too long or a built-in one, values out of range, a
/// preset that is not there, and deleting a built-in preset.
#[test]
fn preset_commands_refuse_what_they_cannot_do() {
    let (mut s, c) = three_sentences();
    let built_in = presets(&mut s)[0]["name"].as_str().unwrap().to_string();
    let save = "clip.levelSpeech.savePreset";
    for bad in [
        json!({"target": -18.0}),
        json!({"name": "   ", "target": -18.0}),
        json!({"name": "x".repeat(500), "target": -18.0}),
        json!({"name": built_in.to_uppercase(), "target": -18.0}),
        json!({"name": "Mine"}),
        json!({"name": "Mine", "target": 3.0}),
        json!({"name": "Mine", "target": -18.0, "strength": 400.0}),
        json!({"name": "Mine", "target": "/etc/passwd"}),
    ] {
        assert!(s.execute(save, bad.clone()).is_err(), "{bad} is refused");
    }
    assert!(s.prefs.level_speech.user_presets.is_empty(), "a refused save stores nothing");
    assert!(s.execute("clip.levelSpeech.deletePreset", json!({"name": built_in})).is_err(), "a built-in preset cannot be deleted");
    assert!(s.execute("clip.levelSpeech.deletePreset", json!({"name": "nope"})).is_err());
    assert!(s.execute(CMD, json!({"clips": [c[0].0], "preset": "nope", "dryRun": true})).is_err(), "an unknown preset is refused, not ignored");
}

/// A preferences file is not trusted: of a list that is too long, with names that are too long or doubled and
/// values that are no levels, only a bounded number of sound presets is listed, and no more can be saved past it.
#[test]
fn presets_of_a_hand_edited_preferences_file_are_bounded() {
    use crate::autosave::LevelSpeechPreset;
    let (mut s, _) = three_sentences();
    let built_in = presets(&mut s).len();
    let preset = |name: String, target: f64, strength: f64| LevelSpeechPreset { name, target, strength, replace_keyframes: false };
    let mut prefs = s.prefs.clone();
    prefs.level_speech.user_presets = (0..500).map(|n| preset(format!("p{n}"), -18.0, 10.0)).collect();
    prefs.level_speech.user_presets.insert(0, preset("y".repeat(10_000), -18.0, 0.0));
    prefs.level_speech.user_presets.insert(0, preset("loud".into(), 999.0, 1e9));
    prefs.level_speech.user_presets.insert(0, preset("nan".into(), f64::NAN, f64::NAN));
    prefs.level_speech.user_presets.insert(0, preset("P7".into(), -18.0, 0.0));
    s.set_prefs(prefs).unwrap();
    let listed = presets(&mut s);
    assert!(listed.len() < built_in + 200, "a bounded list: {} presets", listed.len());
    assert!(listed.iter().all(|x| x["name"].as_str().is_some_and(|n| n.chars().count() < 200)), "no name of 10 000 letters");
    assert!(listed.iter().all(|x| (-40.0..=-5.0).contains(&num(x, "target"))), "every target is a level the command takes");
    assert!(listed.iter().filter(|x| x["builtIn"] == false).all(|x| (0.0..=100.0).contains(&num(x, "strength"))));
    assert_eq!(listed.iter().filter(|x| x["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("p7"))).count(), 1, "one preset per name");
    assert!(s.execute("clip.levelSpeech.savePreset", json!({"name": "one more", "target": -18.0})).is_err(), "a full list takes no more");
}

/// A clip list that is not one is refused, not read as the selection; and the clips named are exactly the ones
/// changed, not their linked partners. The selection still brings its linked clips.
#[test]
fn named_clips_are_exactly_the_clips_changed() {
    let mut s = session(2, "Standard");
    let a1 = place(&mut s, "a1", stereo_wav(&speech(4.0, 0.1, |_| true)), "A1", 0.0);
    let a2 = place(&mut s, "a2", stereo_wav(&speech(4.0, 0.1, |_| true)), "A2", 0.0);
    s.execute("clip.link", json!({"clips": [a1.0, a2.0]})).unwrap();
    assert!(item(&s, a1).link.is_some() && item(&s, a1).link == item(&s, a2).link, "fixture: the two clips are linked");
    assert!(s.state.linked_selection, "fixture: Linked Selection is on");
    s.execute("timeline.select", json!({"clips": [a1.0], "add": false, "toggle": false})).unwrap();
    for bad in [json!({"clips": "A1"}), json!({"clips": [a1.0, "x"]}), json!({"clip": "A1"})] {
        let mut call = bad.clone();
        call["target"] = json!(-20.0);
        assert!(s.execute(CMD, call).is_err(), "{bad} is refused");
    }
    assert!(item(&s, a1).gain_db == 0.0 && item(&s, a2).gain_db == 0.0, "a refused call changes nothing");
    let r = s.execute(CMD, json!({"clips": [a1.0], "target": -20.0})).unwrap();
    assert_eq!(rows(&r).len(), 1, "one row, for the clip named: {r}");
    assert!(item(&s, a1).gain_db > 0.0 && item(&s, a2).gain_db == 0.0, "only the clip named changed");
    s.execute("edit.undo", json!({})).unwrap();
    let r = s.execute(CMD, json!({"target": -20.0, "dryRun": true})).unwrap();
    assert_eq!(rows(&r).len(), 2, "the selection brings its linked clip: {r}");
}

/// The track's input map is the first thing the mixer does to a clip: a clip that plays only on the side the map
/// leaves out is silent in the Mix, and is read that way.
#[test]
fn the_track_input_map_is_counted() {
    let mut s = session(2, "Standard");
    let c = place(&mut s, "voice", mono_wav(&speech(4.0, 0.25, |_| true)), "A1", 0.0);
    s.execute("effects.setParam", json!({"clip": c.0, "effect": "panner", "param": "balance", "value": -100.0})).unwrap();
    let before = s.execute(CMD, json!({"clips": [c.0], "target": -20.0, "dryRun": true})).unwrap();
    assert!(row(&before, c)["skipped"].is_null(), "fixture: panned left, the clip plays: {before}");
    s.execute("mixer.setStrip", json!({"strip": "A1", "inputMap": "Right"})).unwrap();
    assert!(rms(&mix(&s, 0.0, 4.0)[0]) < 1e-4, "fixture: with the right side mapped to both, the Mix is silent");
    let after = s.execute(CMD, json!({"clips": [c.0], "target": -20.0, "dryRun": true})).unwrap();
    assert_eq!(skipped(&after, c), "no speech found", "the clip is read as the Mix plays it: {after}");
}

/// A Mono track plays the middle of its two sides with every input map, so a panned clip on it plays the same
/// whichever map the track has, and reads the same in a mono sequence.
#[test]
fn a_mono_track_is_read_folded_with_every_input_map() {
    let sig = speech(4.0, 0.25, |_| true);
    let read = |map: &str| {
        let mut s = session_mix(2, "Mono", "Mono");
        let c = place(&mut s, "voice", mono_wav(&sig), "A1", 0.0);
        s.execute("effects.setParam", json!({"clip": c.0, "effect": "panner", "param": "balance", "value": -100.0})).unwrap();
        s.execute("mixer.setStrip", json!({"strip": "A1", "inputMap": map})).unwrap();
        let dry = s.execute(CMD, json!({"clips": [c.0], "target": -20.0, "dryRun": true})).unwrap();
        (num(row(&dry, c), "measuredLufs"), mix(&s, 0.0, 4.0))
    };
    let (folded, plays) = read("Mono");
    for map in ["Stereo", "Swap"] {
        let (lufs, m) = read(map);
        assert!((rms(&m[0]) - rms(&plays[0])).abs() < 1e-4, "fixture: with {map} the Mix plays what it plays with Mono");
        assert!((lufs - folded).abs() <= 0.3, "input map {map}: the clip reads {lufs} LUFS, with Mono {folded}");
    }
}

/// A preset is renamed in one write, also when the list is full; a write the preferences file refuses leaves the
/// list as it was, so what is listed is what the file holds.
#[test]
fn presets_are_renamed_in_one_write_and_a_refused_write_keeps_the_list() {
    let (mut s, _) = three_sentences();
    let save = "clip.levelSpeech.savePreset";
    for n in 0..crate::level_speech::MAX_USER_PRESETS {
        s.execute(save, json!({"name": format!("p{n}"), "target": -18.0})).unwrap();
    }
    assert!(s.execute(save, json!({"name": "one more", "target": -18.0})).is_err(), "premise: the list is full");
    s.execute(save, json!({"name": "renamed", "replaces": "p3", "target": -17.0})).unwrap();
    let names: Vec<String> = presets(&mut s).iter().filter(|x| x["builtIn"] == false).map(|x| x["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names.len(), crate::level_speech::MAX_USER_PRESETS, "{names:?}");
    assert!(names.contains(&"renamed".to_string()) && !names.contains(&"p3".to_string()), "{names:?}");
    assert!(s.execute(save, json!({"name": "x", "replaces": "nope", "target": -17.0})).is_err(), "renaming a preset that is not there");

    // a preferences file that cannot be written: a file stands where its folder should be
    let file = std::env::temp_dir().join(format!("fc-level-speech-presets-{}", std::process::id()));
    std::fs::write(&file, "").unwrap();
    s.prefs_path = Some(file.join("preferences.json"));
    let kept = s.prefs.level_speech.clone();
    assert!(s.execute("clip.levelSpeech.deletePreset", json!({"name": "p0"})).is_err(), "the write is refused");
    assert!(s.execute(save, json!({"name": "p1", "target": -30.0})).is_err());
    assert_eq!(s.prefs.level_speech, kept, "the list is what it was");
    let _ = std::fs::remove_file(&file);
}

/// Presets written past the preset commands (`prefs.set`, a hand-edited file) are held to the same limits, and a
/// preset that is not one is dropped alone: the rest of the preferences stay.
#[test]
fn presets_written_any_way_are_bounded_and_a_bad_one_costs_nothing_else() {
    use crate::autosave::Preferences;
    use crate::level_speech::{MAX_PRESET_NAME, MAX_USER_PRESETS};
    let many: Vec<Value> = (0..MAX_USER_PRESETS + 5).map(|n| json!({"name": format!("p{n}"), "target": -18.0})).collect();
    let mut prefs = Preferences::default();
    prefs.set("levelSpeech.userPresets", Value::Array(many.clone())).unwrap();
    assert_eq!(prefs.level_speech.user_presets.len(), MAX_USER_PRESETS, "prefs.set stores no more than the commands keep");
    prefs.set("levelSpeech.userPresets", json!([{"name": "y".repeat(MAX_PRESET_NAME + 1), "target": -18.0}])).unwrap();
    assert!(prefs.level_speech.user_presets.is_empty(), "nor a name that is too long");

    let mut file = Preferences::default().to_value();
    file["playback"]["prerollSeconds"] = json!(4.0);
    file["levelSpeech"]["userPresets"] = json!([42, {"name": "kept", "target": -18.0}, {"name": 5}]);
    let read = Preferences::from_value(file);
    assert_eq!(read.playback.preroll_seconds, 4.0, "the other preferences are kept");
    assert_eq!(read.level_speech.user_presets.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["kept"], "only the bad presets are dropped");

    let mut file = Preferences::default().to_value();
    file["playback"]["prerollSeconds"] = json!(4.0);
    file["levelSpeech"] = json!(5);
    let read = Preferences::from_value(file);
    assert_eq!(read.playback.preroll_seconds, 4.0, "a Level Speech section that is not one costs nothing else");
    assert!(read.level_speech.user_presets.is_empty());
}
