//! Level Speech… (Clip ▸ Audio Options): the dialog lists what each selected clip would get from a
//! dry run, OK applies exactly that, Cancel and Escape change nothing.
//!
//! With `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` the first test writes `level-speech.png` there.

use std::sync::Arc;

use crate::support::{Drive, Launch, builder, driver, save_snapshot};
use egui::accesskit::Role;
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::Session;
use filmcraft_engine::project::ClipId;
use serde_json::{Value, json};

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

const SR: u32 = 48_000;

/// A voiced, syllable-shaped signal of `secs` seconds at `amp` (two channels, interleaved).
fn voice(secs: f64, amp: f32) -> Vec<f32> {
    let n = (secs * SR as f64) as usize;
    let mut phase = 0.0f64;
    let mut out = Vec::with_capacity(2 * n);
    for i in 0..n {
        let t = i as f64 / SR as f64;
        let f0 = 135.0 + 25.0 * (2.0 * std::f64::consts::PI * 0.7 * t).sin();
        phase += f0 / SR as f64;
        let v: f64 = (1..25).map(|k| (2.0 * std::f64::consts::PI * phase * k as f64).sin() / k as f64).sum();
        let syl = 0.6 - 0.4 * (2.0 * std::f64::consts::PI * 4.5 * t).cos();
        let x = (v * syl * 0.5) as f32 * amp;
        out.extend([x, x]);
    }
    out
}

/// A session with `clips` `(name, amp)` on A1, 5 s apart, all selected; returns their clip ids.
fn session(clips: &[(&str, f32)]) -> (Session, Vec<u64>) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "level", "audio": 2, "video": 1})).unwrap();
    let mut ids = Vec::new();
    for (k, (name, amp)) in clips.iter().enumerate() {
        let wav: Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&voice(4.0, *amp), SR).into();
        let item = filmcraft_engine::commands::import_bytes(&mut s, &format!("/{name}.wav"), wav, None).unwrap();
        let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 5.0 * k as f64})).unwrap();
        ids.push(r["clips"][0].as_u64().unwrap());
    }
    s.execute("timeline.select", json!({"clips": ids, "add": false, "toggle": false})).unwrap();
    (s, ids)
}

impl Driver {
    fn on(s: Session) -> Self {
        Self::open(s, builder().with_size(egui::vec2(1400.0, 1000.0)))
    }
    fn dialog_open(&mut self) -> bool {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "levelSpeech")
    }
    fn gain(&mut self, clip: u64) -> f64 {
        self.app().session.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.gain_db
    }
    fn steps(&mut self) -> usize {
        self.app().session.history.undo.len()
    }
}

