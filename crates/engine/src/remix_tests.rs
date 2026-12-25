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

/// The file under a remixed clip can start elsewhere: a consolidated copy starts at the first part that is played, and a
/// relink with Align Timecode can go to a recording that started earlier. The clip plays the same from either.
#[test]
fn remixed_music_plays_the_same_from_a_file_that_starts_elsewhere() {
    let root = crate::media_test_util::tmp_dir("remix-files");
    let (m, _) = music();
    // a Broadcast WAV with `lead` samples of silence before the music, started `lead` before 01:00:00:00; not so loud that
    // the copy, which has whole numbers for samples, would cut off its peaks
    let write = |name: &str, lead: usize| {
        let sound: Vec<f32> = (0..lead + m[0].len()).flat_map(|i| i.checked_sub(lead).map_or([0.0; 2], |i| [m[0][i] / 2.0, m[1][i] / 2.0])).collect();
        let mut wav = crate::previews::write_wav_f32(&sound, SR);
        let mut bext = vec![0u8; 602];
        bext[338..346].copy_from_slice(&(3600 * u64::from(SR) - lead as u64).to_le_bytes());
        let chunk = [b"bext".as_slice(), &(bext.len() as u32).to_le_bytes(), &bext].concat();
        let size = u32::from_le_bytes(wav[4..8].try_into().unwrap()) + chunk.len() as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        wav.splice(12..12, chunk);
        let path = root.join(name);
        std::fs::write(&path, wav).unwrap();
        path.to_string_lossy().into_owned()
    };
    let file = write("music.wav", 0);
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "remix", "audio": 1, "video": 1})).unwrap();
    let music = s.execute("file.import", json!({"paths": [file]})).unwrap()["items"][0].clone();
    let c = s.execute("timeline.place", json!({"item": music, "audioTrack": "A1", "seconds": 0.0})).unwrap()["clips"][0].clone();
    let four = s.sequence_rate().snap(Tick::from_seconds_f64(4.0));
    s.execute("timeline.trim", json!({"clip": c, "edge": "in", "mode": "regular", "delta": four.0})).unwrap();
    s.execute("clip.remix", json!({"clip": c, "seconds": 12.0})).unwrap();
    s.execute("file.save", json!({"path": root.join("p.fcproj").to_string_lossy()})).unwrap();
    let mix = |s: &Session| {
        let provider = s.media.provider(s.project.clone(), s.services.clone());
        filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 0, 17 * SR as usize, &provider).channels
    };
    let before = mix(&s);
    let far = |s: &Session| mix(s)[0].iter().zip(&before[0]).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);

    let p = json!({"destination": root.join("Copy").to_string_lossy(), "mode": "consolidate", "handles": 0, "preset": "prores_hq", "wait": true});
    let copy = s.execute("file.projectManager", p).unwrap();
    assert_eq!(copy["files"][0]["trim"]["start"], json!(four.0), "the copy is cut: {copy}");
    let mut opened = Session::default();
    opened.execute("file.open", json!({"path": copy["project"]})).unwrap();
    assert!(far(&opened) < 1e-3, "consolidated: off by {}", far(&opened));

    let two = s.project.item_rate(ItemId(music.as_u64().unwrap())).tick_of(48);
    let earlier = write("earlier.wav", two.to_units_floor(SR as i64) as usize);
    s.execute("media.relink", json!({"item": music, "path": earlier, "alignTimecode": true, "force": true})).unwrap();
    assert!(far(&s) < 1e-3, "relinked: off by {}", far(&s));
    let _ = std::fs::remove_dir_all(&root);
}

/// Where two pieces of a remix meet, both are read for half a crossfade more. A consolidated file has that part too.
#[test]
fn the_media_a_remix_uses_reaches_over_its_crossfades() {
    let (m, _) = music();
    let (mut s, c) = session(&m, None);
    s.execute("clip.remix", json!({"clip": c.0, "seconds": 12.0})).unwrap();
    // the same two seconds twice, so they begin and end at a joint; at half speed the clip itself spans just them
    let at = Tick::from_seconds_f64;
    let mut p = (*s.project).clone();
    let seq = s.state.active_sequence.unwrap();
    let it = p.sequence_mut(seq).unwrap().find_item_mut(c).unwrap().1;
    let mut r = filmcraft_render::remix::Remix::of(it).unwrap();
    r.pieces = vec![filmcraft_render::remix::TickPiece { src: at(10.0), len: at(2.0) }; 2];
    r.store(it);
    (it.source_in, it.duration, it.speed) = (at(10.0), at(4.0), 0.5);
    let it = it.clone();
    let read = std::cell::Cell::new((i64::MAX, i64::MIN));
    let source = |start: i64, n: usize| {
        let (first, end) = read.get();
        read.set((first.min(start), end.max(start + n as i64)));
        None
    };
    filmcraft_render::remix::read(&it, &source, 0, 4 * SR as usize, SR);
    let (first, end) = crate::project_manager::used_ranges(&p, &[seq]).0[&it.item];
    let (read_first, read_end) = read.get();
    assert!(read_first < at(10.0).to_units_floor(SR as i64) && read_end > at(12.0).to_units_floor(SR as i64), "reads {read_first} to {read_end}");
    assert!(first <= Tick::from_units(read_first, SR as i64) && end >= Tick::from_units(read_end, SR as i64), "{first:?} to {end:?}");
}
