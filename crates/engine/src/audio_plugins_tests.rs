//! Audio plug-ins through engine commands, with a stand-in host (the real one is an L5 crate and
//! has its own tests against real plug-ins): `plugins.scan` / `plugins.list`, applying a plug-in by
//! name, setting its parameter, the sequence mix running it, and a project carrying it to a
//! computer that lacks it.

use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use filmcraft_project::plugin::{PluginDescriptor, PluginFormat, PluginParam, PluginParamKind};
use filmcraft_render::plugins::{PluginHost, PluginInstance, ScanReport};
use serde_json::json;

/// Makes the stand-in host refuse every start (a plug-in file removed after the scan).
static REFUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes the stand-in host's next start find the list rescanned meanwhile (the plug-in moved to a
/// folder it cannot start from) and answer [`filmcraft_render::plugins::LIST_CHANGED`].
static RESCAN_ON_START: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A host whose one "plug-in" is a gain in dB, found in any folder named `with-gain`.
struct StandIn;

struct Gain(f32);

impl PluginInstance for Gain {
    fn set_param(&mut self, index: usize, value: f64) {
        if index == 0 {
            self.0 = value as f32;
        }
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let k = 10f32.powf(self.0 / 20.0);
        channels.iter_mut().flat_map(|c| c.iter_mut()).for_each(|v| *v *= k);
    }
    fn reset(&mut self) {}
    fn latency(&self) -> usize {
        0
    }
}

fn gain(path: &str) -> PluginDescriptor {
    PluginDescriptor {
        format: PluginFormat::Clap,
        uid: "test.engine-gain".into(),
        name: "Engine Test Gain".into(),
        vendor: "FilmCraft".into(),
        version: "1".into(),
        path: path.into(),
        params: vec![PluginParam {
            id: "0".into(),
            name: "Gain".into(),
            min: -24.0,
            max: 12.0,
            default: 0.0,
            kind: PluginParamKind::Number { unit: "dB".into(), integer: false },
            display: Vec::new(),
        }],
        inputs: 2,
        outputs: 2,
        native_layout: String::new(),
    }
}

impl PluginHost for StandIn {
    fn formats(&self) -> Vec<PluginFormat> {
        vec![PluginFormat::Clap]
    }
    fn default_folders(&self) -> Vec<(PluginFormat, PathBuf)> {
        Vec::new()
    }
    fn scan(&self, folders: &[(PluginFormat, PathBuf)]) -> ScanReport {
        let plugins = folders.iter().filter(|(_, p)| p.ends_with("with-gain")).map(|(_, p)| gain(&p.join("gain.clap").to_string_lossy())).collect();
        ScanReport { plugins, failures: Vec::new(), folders: folders.to_vec() }
    }
    fn instantiate(&self, plugin: &PluginDescriptor, _sr: f32, _channels: usize, _max_block: usize) -> std::result::Result<Box<dyn PluginInstance>, String> {
        if RESCAN_ON_START.swap(false, std::sync::atomic::Ordering::SeqCst) {
            filmcraft_project::plugin::set_scanned(vec![gain("/plugins/elsewhere/gain.clap")]);
            return Err(filmcraft_render::plugins::LIST_CHANGED.into());
        }
        if plugin.path.contains("with-gain") && !REFUSE.load(std::sync::atomic::Ordering::SeqCst) { Ok(Box::new(Gain(0.0))) } else { Err("not here".into()) }
    }
}

/// The registry and the host are process-wide: these tests take turns, and leave no plug-ins
/// listed for the other tests (`effects.list`).
struct Turn {
    _held: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        filmcraft_project::plugin::set_scanned(Vec::new());
    }
}

fn turn() -> Turn {
    static T: std::sync::Mutex<()> = std::sync::Mutex::new(());
    Turn { _held: T.lock().unwrap_or_else(|e| e.into_inner()) }
}