#[test]
fn level_speech_lists_the_plan_and_ok_applies_it() {
    let (s, ids) = session(&[("quiet", 0.1), ("loud", 0.8), ("silent", 0.0)]);
    let mut d = Driver::on(s);
    let steps = d.steps();
    let t0 = std::time::Instant::now();
    d.menu("clip.levelSpeech");
    println!("Level Speech opened (one dry run of 12 s of audio, with 3 frames) in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
    // the dry run alone, as the dialog runs it again after a value changes (the window waits for it)
    let t1 = std::time::Instant::now();
    d.app().session.execute("clip.levelSpeech", json!({"clips": &ids, "dryRun": true})).unwrap();
    let ms = t1.elapsed().as_secs_f64() * 1000.0;
    println!("dry run alone: {ms:.0} ms for 12 s of audio, about {:.0} ms per minute of audio", ms * 5.0);
    assert!(d.dialog_open(), "Level Speech is open");
    // one row per speech clip, the silent one under Left Alone with its reason
    for clip in &ids[..2] {
        assert!(d.has(&format!("levelSpeech.clip.{clip}")), "a row for clip {clip}: {:?}", d.ids("levelSpeech"));
    }
    let silent = format!("levelSpeech.skipped.{}", ids[2]);
    assert!(d.has(&silent), "the silent clip is left alone: {:?}", d.ids("levelSpeech"));
    assert!(!d.has(&format!("levelSpeech.clip.{}", ids[2])));
    for id in [
        "levelSpeech.count",
        "levelSpeech.target",
        "levelSpeech.strength",
        "levelSpeech.replaceKeyframes",
        "levelSpeech.summary",
        "levelSpeech.ok",
        "levelSpeech.cancel",
    ] {
        assert!(d.has(id), "{id}: {:?}", d.ids("levelSpeech"));
    }
    save_snapshot(&mut d, 3, "level-speech.png");
    // every row is named for the screen reader, its name starting with its visible label
    let names: Vec<String> = d.harness.query_all_by_label_contains("silent").filter_map(|n| n.accesskit_node().label().map(|l| l.to_string())).collect();
    assert!(names.iter().any(|l| l.starts_with("A1 ") && l.contains("silent")), "the left-alone row is named `{{track}} {{start}} {{name}}`: {names:?}");
    assert!(d.harness.query_all_by_label_contains("no speech found").count() > 0, "the reason is shown");
    // the controls are named for the screen reader, each name starting with its visible label
    for (label, roles) in [
        ("Target loudness (LUFS)", &[Role::SpinButton, Role::TextInput][..]),
        ("Even out inside each clip (%)", &[Role::SpinButton, Role::TextInput][..]),
        ("Replace volume keyframes that are already there", &[Role::CheckBox][..]),
        ("OK", &[Role::Button][..]),
        ("Cancel", &[Role::Button][..]),
    ] {
        let found: Vec<(Role, String)> = d
            .harness
            .query_all_by_label_contains(label)
            .map(|n| (n.accesskit_node().role(), n.accesskit_node().label().map(|l| l.to_string()).unwrap_or_default()))
            .collect();
        assert!(found.iter().any(|(role, name)| roles.contains(role) && name.starts_with(label)), "a control named `{label}`: {found:?}");
    }
    assert_eq!(d.find_element("levelSpeech.ok").map(|e| e["enabled"].clone()), Some(json!(true)), "OK is on: two clips would change");
    d.click("levelSpeech.ok");
    d.frames(3);
    assert!(!d.dialog_open(), "the dialog closes once it has levelled");
    assert!(d.gain(ids[0]) > 0.0 && d.gain(ids[1]) < 0.0, "the quiet clip came up and the loud one down: {} {}", d.gain(ids[0]), d.gain(ids[1]));
    assert_eq!(d.gain(ids[2]), 0.0, "the silent clip is not touched");
    assert_eq!(d.steps(), steps + 1, "one undo step");
    let status = d.app().ui.status.clone();
    assert!(status.contains("Changed the level of 2 clip(s)") && status.contains("1 left alone"), "{status}");
}

/// An edit made while the dialog is open (here by automation) makes the list again: OK writes for the clips as they
/// are, and the list shows that.
#[test]
fn level_speech_lists_again_when_the_project_changes() {
    let (s, ids) = session(&[("quiet", 0.1), ("loud", 0.8)]);
    let mut d = Driver::on(s);
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open());
    let measured = |d: &mut Driver| d.exec("clip.levelSpeech", json!({"clips": [ids[0]], "dryRun": true}))["clips"][0]["measuredLufs"].as_f64().unwrap();
    let listed = |d: &Driver, lufs: f64| d.harness.query_all_by_label_contains(&format!("{lufs:.1} → ")).count() > 0;
    let was = measured(&mut d);
    assert!(listed(&d, was), "premise: the list shows the quiet clip at {was:.1} LUFS");
    d.exec("clip.audioGain", json!({"clips": [ids[0]], "mode": "adjust", "db": 6.0}));
    d.frames(3);
    let now = measured(&mut d);
    assert!(now > was + 5.0, "premise: the clip is 6 dB louder: {was} -> {now}");
    assert!(listed(&d, now) && !listed(&d, was), "the list is of the clip as it is now");
    d.click("levelSpeech.cancel");
}