fn demo() -> Session {
    filmcraft_render::plugins::install(Arc::new(StandIn));
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

fn a1_clip(s: &Session) -> u64 {
    s.active_sequence().unwrap().audio_tracks[0].items[0].id.0
}

/// RMS (dB) of the sequence mix's first `frames` samples.
fn mix_db(s: &Session, frames: usize) -> f64 {
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let b = filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 0, frames, &provider);
    let all: Vec<f32> = b.channels.iter().flatten().copied().collect();
    let rms = (all.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / all.len().max(1) as f64).sqrt();
    20.0 * rms.max(1e-12).log10()
}

#[test]
fn a_scanned_plugin_is_listed_applied_by_name_and_changes_the_mix() {
    let _turn = turn();
    let mut s = demo();
    let found = s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    assert_eq!(found["plugins"][0]["name"], "Engine Test Gain");
    let listed = s.execute("plugins.list", json!({})).unwrap();
    assert_eq!(listed["plugins"][0]["effect"], "plugin:clap:test.engine-gain");
    let effects = s.execute("effects.list", json!({"folder": "Audio Plug-ins"})).unwrap();
    assert!(effects.as_array().unwrap().iter().any(|e| e["id"] == "plugin:clap:test.engine-gain"), "{effects}");

    let clip = a1_clip(&s);
    let before = mix_db(&s, 48_000);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Engine Test Gain"})).unwrap();
    let index = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.effects.len() - 1;
    let unity = mix_db(&s, 48_000);
    s.execute("effects.setParam", json!({"clip": clip, "effect": index, "param": "0", "value": -12.0})).unwrap();
    let lowered = mix_db(&s, 48_000);
    assert!((before - unity).abs() < 0.1, "at its default the plug-in passes the clip: {before:.2} / {unity:.2} dB");
    assert!(unity - lowered > 3.0, "-12 dB on the A1 clip lowers the mix: {unity:.2} → {lowered:.2} dB");
}

#[test]
fn a_project_keeps_its_plugin_where_it_is_not_installed() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    let json = s.project.to_json();
    // another computer: nothing found there
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/empty"}]})).unwrap();
    let read = filmcraft_project::Project::from_json(&json).unwrap();
    s.project = Arc::new(read);
    let it = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.clone();
    let e = it.effects.iter().find(|e| e.effect == "plugin:clap:test.engine-gain").expect("kept");
    assert_eq!(e.plugin.as_ref().map(|d| d.name.as_str()), Some("Engine Test Gain"));
    assert!(e.def().is_some_and(|d| d.param("0").is_some()), "its parameters still show");
    let _ = mix_db(&s, 4800);
    let listed = s.execute("plugins.list", json!({})).unwrap();
    assert_eq!(listed["missing"][0]["effect"], "plugin:clap:test.engine-gain", "{listed}");
}