/// Proxies switched on while the dialog is open: a clip is then read from its proxy, so the list is made again
/// and OK writes what it shows.
#[test]
fn level_speech_lists_again_when_proxies_are_switched() {
    let dir = std::env::temp_dir().join(format!("fc-level-speech-proxy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (file, proxy) = (dir.join("quiet.wav"), dir.join("loud.wav"));
    std::fs::write(&file, filmcraft_engine::previews::write_wav_f32(&voice(4.0, 0.1), SR)).unwrap();
    std::fs::write(&proxy, filmcraft_engine::previews::write_wav_f32(&voice(4.0, 0.8), SR)).unwrap();
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "level", "audio": 2, "video": 1})).unwrap();
    let item = filmcraft_engine::commands::import_streamed(&mut s, &file.to_string_lossy(), None).unwrap();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let clip = r["clips"][0].as_u64().unwrap();
    s.execute("timeline.select", json!({"clips": [clip], "add": false, "toggle": false})).unwrap();
    let mut d = Driver::on(s);
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open());
    let measured = |d: &mut Driver| d.exec("clip.levelSpeech", json!({"clips": [clip], "dryRun": true}))["clips"][0]["measuredLufs"].as_f64().unwrap();
    let listed = |d: &Driver, lufs: f64| d.harness.query_all_by_label_contains(&format!("{lufs:.1} → ")).count() > 0;
    let was = measured(&mut d);
    assert!(listed(&d, was), "premise: the list shows the file at {was:.1} LUFS");
    d.exec("prefs.set", json!({"key": "media.enableProxies", "value": true}));
    d.frames(3);
    let now = measured(&mut d);
    assert!(now > was + 10.0, "premise: the proxy is louder than the file: {was} -> {now}");
    assert!(listed(&d, now) && !listed(&d, was), "the list is of the clip as it plays now");
    d.click("levelSpeech.cancel");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A proxy that could not be opened when the list was made and opens later, with nothing in the project changed: the
/// clip now plays (and is read) from the proxy, so OK does not write what the old list showed. It makes the list
/// again and waits for a second OK, which writes what the new list shows.
#[test]
fn level_speech_ok_lists_again_when_a_proxy_opens_later() {
    let dir = std::env::temp_dir().join(format!("fc-level-speech-late-proxy-ui-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (file, proxy, away) = (dir.join("quiet.wav"), dir.join("loud.wav"), dir.join("loud.away"));
    std::fs::write(&file, filmcraft_engine::previews::write_wav_f32(&voice(4.0, 0.1), SR)).unwrap();
    std::fs::write(&proxy, filmcraft_engine::previews::write_wav_f32(&voice(4.0, 0.8), SR)).unwrap();
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "level", "audio": 2, "video": 1})).unwrap();
    let item = filmcraft_engine::commands::import_streamed(&mut s, &file.to_string_lossy(), None).unwrap();
    s.execute("media.attachProxies", json!({"item": item.0, "path": proxy.to_string_lossy()})).unwrap();
    let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    let clip = r["clips"][0].as_u64().unwrap();
    s.execute("timeline.select", json!({"clips": [clip], "add": false, "toggle": false})).unwrap();
    let mut d = Driver::on(s);
    // proxies on, but the proxy cannot be opened: the original plays
    std::fs::rename(&proxy, &away).unwrap();
    d.exec("prefs.set", json!({"key": "media.enableProxies", "value": true}));
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open());
    let measured = |d: &mut Driver| d.exec("clip.levelSpeech", json!({"clips": [clip], "dryRun": true}))["clips"][0]["measuredLufs"].as_f64().unwrap();
    let listed = |d: &Driver, lufs: f64| d.harness.query_all_by_label_contains(&format!("{lufs:.1} → ")).count() > 0;
    let was = measured(&mut d);
    assert!(listed(&d, was), "premise: the list shows the original at {was:.1} LUFS");
    // the proxy opens again, nothing else changes
    std::fs::rename(&away, &proxy).unwrap();
    let now = measured(&mut d);
    assert!(now > was + 10.0, "premise: the proxy is louder than the original: {was} -> {now}");
    let steps = d.steps();
    d.click("levelSpeech.ok");
    d.frames(3);
    assert!(d.dialog_open(), "OK keeps the dialog open when its list is of audio that no longer plays");
    assert_eq!((d.steps(), d.gain(clip)), (steps, 0.0), "nothing was written from the old list");
    assert!(listed(&d, now) && !listed(&d, was), "the list is of the proxy that plays now");
    d.click("levelSpeech.ok");
    d.frames(3);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!d.dialog_open(), "the second OK levels");
    assert!(d.gain(clip) < 0.0, "the loud proxy was turned down, as the list showed: {}", d.gain(clip));
}

/// Another sequence opened while the dialog is open (here by automation): its clips are not the ones listed, so the
/// dialog closes, as it does for another project.
#[test]
fn level_speech_closes_when_another_sequence_opens() {
    let (mut s, ids) = session(&[("quiet", 0.1), ("loud", 0.8)]);
    let first = s.state.active_sequence.unwrap().0;
    let second = s.execute("file.newSequence", json!({"name": "other", "audio": 2, "video": 1})).unwrap()["sequence"].clone();
    s.execute("sequence.open", json!({"item": first})).unwrap();
    s.execute("timeline.select", json!({"clips": ids, "add": false, "toggle": false})).unwrap();
    let mut d = Driver::on(s);
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open(), "premise: Level Speech is open");
    d.exec("sequence.open", json!({"item": second}));
    d.frames(3);
    assert!(!d.dialog_open(), "the dialog closed with the sequence it listed");
}

/// A session with one selected clip of two phrases, the second 6 dB quieter after a pause: with a strength it gets
/// level points.
fn two_phrases() -> Session {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "level", "audio": 2, "video": 1})).unwrap();
    let mut sig = voice(5.6, 0.4);
    for (i, pair) in sig.chunks_mut(2).enumerate() {
        let t = i as f64 / SR as f64;
        let gain = if (0.2..2.2).contains(&t) {
            1.0
        } else if (3.4..5.4).contains(&t) {
            0.5
        } else {
            0.0
        };
        pair.iter_mut().for_each(|v| *v *= gain);
    }
    let wav: Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&sig, SR).into();
    let item = filmcraft_engine::commands::import_bytes(&mut s, "/sentence.wav", wav, None).unwrap();
    let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 0.0})).unwrap();
    s.execute("timeline.select", json!({"clips": [r["clips"][0]], "add": false, "toggle": false})).unwrap();
    s
}

/// A new strength makes the clips be listened to again with their curve, and the window waits for that: so it is
/// done once the value has stopped changing, not at every step of it, and the list says that it is measuring until
/// then.
#[test]
fn level_speech_measures_again_once_the_strength_stops_changing() {
    let mut d = Driver::open(two_phrases(), builder().with_size(egui::vec2(1400.0, 1000.0)).with_step_dt(1.0 / 60.0));
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open(), "Level Speech is open");
    let listed = |d: &mut Driver, text: &str| d.harness.query_all_by_label_contains(text).count() > 0;
    assert!(!listed(&mut d, "level points"), "premise: no curve without a strength");
    d.click("levelSpeech.strength");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "100"}));
    d.ok("ui.key", json!({"key": "Tab"}));
    assert!(listed(&mut d, "Measuring"), "right after the change the list says it is measuring");
    assert!(!listed(&mut d, "level points"), "and the clips were not listened to again yet");
    d.wait_until("the plan with the new strength", |d| listed(d, "level points"));
    assert!(!listed(&mut d, "Measuring"), "the new plan is listed");
    d.click("levelSpeech.cancel");
}

/// The clip's sound, still on its way while `away` is set, as a file read in the browser.
struct Loading {
    file: filmcraft_media::SharedSource,
    away: std::sync::atomic::AtomicBool,
}

impl filmcraft_media::MediaSource for Loading {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.file.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.file.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sr: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        if self.away.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(filmcraft_media::MediaError::Io(filmcraft_media::pending::would_block().to_string()));
        }
        self.file.audio(start, frames, sr)
    }
}