#[test]
fn a_background_scan_is_a_job_that_lists_what_it_found_when_it_ends() {
    let _turn = turn();
    let mut s = demo();
    let started = s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}], "background": true})).unwrap();
    let id = started["job"].as_u64().expect("a job id");
    let job = s.jobs.iter().find(|j| j.id == id).expect("listed with the jobs").clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !job.progress.finished.load(std::sync::atomic::Ordering::Acquire) {
        assert!(std::time::Instant::now() < deadline, "the scan ends");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(job.progress.error.lock().unwrap().is_none());
    assert_eq!(job.progress.status.lock().unwrap().as_str(), "Audio plug-ins found: 1.");
    assert!(filmcraft_project::plugin::is_scanned("plugin:clap:test.engine-gain"));
    // the turn is given back when the job ends
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while crate::audio_plugins::scanning() {
        assert!(std::time::Instant::now() < deadline, "the scan lets go");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(s.execute("plugins.scan", json!({"folders": [], "background": false})).is_ok(), "a waiting scan runs after it");
}

#[test]
fn a_scan_that_cannot_have_the_turn_leaves_the_running_scan_its_turn() {
    let _turn = turn();
    let held = crate::audio_plugins::ScanTurn::take().expect("no scan runs");
    assert!(crate::audio_plugins::ScanTurn::take().is_none(), "one scan at a time");
    assert!(crate::audio_plugins::scanning(), "a refused second scan must not end the first one's turn");
    drop(held);
    assert!(!crate::audio_plugins::scanning());
}

#[test]
fn an_export_says_which_plugins_did_not_run() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    let export = |s: &mut Session, name: &str| {
        let path = dir.join(name).to_string_lossy().into_owned();
        let v = s
            .execute("file.exportMedia", json!({"path": path, "format": "wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "wait": true}))
            .unwrap();
        v["result"]["warnings"].as_array().cloned().unwrap_or_default()
    };
    assert!(export(&mut s, "ran.wav").is_empty(), "the plug-in ran: nothing to say");
    // the plug-in is gone from this computer: the export still writes, and says so
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/empty"}]})).unwrap();
    let warnings = export(&mut s, "through.wav");
    assert!(warnings.iter().any(|w| w.as_str().is_some_and(|w| w.contains("Engine Test Gain") && w.contains("did not run"))), "{warnings:?}");
}

#[test]
fn a_scan_whose_list_cannot_be_saved_says_so() {
    let _turn = turn();
    let mut s = demo();
    // the data folder is a file: the list cannot be written there
    let tmp = tempfile::TempDir::new().unwrap();
    let blocked = tmp.path().join("blocked");
    std::fs::write(&blocked, b"not a folder").unwrap();
    s.prefs_path = Some(blocked.join("preferences.json"));
    let found = s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    assert_eq!(found["saved"], false, "{found}");
    assert!(found["saveError"].as_str().is_some_and(|e| e.contains("audio-plugins.json")), "{found}");
    assert!(crate::audio_plugins::found_text(&crate::audio_plugins::last_scan()).contains("not saved"));
    // a folder that can be written: saved
    let ok = tmp.path().join("ok");
    std::fs::create_dir_all(&ok).unwrap();
    s.prefs_path = Some(ok.join("preferences.json"));
    let found = s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    assert_eq!((found["saved"].clone(), found["saveError"].clone()), (json!(true), serde_json::Value::Null), "{found}");
}

#[test]
fn missing_plugins_on_submixes_and_the_mix_are_listed() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let e = filmcraft_project::find_effect("plugin:clap:test.engine-gain").unwrap().instance();
    let seq = s.state.active_sequence.unwrap();
    let mut p = (*s.project).clone();
    p.sequence_mut(seq).unwrap().master_effects.push(e);
    s.project = Arc::new(p);
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/empty"}]})).unwrap();
    let listed = s.execute("plugins.list", json!({})).unwrap();
    assert_eq!(listed["missing"][0]["effect"], "plugin:clap:test.engine-gain", "{listed}");
}

#[test]
fn a_cancelled_scan_publishes_and_saves_nothing() {
    let _turn = turn();
    let _s = demo();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    let folders = [(PluginFormat::Clap, PathBuf::from("/plugins/with-gain"))];
    // stopped before the first folder, and after the last one (before saving)
    for stop_at in [0, 1] {
        let found = crate::audio_plugins::scan_with(&folders, Some(&dir), &|i, _, _| i < stop_at);
        assert!(found.is_none(), "stop at {stop_at}");
        assert!(!filmcraft_project::plugin::is_scanned("plugin:clap:test.engine-gain"), "nothing published");
        assert!(!dir.join(crate::audio_plugins::CACHE_FILE).exists(), "nothing saved");
    }
    assert!(crate::audio_plugins::scan_with(&folders, Some(&dir), &|_, _, _| true).is_some_and(|f| f.saved));
}

#[test]
fn audio_previews_follow_the_plugins_this_computer_has() {
    let _turn = turn();
    let mut s = demo();
    let seq = s.state.active_sequence.unwrap();
    let hashes = |s: &Session| filmcraft_render::preview::audio_segments(&s.project, seq).into_iter().map(|a| a.hash).collect::<Vec<_>>();
    let plain = hashes(&s);
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    assert_eq!(hashes(&s), plain, "a mix without plug-ins is the same audio whatever was scanned");
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    let with_plugin = hashes(&s);
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/empty"}]})).unwrap();
    let without_plugin = hashes(&s);
    assert_ne!(with_plugin, without_plugin, "the plug-in removed: other audio");
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    assert_eq!(hashes(&s), with_plugin, "installed again: the same audio as before (saved previews are found)");
    // the memo of the open snapshot follows a rescan too
    let memo = s.previews.audio_segments(&s.project, seq).iter().map(|a| a.hash.clone()).collect::<Vec<_>>();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/empty"}]})).unwrap();
    let after = s.previews.audio_segments(&s.project, seq).iter().map(|a| a.hash.clone()).collect::<Vec<_>>();
    assert_ne!(memo, after);
}

#[test]
fn a_saved_scan_entry_that_does_not_name_the_same_library_here_is_not_used() {
    let _turn = turn();
    let _s = demo();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    let real = dir.join("real.clap");
    std::fs::write(&real, b"").unwrap();
    let real = std::fs::canonicalize(&real).unwrap();
    let mut here = gain(&real.to_string_lossy());
    here.uid = "test.here".into();
    let mut relative = gain("plugins/gain.clap");
    relative.uid = "test.relative".into();
    let mut linked = gain(&dir.join("link/../real.clap").to_string_lossy());
    linked.uid = "test.linked".into();
    let saved = crate::audio_plugins::SavedScan { plugins: vec![here, relative, linked], ..Default::default() };
    std::fs::write(dir.join(crate::audio_plugins::CACHE_FILE), serde_json::to_string(&saved).unwrap()).unwrap();
    crate::audio_plugins::use_saved(&dir);
    assert!(filmcraft_project::plugin::is_scanned("plugin:clap:test.here"));
    assert!(!filmcraft_project::plugin::is_scanned("plugin:clap:test.relative"), "a relative path is never authorised");
    assert!(!filmcraft_project::plugin::is_scanned("plugin:clap:test.linked"), "nor a path that is not canonical");
    assert_eq!(crate::audio_plugins::last_scan().failures.len(), 2);
    // the next tests save nowhere, as before
    *crate::audio_plugins::data_dir().lock().unwrap() = None;
}

#[test]
fn writers_saving_the_scan_at_once_each_leave_a_whole_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    let scans: Vec<_> = (0..8)
        .map(|i| {
            let mut p = gain("/plugins/gain.clap");
            p.uid = format!("test.writer-{i}");
            crate::audio_plugins::SavedScan { plugins: vec![p; 50], ..Default::default() }
        })
        .collect();
    std::thread::scope(|s| {
        for scan in &scans {
            let dir = &dir;
            s.spawn(move || {
                for _ in 0..10 {
                    crate::audio_plugins::write_cache(dir, scan).unwrap();
                }
            });
        }
    });
    let text = std::fs::read_to_string(dir.join(crate::audio_plugins::CACHE_FILE)).unwrap();
    let read: crate::audio_plugins::SavedScan = serde_json::from_str(&text).expect("one whole scan");
    assert_eq!(read.plugins.len(), 50);
    assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")), "no temporary file is left");
}

#[test]
fn export_warnings_say_what_the_render_did_not_what_the_scan_says_afterwards() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let mix = |s: &crate::Session| {
        let provider = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources();
        let q = s.project.sequence(seq).unwrap();
        let _ = filmcraft_render::audio::mix_sequence(&s.project, q, 0, 4_800, &provider);
        crate::audio_plugins::export_warnings(&provider.plugins_passed_through())
    };
    // while the render runs, the plug-in is not installed: its chain passes the audio through
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/empty"}]})).unwrap();
    let warnings = mix(&s);
    // installed again before the report is written: the report still says what the render did
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    assert!(warnings.len() == 1 && warnings[0].contains("Engine Test Gain"), "{warnings:?}");
    // a render whose chains ran it says nothing, and another render's pass-through is not its own
    let other = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources();
    filmcraft_render::SourceProvider::plugin_passed_through(&other, "plugin:clap:test.engine-gain", "another render");
    assert!(mix(&s).is_empty(), "the installed plug-in ran in this render");
}