/// A new strength listens to the clips again, and on the web their sound can be loading then: the dialog says so, OK is
/// off, and the list comes by itself once the sound is there.
#[test]
fn level_speech_lists_by_itself_once_the_sound_has_loaded() {
    let s = two_phrases();
    let media = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
    let source = Arc::new(Loading { file: s.media.cached(media).unwrap(), away: false.into() });
    s.media.insert(media, source.clone());
    let mut d = Driver::open(s, builder().with_size(egui::vec2(1400.0, 1000.0)).with_step_dt(1.0 / 60.0));
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open(), "Level Speech is open");
    let listed = |d: &mut Driver, text: &str| d.harness.query_all_by_label_contains(text).count() > 0;
    source.away.store(true, std::sync::atomic::Ordering::Relaxed);
    d.click("levelSpeech.strength");
    d.ok("ui.key", json!({"key": "Cmd+A"}));
    d.ok("ui.type", json!({"text": "100"}));
    d.ok("ui.key", json!({"key": "Tab"}));
    d.wait_until("the dialog saying that the sound is loading", |d| listed(d, "still loading"));
    assert!(!listed(&mut d, "level points"), "no curve from a sound that is not there");
    assert_eq!(d.find_element("levelSpeech.ok").map(|e| e["enabled"].clone()), Some(json!(false)), "OK is off");
    source.away.store(false, std::sync::atomic::Ordering::Relaxed);
    d.wait_until("the list, with nothing touched", |d| listed(d, "level points"));
    d.click("levelSpeech.cancel");
}

/// The dialog opens too while the sound is loading, so nobody has to ask again: it lists the clips once they are there.
#[test]
fn level_speech_opens_while_the_sound_is_loading() {
    let s = two_phrases();
    let media = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
    let source = Arc::new(Loading { file: s.media.cached(media).unwrap(), away: true.into() });
    s.media.insert(media, source.clone());
    let mut d = Driver::open(s, builder().with_size(egui::vec2(1400.0, 1000.0)).with_step_dt(1.0 / 60.0));
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open(), "Level Speech is open");
    let listed = |d: &mut Driver, text: &str| d.harness.query_all_by_label_contains(text).count() > 0;
    assert!(listed(&mut d, "still loading"), "it says why there is no list");
    assert_eq!(d.find_element("levelSpeech.ok").map(|e| e["enabled"].clone()), Some(json!(false)), "OK is off");
    // long enough for the dialog to ask again
    d.frames(90);
    assert!(listed(&mut d, "still loading"), "it still waits");
    let errors: Vec<_> = d.app().session.log.entries.iter().filter(|e| e.source == "clip.levelSpeech").cloned().collect();
    assert!(errors.is_empty(), "waiting for the sound is no error in the Events log: {errors:?}");
    source.away.store(false, std::sync::atomic::Ordering::Relaxed);
    d.wait_until("the list, with nothing touched", |d| listed(d, "1 to change"));
    d.click("levelSpeech.cancel");
}

#[test]
fn level_speech_cancel_changes_nothing() {
    let (s, ids) = session(&[("quiet", 0.1), ("loud", 0.8)]);
    let mut d = Driver::on(s);
    let before = d.app().session.project.clone();
    let steps = d.steps();
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open());
    // a changed value measures again: the rows now go to the new target
    let to = |d: &Driver, lufs: &str| d.harness.query_all_by_label_contains(&format!("→ {lufs} LUFS")).count();
    assert!(to(&d, "-30.0") == 0 && to(&d, "-23.0") > 0, "the list opens for the default target");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "target", "value": -30.0}));
    d.frames(3);
    assert!(to(&d, "-30.0") > 0 && to(&d, "-23.0") == 0, "the list follows the new target");
    d.click("levelSpeech.cancel");
    assert!(!d.dialog_open(), "Cancel closes the dialog");
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open());
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(!d.dialog_open(), "Escape closes the dialog");
    assert!(*d.app().session.project == *before, "nothing changed");
    assert_eq!(d.steps(), steps);
    assert!(ids.iter().all(|c| d.gain(*c) == 0.0));
}

/// The dialog offers presets above its values: a built-in one sets the target and the list follows it. The dialog
/// also says how the clips are read, which goes by the sequence.
#[test]
fn level_speech_presets_set_the_target() {
    let (s, _) = session(&[("quiet", 0.1), ("loud", 0.8)]);
    let mut d = Driver::on(s);
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open());
    let to = |d: &Driver, lufs: f64| d.harness.query_all_by_label_contains(&format!("→ {lufs:.1} LUFS")).count();
    let presets = d.exec("clip.levelSpeech.presets", json!({}))["presets"].as_array().cloned().unwrap_or_default();
    let (name, target) = presets
        .iter()
        .map(|x| (x["name"].as_str().unwrap().to_string(), x["target"].as_f64().unwrap()))
        .find(|(_, target)| to(&d, *target) == 0)
        .expect("a built-in preset with another target than the dialog opens with");
    let named: Vec<String> = d.harness.query_all_by_label_contains("Preset").filter_map(|n| n.accesskit_node().label().map(|l| l.to_string())).collect();
    assert!(named.iter().any(|l| l.starts_with("Preset")), "a control named Preset: {named:?}");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "preset", "value": name}));
    d.frames(3);
    assert!(to(&d, target) > 0, "the list follows the target of `{name}`");
    assert!(d.has("levelSpeech.measuredAs"), "the dialog says how the clips are read: {:?}", d.ids("levelSpeech"));
    assert!(d.harness.query_all_by_label_contains("stereo").count() > 0, "a stereo sequence reads its clips as the stereo mix plays them");
    save_snapshot(&mut d, 3, "level-speech-presets.png");
    d.click("levelSpeech.cancel");
}

#[test]
fn level_speech_ok_is_off_when_nothing_changes() {
    let (s, ids) = session(&[("silent", 0.0)]);
    let mut d = Driver::on(s);
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open(), "the dialog opens to say why the clip is left alone");
    assert!(d.has(&format!("levelSpeech.skipped.{}", ids[0])));
    assert_eq!(d.find_element("levelSpeech.ok").map(|e| e["enabled"].clone()), Some(json!(false)), "OK is off: no clip would change");
    d.click("levelSpeech.cancel");

    // nothing selected: no dialog, the menu answers why (a click in the menu bar puts that answer
    // in the status line, `app/keys.rs`; automation gets it in its reply)
    d.exec("edit.deselectAll", json!({}));
    let reply = d.call("ui.menu.invoke", json!({"id": "clip.levelSpeech"}));
    d.frames(3);
    assert_eq!(reply["ok"], false, "{reply}");
    assert!(reply["error"].as_str().is_some_and(|e| e.contains("select one or more audio clips")), "{reply}");
    assert!(!d.dialog_open(), "no empty dialog");

    // with params the command runs directly, no dialog
    let r: Value = d.exec("clip.levelSpeech", json!({"clips": [ids[0]], "dryRun": true}));
    assert_eq!(r["changed"], 0);
    assert!(!d.dialog_open());
}

/// `n` one-second sentences on A1, 1.5 s apart, loud and quiet in turn, all selected.
fn many(n: usize) -> (Session, Vec<u64>) {
    let base = voice(1.0, 1.0);
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "level", "audio": 2, "video": 1})).unwrap();
    let mut ids = Vec::new();
    for k in 0..n {
        let amp = if k % 2 == 0 { 0.1 } else { 0.6 };
        let sig: Vec<f32> = base.iter().map(|v| v * amp).collect();
        let wav: Arc<[u8]> = filmcraft_engine::previews::write_wav_f32(&sig, SR).into();
        let item = filmcraft_engine::commands::import_bytes(&mut s, &format!("/sentence {k:02}.wav"), wav, None).unwrap();
        let r = s.execute("timeline.place", json!({"item": item.0, "audioTrack": "A1", "seconds": 1.5 * k as f64})).unwrap();
        ids.push(r["clips"][0].as_u64().unwrap());
    }
    s.execute("timeline.select", json!({"clips": ids, "add": false, "toggle": false})).unwrap();
    (s, ids)
}

/// A narration of thirty sentences: the list is long, but the values and the buttons stay inside
/// the window. With `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` it writes `level-speech-many.png` there.
#[test]
fn level_speech_with_many_clips_keeps_its_controls_in_the_window() {
    let (s, ids) = many(30);
    let mut d = Driver::on(s);
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open(), "Level Speech is open");
    save_snapshot(&mut d, 3, "level-speech-many.png");
    assert!(d.has(&format!("levelSpeech.clip.{}", ids[0])), "{:?}", d.ids("levelSpeech"));
    for id in ["levelSpeech.target", "levelSpeech.strength", "levelSpeech.ok", "levelSpeech.cancel"] {
        let [x, y, w, h] = d.expect_rect(id);
        assert!(x >= 0.0 && y >= 0.0 && x + w <= 1400.0 && y + h <= 1000.0, "{id} is inside the 1400 x 1000 window: {:?}", [x, y, w, h]);
    }
}