#[test]
fn an_audio_preview_rendered_without_its_plugin_is_not_saved() {
    let _turn = turn();
    let mut s = demo();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("previews");
    s.previews.set_dir(Some(dir.clone()));
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    // only the start of A1's clip
    let start = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.start;
    s.edit_sequence("marks", |q, _, _| {
        q.mark_in = Some(start);
        q.mark_out = Some(start + filmcraft_time::Tick(filmcraft_time::TICKS_PER_SECOND / 2));
        Ok(())
    })
    .unwrap();
    let seq = s.state.active_sequence.unwrap();
    // the scan has the plug-in, but its start fails in this render (the host cannot find it)
    REFUSE.store(true, std::sync::atomic::Ordering::SeqCst);
    let v = s.execute("sequence.renderAudio", json!({"wait": true}));
    REFUSE.store(false, std::sync::atomic::Ordering::SeqCst);
    let v = v.unwrap();
    let id = v["job"].as_u64().expect("a job");
    let j = s.jobs.iter().find(|j| j.id == id).unwrap().to_json();
    assert!(j["result"]["error"].as_str().is_some_and(|e| e.contains("did not run")), "{j}");
    assert!(!s.previews.audio_segments(&s.project, seq).iter().any(|g| s.previews.has_audio(&g.hash)), "nothing saved under the hash");
    assert!(
        std::fs::read_dir(&dir).map_or(true, |d| d.filter_map(std::result::Result::ok).all(|e| !e.file_name().to_string_lossy().ends_with(".part"))),
        "no part file left"
    );
}