/// His own values are kept under a name from the dialog's presets row and deleted from it again. A saved preset is a
/// setting of the app: the project is not touched, and the preset is there the next time the dialog opens.
#[test]
fn level_speech_keeps_and_deletes_own_presets() {
    let (s, _) = session(&[("quiet", 0.1), ("loud", 0.8)]);
    let mut d = Driver::on(s);
    let before = d.app().session.project.clone();
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open());
    let to = |d: &Driver, lufs: f64| d.harness.query_all_by_label_contains(&format!("→ {lufs:.1} LUFS")).count();
    let pick = |d: &mut Driver, name: &str| {
        let reply = d.call("ui.dialog.set", json!({"dialog": "top", "field": "preset", "value": name}));
        d.frames(3);
        reply["ok"] == true
    };
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "target", "value": -18.0}));
    d.frames(3);
    assert!(to(&d, -18.0) > 0, "premise: the list is of his target");

    // New… asks for a name and keeps the values under it
    d.harness.get_by_label("New…").click();
    d.frames(3);
    d.ok("ui.type", json!({"text": "My voice"}));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    let saved = d.app().session.prefs.level_speech.user_presets.clone();
    assert_eq!(saved.iter().map(|x| (x.name.as_str(), x.target)).collect::<Vec<_>>(), [("My voice", -18.0)], "the preset is in the preferences");
    assert!(*d.app().session.project == *before, "the project is not touched");

    // another preset, then his own again: the values are his
    let built_in = d.exec("clip.levelSpeech.presets", json!({}))["presets"][0]["name"].as_str().unwrap().to_string();
    assert!(pick(&mut d, &built_in) && to(&d, -18.0) == 0, "premise: a built-in preset has another target");
    assert!(pick(&mut d, "My voice"), "his preset is listed in the open dialog");
    assert!(to(&d, -18.0) > 0, "and sets his target");

    // it is there the next time the dialog opens
    d.click("levelSpeech.cancel");
    d.menu("clip.levelSpeech");
    assert!(pick(&mut d, "My voice"), "his preset is listed when the dialog opens again");

    // Delete, from the menu of the presets row, removes it
    let picker = d.harness.query_all_by_label("Preset").find(|n| n.accesskit_node().role() == Role::ComboBox).expect("the presets picker");
    picker.click_secondary();
    d.frames(3);
    let delete = d.harness.query_all_by_label("Delete").find(|n| n.accesskit_node().role() == Role::MenuItem).expect("Delete in the menu of the presets row");
    delete.click();
    d.frames(3);
    assert!(d.app().session.prefs.level_speech.user_presets.is_empty(), "the preset is gone from the preferences");
    assert!(!pick(&mut d, "My voice"), "and from the dialog");
    d.click("levelSpeech.cancel");
}

/// A row writes its clip's start in the sequence's display format, as the Timeline does.
#[test]
fn level_speech_writes_starts_in_the_sequences_time_display() {
    let (mut s, _) = session(&[("quiet", 0.1), ("loud", 0.8)]);
    s.execute("sequence.settings", json!({"videoDisplay": "frames"})).unwrap();
    let q = s.active_sequence().unwrap();
    let (rate, drop) = (q.settings.frame_rate, q.settings.drop_frame);
    let start = q.audio_tracks[0].items[1].start;
    let written = |display| filmcraft_time::format_time(start, rate, drop, display, i64::from(SR));
    let frames = written(filmcraft_time::TimeDisplay::Frames);
    assert_ne!(frames, written(filmcraft_time::TimeDisplay::Timecode), "the premise: the two read differently");
    let mut d = Driver::on(s);
    d.menu("clip.levelSpeech");
    assert!(d.dialog_open());
    assert!(d.harness.query_all_by_label_contains(&format!("A1 {frames} loud")).count() > 0, "the row starts at frame {frames}");
    d.click("levelSpeech.cancel");
}