#[test]
fn a_start_retried_after_a_rescan_records_what_the_new_entry_did() {
    let _turn = turn();
    let s = demo();
    filmcraft_project::plugin::set_scanned(vec![gain("/plugins/with-gain/gain.clap")]);
    let e = filmcraft_project::find_effect("plugin:clap:test.engine-gain").unwrap().instance();
    // the list changes during the start; the retry starts the new entry, which fails
    RESCAN_ON_START.store(true, std::sync::atomic::Ordering::SeqCst);
    let fx = filmcraft_render::plugins::instantiate(&e, 48_000, 2);
    assert!(!fx.is_running());
    let reason = filmcraft_project::plugin::missing_reason(&e.effect, None);
    assert!(reason.as_deref().is_some_and(|r| r.contains("not here")), "the current entry's failure is known: {reason:?}");
    drop(s);
}

#[test]
fn an_omf_whose_rendered_audio_passed_a_plugin_through_says_so() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    let path = dir.join("mix.omf").to_string_lossy().into_owned();
    let export = |s: &mut Session| {
        let r = s.execute("file.exportOmf", json!({"path": path, "renderAudioEffects": true, "handles": 0, "sequence": seq.0})).unwrap();
        r["report"].as_array().unwrap().iter().filter_map(|w| w.as_str().map(str::to_string)).filter(|w| w.contains("did not run")).collect::<Vec<_>>()
    };
    assert!(export(&mut s).is_empty(), "the plug-in ran");
    REFUSE.store(true, std::sync::atomic::Ordering::SeqCst);
    let warned = export(&mut s);
    REFUSE.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(warned.len() == 1 && warned[0].contains("Engine Test Gain"), "{warned:?}");
}

#[test]
fn a_plugin_id_is_matched_as_written() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    let other = s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:Test.Engine-Gain"}));
    assert!(other.is_err(), "another id is not this plug-in: {other:?}");
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    // built-in effects keep their case-insensitive ids
    s.execute("effects.apply", json!({"clips": [clip], "effect": "Amplify"})).unwrap();
}
