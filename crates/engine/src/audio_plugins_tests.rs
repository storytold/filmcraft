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

/// The stand-in plug-in's executable identity (another value: its file was updated).
static IDENTITY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Makes the next start load an updated file (its identity changes as it starts).
static UPDATED_ON_START: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes the stand-in host refuse every start (a plug-in file removed after the scan).
static REFUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes the stand-in host's next start find the list rescanned meanwhile (the plug-in moved to a
/// folder it cannot start from) and answer [`filmcraft_render::plugins::LIST_CHANGED`].
static RESCAN_ON_START: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A host whose one "plug-in" is a gain in dB, found in any folder named `with-gain`.
struct StandIn;

/// The latency (samples) the stand-in's gain starts with: it delays its output by that much.
static LATENCY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// When set, the next block a stand-in gain processes changes its latency to this (a setting the
/// plug-in took during a render), and instances started afterwards have it too.
static CHANGE_LATENCY_TO: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// While above zero, each stand-in gain adds 480 samples to its latency once, in a block after
/// its settling one, and takes one off this.
static GROW_LATENCY_BLOCKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// While set, a stand-in gain below -10 dB has 480 samples of latency (none above), as a
/// look-ahead setting brings.
static LATENCY_BELOW_MINUS_10: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// While above zero, a stand-in gain adds 480 samples to its latency for one block (after its
/// settling one) and then goes back, once per instance, taking one off this.
static BLIP_LATENCY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// While set, stand-in gains leave their blocks unprocessed (failed blocks, not for good).
static DRY_BLOCKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// When set, the next block a stand-in gain processes makes it fail for good (only that instance).
static FAIL_NEXT_BLOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Gain (dB), delay lines (the latency), failed, blocks processed, grown, last block dry, blip
/// (0 none, 1 in it, 2 done).
struct Gain(f32, Vec<std::collections::VecDeque<f32>>, bool, u32, bool, bool, u8);

impl Gain {
    fn new() -> Self {
        let lat = LATENCY.load(std::sync::atomic::Ordering::SeqCst);
        Gain(0.0, (0..2).map(|_| std::iter::repeat_n(0.0, lat).collect()).collect(), false, 0, false, false, 0)
    }
}

impl PluginInstance for Gain {
    fn set_param(&mut self, index: usize, value: f64) {
        if index == 0 {
            self.0 = value as f32;
            if LATENCY_BELOW_MINUS_10.load(std::sync::atomic::Ordering::SeqCst) {
                let to = if value < -10.0 { 480 } else { 0 };
                self.1.iter_mut().for_each(|l| l.resize(to, 0.0));
            }
        }
    }
    fn output_channels(&self) -> usize {
        2 // stereo
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        let k = 10f32.powf(self.0 / 20.0);
        let to = CHANGE_LATENCY_TO.swap(0, std::sync::atomic::Ordering::SeqCst);
        if to > 0 {
            self.1.iter_mut().for_each(|l| l.resize(to, 0.0));
            LATENCY.store(to, std::sync::atomic::Ordering::SeqCst);
        }
        self.3 += 1;
        if self.3 >= 2
            && !self.4
            && GROW_LATENCY_BLOCKS.try_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
        {
            let to = self.latency() + 480;
            self.1.iter_mut().for_each(|l| l.resize(to, 0.0));
            self.4 = true;
        }
        if self.6 == 1 {
            let to = self.latency() - 480;
            self.1.iter_mut().for_each(|l| l.resize(to, 0.0));
            self.6 = 2;
        } else if self.3 >= 2
            && self.6 == 0
            && BLIP_LATENCY.try_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
        {
            let to = self.latency() + 480;
            self.1.iter_mut().for_each(|l| l.resize(to, 0.0));
            self.6 = 1;
        }
        if FAIL_NEXT_BLOCK.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.2 = true;
        }
        self.5 = DRY_BLOCKS.load(std::sync::atomic::Ordering::SeqCst);
        if self.2 || self.5 {
            return;
        }
        for (c, line) in channels.iter_mut().zip(self.1.iter_mut()) {
            for v in c.iter_mut() {
                line.push_back(*v * k);
                *v = line.pop_front().unwrap_or(0.0);
            }
        }
    }
    fn reset(&mut self) {}
    fn latency(&self) -> usize {
        self.1.first().map_or(0, std::collections::VecDeque::len)
    }
    fn failure(&self) -> Option<&str> {
        self.2.then_some("it failed in this test")
    }
    fn block_failure(&self) -> Option<&str> {
        self.5.then_some("a block failed in this test")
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

/// The mode of each start, in order.
static MODES: std::sync::Mutex<Vec<bool>> = std::sync::Mutex::new(Vec::new());

/// While set, an instance started offline halves its output, so a mix shows which mode ran.
static HALVE_OFFLINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A [`Gain`] started offline.
struct Offline(Gain);

impl PluginInstance for Offline {
    fn set_param(&mut self, index: usize, value: f64) {
        self.0.set_param(index, value);
    }
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        self.0.process(channels);
        if HALVE_OFFLINE.load(std::sync::atomic::Ordering::SeqCst) {
            channels.iter_mut().for_each(|c| c.iter_mut().for_each(|v| *v *= 0.5));
        }
    }
    fn reset(&mut self) {
        self.0.reset();
    }
    fn latency(&self) -> usize {
        self.0.latency()
    }
    fn output_channels(&self) -> usize {
        self.0.output_channels()
    }
    fn failure(&self) -> Option<&str> {
        self.0.failure()
    }
    fn block_failure(&self) -> Option<&str> {
        self.0.block_failure()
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
    fn scan_watched(&self, folders: &[(PluginFormat, PathBuf)], watch: &mut dyn filmcraft_render::plugins::ScanWatch) -> ScanReport {
        let mut report = self.scan(folders);
        let mut left = Vec::new();
        report.plugins.retain(|p| {
            let file = PathBuf::from(&p.path);
            match watch.reading(&file) {
                Some(why) => {
                    left.push((file, why));
                    false
                }
                None => {
                    watch.read();
                    true
                }
            }
        });
        report.failures.extend(left);
        report
    }
    fn executable_identity(&self, plugin: &PluginDescriptor) -> Option<(String, u64, u128)> {
        Some((plugin.path.clone(), IDENTITY.load(std::sync::atomic::Ordering::SeqCst), 0))
    }
    fn instantiate(
        &self,
        plugin: &PluginDescriptor,
        _sr: f32,
        _channels: usize,
        _max_block: usize,
        offline: bool,
    ) -> std::result::Result<Box<dyn PluginInstance>, String> {
        MODES.lock().unwrap_or_else(|e| e.into_inner()).push(offline);
        if UPDATED_ON_START.swap(false, std::sync::atomic::Ordering::SeqCst) {
            IDENTITY.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        if RESCAN_ON_START.swap(false, std::sync::atomic::Ordering::SeqCst) {
            filmcraft_project::plugin::set_scanned(vec![gain("/plugins/elsewhere/gain.clap")]);
            return Err(filmcraft_render::plugins::LIST_CHANGED.into());
        }
        if !plugin.path.contains("with-gain") || REFUSE.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("not here".into());
        }
        Ok(if offline { Box::new(Offline(Gain::new())) } else { Box::new(Gain::new()) })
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
    // that later scan (no folders, nothing found) replaced the last result, not the job's own
    assert_eq!(crate::audio_plugins::last_scan().plugins.len(), 0);
    assert_eq!(crate::audio_plugins::take_job_scan(&job.progress).map(|f| f.plugins.len()), Some(1), "what the job found");
    assert!(crate::audio_plugins::take_job_scan(&job.progress).is_none(), "taken once");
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
    // the form the scan saves
    let real = filmcraft_render::plugins::canonical_path(&real).unwrap();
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
fn a_saved_scan_entry_whose_folder_became_a_link_is_not_used() {
    let _turn = turn();
    let _s = demo();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = filmcraft_render::plugins::canonical_path(tmp.path()).unwrap();
    std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
    std::fs::write(dir.join("elsewhere/gain.clap"), b"").unwrap();
    // the scan saw `plugins/gain.clap`; since, `plugins` was made a link to another folder
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(dir.join("elsewhere"), dir.join("plugins"));
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(dir.join("elsewhere"), dir.join("plugins"));
    #[cfg(not(any(unix, windows)))]
    let linked: std::io::Result<()> = Err(std::io::ErrorKind::Unsupported.into());
    if linked.is_err() {
        return; // no right to make links here (Windows without developer mode)
    }
    let mut d = gain(&dir.join("plugins").join("gain.clap").to_string_lossy());
    d.uid = "test.through-a-link".into();
    let saved = crate::audio_plugins::SavedScan { plugins: vec![d], ..Default::default() };
    std::fs::write(dir.join(crate::audio_plugins::CACHE_FILE), serde_json::to_string(&saved).unwrap()).unwrap();
    crate::audio_plugins::use_saved(&dir);
    assert!(!filmcraft_project::plugin::is_scanned("plugin:clap:test.through-a-link"), "the link's target is not what the scan found");
    assert_eq!(crate::audio_plugins::last_scan().failures.len(), 1);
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
fn an_audio_preview_with_a_block_its_plugin_failed_is_not_saved() {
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
    // the plug-in starts, but leaves its blocks unprocessed (it is not failed for good)
    DRY_BLOCKS.store(true, std::sync::atomic::Ordering::SeqCst);
    let v = s.execute("sequence.renderAudio", json!({"wait": true}));
    DRY_BLOCKS.store(false, std::sync::atomic::Ordering::SeqCst);
    let v = v.unwrap();
    let id = v["job"].as_u64().expect("a job");
    let j = s.jobs.iter().find(|j| j.id == id).unwrap().to_json();
    assert!(j["result"]["error"].as_str().is_some_and(|e| e.contains("did not run") && e.contains("a block failed")), "{j}");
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

#[test]
fn a_fresh_chain_reads_ahead_by_a_plugin_latency_past_the_preroll() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    // a second of latency: twice the plug-in pre-roll
    LATENCY.store(48_000, std::sync::atomic::Ordering::SeqCst);
    let mut item = s.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    item.effects.retain(|e| e.effect == "volume");
    item.effects.push(filmcraft_project::find_effect("plugin:clap:test.engine-gain").unwrap().instance());
    // a step at sample 0: the request's first samples are the step's, not the chain's start
    let read = |x0: i64, len: usize| vec![(0..len as i64).map(|i| if x0 + i >= 0 { 1.0 } else { 0.0 }).collect::<Vec<f32>>(); 2];
    let out = filmcraft_render::audio_fx::process(&item, 0, 512, 48_000, &read);
    LATENCY.store(0, std::sync::atomic::Ordering::SeqCst);
    assert!(out[0].iter().all(|v| (v - 1.0).abs() < 1e-3), "first samples {:?}", &out[0][..4]);
}

#[test]
fn a_latency_change_during_a_request_does_not_misalign_it() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let id = "plugin:clap:test.engine-gain";
    let seq = s.state.active_sequence.unwrap();
    // on a clip (its own chain) and on a track (the mixer's graph), at -6 dB: a bypass that
    // passed the audio through dry would not match
    for on_track in [false, true] {
        let mut p = (*s.project).clone();
        let t = &mut p.sequence_mut(seq).unwrap().audio_tracks[0];
        let mut fx = filmcraft_project::find_effect(id).unwrap().instance();
        fx.params.get_mut("0").unwrap().value = filmcraft_project::ParamValue::Float(-6.0);
        if on_track {
            t.effects.push(fx);
        } else {
            t.items[0].effects.push(fx);
        }
        let project = Arc::new(p);
        let q = project.sequence(seq).unwrap();
        let provider = s.media.provider(project.clone(), s.services.clone()).recording();
        let mix = |start: i64| filmcraft_render::audio::mix_sequence(&project, q, start, 4_096, &provider).channels;
        // compensated, the mix is the same whatever the plug-in's latency
        let reference: Vec<_> = (0..3).map(|k| mix(48_000 + k * 4_096)).collect();
        let first = mix(48_000);
        // from the next block on, 4,800 samples, for the instance running and those started after
        CHANGE_LATENCY_TO.store(4_800, std::sync::atomic::Ordering::SeqCst);
        let changed = mix(48_000 + 4_096);
        let after = mix(48_000 + 2 * 4_096);
        CHANGE_LATENCY_TO.store(0, std::sync::atomic::Ordering::SeqCst);
        LATENCY.store(0, std::sync::atomic::Ordering::SeqCst);
        let same = |a: &Vec<Vec<f32>>, b: &Vec<Vec<f32>>| a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-4);
        assert!(same(&first, &reference[0]), "on_track {on_track}: before");
        assert!(same(&changed, &reference[1]), "on_track {on_track}: the request during which the latency changed");
        assert!(same(&after, &reference[2]), "on_track {on_track}: after");
        assert!(reference[1].iter().flatten().any(|v| v.abs() > 1e-3), "the demo has sound there");
        assert!(provider.plugins_passed_through().is_empty(), "on_track {on_track}: nothing to report");
    }
}

#[test]
fn a_retry_that_recovers_reports_nothing_of_the_attempt_it_replaced() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let id = "plugin:clap:test.engine-gain";
    let seq = s.state.active_sequence.unwrap();
    for on_track in [false, true] {
        let mut p = (*s.project).clone();
        let t = &mut p.sequence_mut(seq).unwrap().audio_tracks[0];
        let mut fx = filmcraft_project::find_effect(id).unwrap().instance();
        fx.params.get_mut("0").unwrap().value = filmcraft_project::ParamValue::Float(-6.0);
        if on_track {
            t.effects.push(fx);
        } else {
            t.items[0].effects.push(fx);
        }
        let project = Arc::new(p);
        let q = project.sequence(seq).unwrap();
        // a latency, which a failing instance loses (its audio passes through, undelayed)
        LATENCY.store(480, std::sync::atomic::Ordering::SeqCst);
        let reference = {
            let provider = s.media.provider(project.clone(), s.services.clone());
            filmcraft_render::audio::mix_sequence(&project, q, 96_000, 4_096, &provider).channels
        };
        let provider = s.media.provider(project.clone(), s.services.clone()).recording();
        let mix = |start: i64| filmcraft_render::audio::mix_sequence(&project, q, start, 4_096, &provider).channels;
        let _ = mix(96_000 - 4_096);
        // the running instance fails in this block: the request is rendered again by a new one,
        // which runs
        FAIL_NEXT_BLOCK.store(true, std::sync::atomic::Ordering::SeqCst);
        let kept = mix(96_000);
        FAIL_NEXT_BLOCK.store(false, std::sync::atomic::Ordering::SeqCst);
        LATENCY.store(0, std::sync::atomic::Ordering::SeqCst);
        let same = kept.iter().flatten().zip(reference.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-4);
        assert!(same, "on_track {on_track}: the new instance's audio");
        let told = provider.plugins_passed_through();
        assert!(told.is_empty(), "on_track {on_track}: the replaced attempt's failure is not reported: {told:?}");
    }
}

#[test]
fn a_plugin_bypassed_for_its_latency_runs_again_when_its_setting_changes() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let id = "plugin:clap:test.engine-gain";
    let with_gain = |db: f64| {
        let mut p = (*s.project).clone();
        let mut fx = filmcraft_project::find_effect(id).unwrap().instance();
        fx.params.get_mut("0").unwrap().value = filmcraft_project::ParamValue::Float(db);
        p.sequence_mut(seq).unwrap().audio_tracks[0].effects.push(fx);
        Arc::new(p)
    };
    let mix = |project: &Arc<filmcraft_project::Project>, start: i64| {
        let provider = s.media.provider(project.clone(), s.services.clone());
        filmcraft_render::audio::mix_sequence(project, project.sequence(seq).unwrap(), start, 4_096, &provider).channels
    };
    // what the second block is with the plug-in running at -11 dB
    let reference = mix(&with_gain(-11.0), 48_000 + 4_096);
    // eleven seconds of latency: past what the mix compensates, so the plug-in is bypassed
    LATENCY.store(11 * 48_000, std::sync::atomic::Ordering::SeqCst);
    let _ = mix(&with_gain(-12.0), 48_000);
    // another setting, with which the plug-in (now without latency) fits: the next block runs it
    LATENCY.store(0, std::sync::atomic::Ordering::SeqCst);
    let lowered = mix(&with_gain(-11.0), 48_000 + 4_096);
    let close = reference.iter().flatten().zip(lowered.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-4);
    let dry = mix(&s.project.clone(), 48_000 + 4_096);
    let differs = dry.iter().flatten().zip(lowered.iter().flatten()).any(|(a, b)| (a - b).abs() > 1e-3);
    assert!(close && differs, "the plug-in runs again");
}

#[test]
fn a_stepped_export_reports_a_plugin_that_did_not_run() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    // the web build's path: the exporter advanced by `pump_jobs`, with a recording provider
    let settings = filmcraft_export::ExportSettings {
        format: filmcraft_export::Format::Mjpeg,
        path: "stepped.mov".into(),
        range: Some(filmcraft_time::TimeRange::new(filmcraft_time::Tick::ZERO, filmcraft_time::Tick::from_units(1, 5))),
        sink: Some(filmcraft_export::OutputSink(Arc::new(|_: &str, _: Vec<u8>| Ok(())))),
        ..Default::default()
    };
    let job = crate::Job::new(s.next_job_id(), "stepped".into(), crate::JobKind::Export);
    let provider = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources().recording();
    let exporter = filmcraft_export::Exporter::new(s.project.clone(), seq, &settings, &job.progress).unwrap();
    REFUSE.store(true, std::sync::atomic::Ordering::SeqCst);
    s.stepped.push(crate::SteppedJob { job: job.id, exporter, provider, progress: job.progress.clone(), result: job.result.clone() });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.pump_jobs(std::time::Duration::from_millis(50)) {
        assert!(std::time::Instant::now() < deadline, "the export ends");
    }
    REFUSE.store(false, std::sync::atomic::Ordering::SeqCst);
    let report = job.result.lock().unwrap().clone().expect("finished").expect("exported");
    assert!(report.warnings.iter().any(|w| w.contains("did not run") && w.contains("Engine Test Gain")), "{:?}", report.warnings);
}

#[test]
fn the_saved_list_makes_its_folder_and_is_never_one_a_start_would_refuse() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("new").join("data");
    let scan = crate::audio_plugins::SavedScan { plugins: vec![gain("/plugins/with-gain/gain.clap")], ..Default::default() };
    crate::audio_plugins::write_cache(&dir, &scan).unwrap();
    assert!(dir.join("audio-plugins.json").is_file(), "saved in a folder made for it");
    // past what a start reads: refused, and the list saved before is kept
    let mut big = gain("/plugins/with-gain/gain.clap");
    big.name = "x".repeat(64 << 20);
    let huge = crate::audio_plugins::SavedScan { plugins: vec![big], ..Default::default() };
    let refused = crate::audio_plugins::write_cache(&dir, &huge).err();
    assert!(refused.as_deref().is_some_and(|e| e.contains("limit")), "{:?}", refused.map(|e| e.len()));
    let kept = std::fs::read_to_string(dir.join("audio-plugins.json")).unwrap();
    assert!(kept.contains("Engine Test Gain"), "the previous list stays");
}

#[test]
fn a_clip_plugin_past_the_latency_limit_is_bypassed_and_said_to() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    // eleven seconds of latency: more than a chain reads ahead
    LATENCY.store(11 * 48_000, std::sync::atomic::Ordering::SeqCst);
    let provider = s.media.full_res_provider(s.project.clone(), s.services.clone()).own_sources().recording();
    let _ = filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 0, 4_800, &provider);
    LATENCY.store(0, std::sync::atomic::Ordering::SeqCst);
    let told = provider.plugins_passed_through();
    assert!(told.len() == 1 && told[0].1.contains("bypassed"), "{told:?}");
}

#[test]
fn a_latency_that_changes_again_in_the_retry_is_reported_out_of_sync() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let id = "plugin:clap:test.engine-gain";
    let seq = s.state.active_sequence.unwrap();
    for on_track in [false, true] {
        let mut p = (*s.project).clone();
        let t = &mut p.sequence_mut(seq).unwrap().audio_tracks[0];
        let fx = filmcraft_project::find_effect(id).unwrap().instance();
        if on_track {
            t.effects.push(fx);
        } else {
            t.items[0].effects.push(fx);
        }
        let project = Arc::new(p);
        let q = project.sequence(seq).unwrap();
        let provider = s.media.provider(project.clone(), s.services.clone()).recording();
        let mix = |start: i64| filmcraft_render::audio::mix_sequence(&project, q, start, 4_096, &provider).channels;
        let _ = mix(48_000);
        // the latency changes in the request, and again in the one rendered again for it
        GROW_LATENCY_BLOCKS.store(2, std::sync::atomic::Ordering::SeqCst);
        let _ = mix(48_000 + 4_096);
        GROW_LATENCY_BLOCKS.store(0, std::sync::atomic::Ordering::SeqCst);
        let told = provider.plugins_passed_through();
        assert!(told.iter().any(|(k, w)| k.starts_with(filmcraft_render::plugins::OUT_OF_SYNC) && w.contains("out of sync")), "on_track {on_track}: {told:?}");
        let warnings = crate::audio_plugins::export_warnings(&told);
        assert!(warnings.iter().any(|w| w.contains("out of sync") && !w.contains("did not run")), "{warnings:?}");
    }
}

#[test]
fn a_stereo_plugin_refused_on_surround_for_its_latency_runs_once_its_values_drop_it() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let id = "plugin:clap:test.engine-gain";
    let seq = s.state.active_sequence.unwrap();
    LATENCY_BELOW_MINUS_10.store(true, std::sync::atomic::Ordering::SeqCst);
    // (cleared even when an assertion fails, so the next test's stand-ins are not affected)
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            LATENCY_BELOW_MINUS_10.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let _clear = Clear;
    for on_track in [false, true] {
        let mut p = (*s.project).clone();
        let t = &mut p.sequence_mut(seq).unwrap().audio_tracks[0];
        t.channels = filmcraft_project::AudioChannels::Surround51;
        let mut fx = filmcraft_project::find_effect(id).unwrap().instance();
        fx.params.get_mut("0").unwrap().value = filmcraft_project::ParamValue::Float(-12.0);
        if on_track {
            t.effects.push(fx);
        } else {
            t.items[0].effects.push(fx);
        }
        let mut project = Arc::new(p);
        let rms =
            |b: &[Vec<f32>]| (b.iter().flatten().map(|v| f64::from(*v).powi(2)).sum::<f64>() / b.iter().map(Vec::len).sum::<usize>().max(1) as f64).sqrt();
        // its latency at -12 dB, on 5.1 audio it writes two channels of: passes through, said so
        let provider = s.media.provider(project.clone(), s.services.clone()).recording();
        let refused = filmcraft_render::audio::mix_sequence(&project, project.sequence(seq).unwrap(), 48_000, 4_096, &provider).channels;
        let told = provider.plugins_passed_through();
        assert!(told.iter().any(|(_, w)| w.contains("fewer channels")), "on_track {on_track}: {told:?}");
        // -6 dB brings no latency: the same mix, its values changed, runs it
        let q = Arc::make_mut(&mut project).sequence_mut(seq).unwrap();
        let t = &mut q.audio_tracks[0];
        let fx = if on_track { t.effects.last_mut() } else { t.items[0].effects.last_mut() }.unwrap();
        fx.params.get_mut("0").unwrap().value = filmcraft_project::ParamValue::Float(-6.0);
        let provider = s.media.provider(project.clone(), s.services.clone()).recording();
        let runs = filmcraft_render::audio::mix_sequence(&project, project.sequence(seq).unwrap(), 48_000 + 4_096, 4_096, &provider).channels;
        let told = provider.plugins_passed_through();
        assert!(told.is_empty(), "on_track {on_track}: {told:?}");
        let dry = {
            let mut p = (*project).clone();
            let t = &mut p.sequence_mut(seq).unwrap().audio_tracks[0];
            if on_track {
                t.effects.pop();
            } else {
                t.items[0].effects.pop();
            }
            let p = Arc::new(p);
            let provider = s.media.provider(p.clone(), s.services.clone());
            filmcraft_render::audio::mix_sequence(&p, p.sequence(seq).unwrap(), 48_000 + 4_096, 4_096, &provider).channels
        };
        assert!(rms(&dry) > 1e-3, "the demo has sound there");
        let drop = 20.0 * (rms(&dry) / rms(&runs)).log10();
        assert!(drop > 1.0, "on_track {on_track}: it runs at -6 dB (a {drop:.2} dB drop)");
        assert!(rms(&refused) > 1e-3);
    }
}

#[test]
fn a_command_cannot_turn_the_startup_scan_on() {
    let mut s = Session::default();
    for p in [json!({"key": "plugins.scanAtStartup", "value": true}), json!({"values": {"plugins.scanAtStartup": true}})] {
        let e = s.execute("prefs.set", p.clone());
        assert!(e.as_ref().is_err_and(|e| e.to_string().contains("Settings")), "{p}: {e:?}");
        assert!(!s.prefs.plugins.scan_at_startup);
    }
    // the person turns it on; a command may turn it off again
    let mut prefs = s.prefs.clone();
    prefs.plugins.scan_at_startup = true;
    s.set_prefs(prefs).unwrap();
    s.execute("prefs.set", json!({"key": "plugins.scanAtStartup", "value": false})).unwrap();
    assert!(!s.prefs.plugins.scan_at_startup);
}

#[test]
fn a_latency_that_changes_and_changes_back_within_a_request_is_not_missed() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let id = "plugin:clap:test.engine-gain";
    let seq = s.state.active_sequence.unwrap();
    for on_track in [false, true] {
        let mut p = (*s.project).clone();
        let t = &mut p.sequence_mut(seq).unwrap().audio_tracks[0];
        let fx = filmcraft_project::find_effect(id).unwrap().instance();
        if on_track {
            t.effects.push(fx);
        } else {
            t.items[0].effects.push(fx);
        }
        let project = Arc::new(p);
        let q = project.sequence(seq).unwrap();
        let provider = s.media.provider(project.clone(), s.services.clone()).recording();
        let mix = |start: i64| filmcraft_render::audio::mix_sequence(&project, q, start, 4_096, &provider).channels;
        let _ = mix(48_000);
        // in the request and in the one rendered again for it, the latency changes for one block
        // and is back by the end
        BLIP_LATENCY.store(2, std::sync::atomic::Ordering::SeqCst);
        let _ = mix(48_000 + 4_096);
        BLIP_LATENCY.store(0, std::sync::atomic::Ordering::SeqCst);
        let told = provider.plugins_passed_through();
        assert!(told.iter().any(|(k, _)| k.starts_with(filmcraft_render::plugins::OUT_OF_SYNC)), "on_track {on_track}: {told:?}");
    }
}

#[test]
fn a_scan_does_not_save_over_a_list_another_process_saved_while_it_ran() {
    let _turn = turn();
    let _ = demo();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    let theirs = crate::audio_plugins::SavedScan { plugins: vec![gain("/elsewhere/gain.clap")], ..Default::default() };
    let folders = [(PluginFormat::Clap, std::path::PathBuf::from("/plugins/with-gain"))];
    // another process saves its scan while this one runs
    let scan = crate::audio_plugins::scan_with(&folders, Some(&dir), &|i, _, _| {
        if i == 0 {
            crate::audio_plugins::write_cache(&dir, &theirs).unwrap();
        }
        true
    })
    .unwrap();
    assert!(!scan.saved && scan.save_error.as_deref().is_some_and(|e| e.contains("another FilmCraft")), "{:?}", scan.save_error);
    let kept: crate::audio_plugins::SavedScan = serde_json::from_str(&std::fs::read_to_string(dir.join(crate::audio_plugins::CACHE_FILE)).unwrap()).unwrap();
    assert_eq!(kept.plugins[0].path, "/elsewhere/gain.clap", "theirs is kept");
    // with nobody else saving, it saves
    let scan = crate::audio_plugins::scan_with(&folders, Some(&dir), &|_, _, _| true).unwrap();
    assert!(scan.saved, "{:?}", scan.save_error);
}

#[test]
fn an_effect_after_a_plugin_with_latency_is_automated_at_the_time_it_hears() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let id = "plugin:clap:test.engine-gain";
    let seq = s.state.active_sequence.unwrap();
    for on_track in [false, true] {
        let mut p = (*s.project).clone();
        let t = &mut p.sequence_mut(seq).unwrap().audio_tracks[0];
        // the plug-in (0 dB: only its delay), then Amplify stepping from 0 to -12 dB at 1.5 s
        let plugin = filmcraft_project::find_effect(id).unwrap().instance();
        let mut amp = filmcraft_project::find_effect("amplify").unwrap().instance();
        let gain = amp.params.get_mut("gain").unwrap();
        let step = |t: i64, v: f64| {
            let mut k = filmcraft_project::Keyframe::new(filmcraft_time::Tick::from_units(t, 48_000), filmcraft_project::ParamValue::Float(v));
            k.interp = filmcraft_project::Interpolation::Hold;
            k
        };
        // a clip's effects are evaluated at its media time, a track's at timeline time: the step
        // where the timeline is at 1.5 s
        let at = if on_track { 72_000 } else { t.items[0].source_time_at(filmcraft_time::Tick::from_units(72_000, 48_000)).to_units_floor(48_000) };
        gain.keyframes = vec![step(0, 0.0), step(at, -12.0)];
        let fx = if on_track { &mut t.effects } else { &mut t.items[0].effects };
        fx.push(plugin);
        fx.push(amp);
        let project = Arc::new(p);
        let q = project.sequence(seq).unwrap();
        // the same mix whatever the plug-in's latency: compensated, Amplify steps where it heard 1.5 s
        let mix = |latency: usize| {
            LATENCY.store(latency, std::sync::atomic::Ordering::SeqCst);
            let provider = s.media.provider(project.clone(), s.services.clone());
            let out: Vec<_> = (0..4).map(|k| filmcraft_render::audio::mix_sequence(&project, q, 60_000 + k * 8_192, 8_192, &provider).channels).collect();
            LATENCY.store(0, std::sync::atomic::Ordering::SeqCst);
            out
        };
        let none = mix(0);
        // (not a multiple of the 64- and 256-sample parameter grids)
        let delayed = mix(9_601);
        let flat = |m: &Vec<Vec<Vec<f32>>>| m.iter().flat_map(|b| b[0].clone()).collect::<Vec<f32>>();
        let (a, b) = (flat(&none), flat(&delayed));
        assert!(a.iter().any(|v| v.abs() > 1e-3), "the demo has sound there");
        let worst = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-4, "on_track {on_track}: off by {worst}");
    }
}

#[test]
fn a_scan_waits_for_another_process_saving_and_then_does_not_save_over_it() {
    let _turn = turn();
    let _ = demo();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    // another process is saving: it holds the lock
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(crate::audio_plugins::LOCK_FILE)).unwrap();
    lock.lock().unwrap();
    let folders = [(PluginFormat::Clap, std::path::PathBuf::from("/plugins/with-gain"))];
    let (done, finished) = std::sync::mpsc::channel();
    let (started, ready) = std::sync::mpsc::channel();
    let ours = {
        let dir = dir.clone();
        std::thread::spawn(move || {
            // (its progress comes after it read the saved list it replaces)
            let scan = crate::audio_plugins::scan_with(&folders, Some(&dir), &|_, _, _| {
                let _ = started.send(());
                true
            })
            .unwrap();
            done.send(()).unwrap();
            scan
        })
    };
    // the scan has read the list it replaces before the other process saves
    ready.recv().unwrap();
    assert!(finished.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "it waits for the lock");
    // the other process saves its list and lets go
    let theirs = crate::audio_plugins::SavedScan { plugins: vec![gain("/elsewhere/gain.clap")], ..Default::default() };
    crate::audio_plugins::write_cache(&dir, &theirs).unwrap();
    drop(lock);
    let scan = ours.join().unwrap();
    assert!(!scan.saved && scan.save_error.as_deref().is_some_and(|e| e.contains("another FilmCraft")), "{:?}", scan.save_error);
    let kept: crate::audio_plugins::SavedScan = serde_json::from_str(&std::fs::read_to_string(dir.join(crate::audio_plugins::CACHE_FILE)).unwrap()).unwrap();
    assert_eq!(kept.plugins[0].path, "/elsewhere/gain.clap", "theirs is kept");
}

/// A1's clip with the stand-in plug-in, In/Out around its first half second, previews in `dir`.
fn with_plugin_and_previews(dir: &std::path::Path) -> (Session, ItemId) {
    let mut s = demo();
    s.previews.set_dir(Some(dir.to_path_buf()));
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    let start = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.start;
    s.edit_sequence("marks", |q, _, _| {
        q.mark_in = Some(start);
        q.mark_out = Some(start + filmcraft_time::Tick(filmcraft_time::TICKS_PER_SECOND / 2));
        Ok(())
    })
    .unwrap();
    let seq = s.state.active_sequence.unwrap();
    (s, seq)
}

#[test]
fn an_updated_plugin_file_changes_the_audio_hashes_of_the_same_snapshot() {
    let _turn = turn();
    let tmp = tempfile::TempDir::new().unwrap();
    let (s, seq) = with_plugin_and_previews(&tmp.path().join("previews"));
    let hashes = || s.previews.audio_segments(&s.project, seq).iter().map(|g| g.hash.clone()).collect::<Vec<_>>();
    let before = hashes();
    assert_eq!(before, hashes(), "the same snapshot and files: the same hashes");
    // the plug-in's file is replaced (nothing loaded it yet): the same project, the same scan
    IDENTITY.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    assert_ne!(before, hashes(), "the memo does not keep the old executable's hashes");
}

#[test]
fn an_audio_preview_rendered_by_a_plugin_updated_as_it_started_is_not_saved() {
    let _turn = turn();
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("previews");
    let (mut s, _) = with_plugin_and_previews(&dir);
    // the hashes are chosen for the file on disk; it is replaced before the render loads it
    UPDATED_ON_START.store(true, std::sync::atomic::Ordering::SeqCst);
    let v = s.execute("sequence.renderAudio", json!({"wait": true}));
    UPDATED_ON_START.store(false, std::sync::atomic::Ordering::SeqCst);
    let id = v.unwrap()["job"].as_u64().expect("a job");
    let j = s.jobs.iter().find(|j| j.id == id).unwrap().to_json();
    assert!(j["result"]["error"].as_str().is_some_and(|e| e.contains("file changed")), "{j}");
    let files: Vec<String> = std::fs::read_dir(&dir)
        .map(|d| d.filter_map(std::result::Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    assert!(files.is_empty(), "no preview and no part file: {files:?}");
}

#[test]
fn a_plugin_on_the_mix_is_heard_and_its_latency_compensated() {
    let _turn = turn();
    let mut s = demo();
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let mix = |s: &Session| {
        let provider = s.media.provider(s.project.clone(), s.services.clone()).recording();
        let out = filmcraft_render::audio::mix_sequence(&s.project, s.active_sequence().unwrap(), 48_000, 4_096, &provider).channels;
        assert!(provider.plugins_passed_through().is_empty());
        out
    };
    let dry = mix(&s);
    assert!(dry.iter().flatten().any(|v| v.abs() > 1e-3), "the demo has sound there");
    // a quarter of a second of delay, which the mix has to read ahead by
    LATENCY.store(12_000, std::sync::atomic::Ordering::SeqCst);
    s.execute("mixer.addInsert", json!({"strip": "Mix", "effect": "plugin:clap:test.engine-gain"})).unwrap();
    s.execute("mixer.setInsert", json!({"strip": "Mix", "slot": 0, "params": {"0": -6.0}})).unwrap();
    let wet = mix(&s);
    LATENCY.store(0, std::sync::atomic::Ordering::SeqCst);
    let k = 10f32.powf(-6.0 / 20.0);
    let aligned = dry.iter().flatten().zip(wet.iter().flatten()).all(|(d, w)| (d * k - w).abs() < 1e-3);
    assert!(aligned, "the Mix insert lowers every sample in place");
}

/// RMS (dB) of the mix's `n` samples from `start`, as playback renders them or written out.
fn mix_db_at(s: &Session, start: i64, n: usize, offline: bool) -> f64 {
    let provider = s.media.provider(s.project.clone(), s.services.clone());
    let q = s.active_sequence().unwrap();
    let b = if offline {
        filmcraft_render::audio::mix_sequence(&s.project, q, start, n, &filmcraft_render::OfflineSources(&provider))
    } else {
        filmcraft_render::audio::mix_sequence(&s.project, q, start, n, &provider)
    };
    let all: Vec<f32> = b.channels.iter().flatten().copied().collect();
    let rms = (all.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / all.len().max(1) as f64).sqrt();
    20.0 * rms.max(1e-12).log10()
}

#[test]
fn an_export_and_render_audio_start_plugins_offline_and_playback_does_not() {
    let _turn = turn();
    let mut s = demo();
    let tmp = tempfile::TempDir::new().unwrap();
    s.previews.set_dir(Some(tmp.path().join("previews")));
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    let clip = a1_clip(&s);
    s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
    let start = s.active_sequence().unwrap().find_item(ClipId(clip)).unwrap().1.start;
    s.edit_sequence("marks", |q, _, _| {
        q.mark_in = Some(start);
        q.mark_out = Some(start + filmcraft_time::Tick(filmcraft_time::TICKS_PER_SECOND / 2));
        Ok(())
    })
    .unwrap();
    let modes = || std::mem::take(&mut *MODES.lock().unwrap_or_else(|e| e.into_inner()));
    modes();
    let _ = mix_db(&s, 48_000);
    let playback = modes();
    assert!(!playback.is_empty() && !playback.contains(&true), "{playback:?}");
    let path = tmp.path().join("out.wav").to_string_lossy().into_owned();
    s.execute("file.exportMedia", json!({"path": path, "format": "wav", "range": "custom", "startSeconds": 0, "endSeconds": 0.25, "wait": true})).unwrap();
    let export = modes();
    assert!(!export.is_empty() && !export.contains(&false), "export: {export:?}");
    // (the export's idle instance would serve the preview: a rescan retires it)
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    modes();
    s.execute("sequence.renderAudio", json!({"wait": true})).unwrap();
    let preview = modes();
    assert!(!preview.is_empty() && !preview.contains(&false), "Render Audio: {preview:?}");
    // AAF / OMF essence rendered with the clip effects is written out too
    s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
    modes();
    let path = tmp.path().join("out.omf").to_string_lossy().into_owned();
    let seq = s.state.active_sequence.unwrap();
    s.execute("file.exportOmf", json!({"path": path, "renderAudioEffects": true, "handles": 0, "sequence": seq.0})).unwrap();
    let omf = modes();
    assert!(!omf.is_empty() && !omf.contains(&false), "OMF: {omf:?}");
}

#[test]
fn playback_and_a_written_out_render_never_continue_each_others_plugins() {
    let _turn = turn();
    const N: usize = 4800;
    for on_track in [false, true] {
        let mut s = demo();
        s.execute("plugins.scan", json!({"folders": [{"format": "clap", "path": "/plugins/with-gain"}]})).unwrap();
        let reference: Vec<f64> = (0..3).map(|i| mix_db_at(&s, i * N as i64, N, false)).collect();
        if on_track {
            let e = filmcraft_project::find_effect("plugin:clap:test.engine-gain").unwrap().instance();
            let seq = s.state.active_sequence.unwrap();
            let mut p = (*s.project).clone();
            p.sequence_mut(seq).unwrap().audio_tracks[0].effects.push(e);
            s.project = Arc::new(p);
        } else {
            let clip = a1_clip(&s);
            s.execute("effects.apply", json!({"clips": [clip], "effect": "plugin:clap:test.engine-gain"})).unwrap();
        }
        HALVE_OFFLINE.store(true, std::sync::atomic::Ordering::SeqCst);
        // each request starts where the one before, in the other mode, ended
        let heard = mix_db_at(&s, 0, N, false);
        let written = mix_db_at(&s, N as i64, N, true);
        let again = mix_db_at(&s, 2 * N as i64, N, false);
        HALVE_OFFLINE.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!((heard - reference[0]).abs() < 0.01, "track {on_track}: {heard} {reference:?}");
        assert!(reference[1] - written > 1.0, "track {on_track}: the offline instance ran: {written} {reference:?}");
        assert!((again - reference[2]).abs() < 0.01, "track {on_track}: the realtime one ran: {again} {reference:?}");
    }
}

/// A stand-in whose scan reads the file `a.clap` of a CLAP folder, then `b.clap`, telling the
/// watch; `seen` gets what was read and what was saved by then.
fn watched_reads(watch: &mut dyn filmcraft_render::plugins::ScanWatch, folder: &std::path::Path, read: &mut Vec<String>) -> Vec<String> {
    let mut left_alone = Vec::new();
    for name in ["a.clap", "b.clap"] {
        match watch.reading(&folder.join(name)) {
            Some(why) => left_alone.push(why),
            None => {
                read.push(name.into());
                watch.read();
            }
        }
    }
    left_alone
}

#[test]
fn a_file_a_scan_stopped_in_is_left_alone_until_it_changes() {
    use crate::audio_plugins::marker::{CRASHED_FILE, LOCK_FILE, Marker, SCANNING_FILE};
    let tmp = tempfile::TempDir::new().unwrap();
    let (data, plugins) = (tmp.path().join("data"), tmp.path().join("plugins"));
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(plugins.join("a.clap"), "one").unwrap();
    std::fs::write(plugins.join("b.clap"), "two").unwrap();
    // a scan that ends leaves no note
    let mut read = Vec::new();
    assert!(watched_reads(&mut Marker::open(&data), &plugins, &mut read).is_empty());
    assert!(!data.join(SCANNING_FILE).exists());
    // a crash while reading a.clap: the note stays, the process (and its lock) ends
    let mut crashed = Marker::open(&data);
    assert!(filmcraft_render::plugins::ScanWatch::reading(&mut crashed, &plugins.join("a.clap")).is_none());
    drop(crashed);
    assert!(data.join(SCANNING_FILE).exists());
    for scan in ["the next", "and the one after"] {
        let mut read = Vec::new();
        let left = watched_reads(&mut Marker::open(&data), &plugins, &mut read);
        assert_eq!(read, ["b.clap"], "{scan} scan");
        assert!(left.len() == 1 && left[0].contains("crashed during the last scan"), "{left:?}");
    }
    // an updated plug-in is read again
    std::fs::write(plugins.join("a.clap"), "a newer one").unwrap();
    let mut read = Vec::new();
    assert!(watched_reads(&mut Marker::open(&data), &plugins, &mut read).is_empty());
    assert_eq!(read, ["a.clap", "b.clap"]);
    assert_eq!(std::fs::read_to_string(data.join(CRASHED_FILE)).unwrap(), "[]");
    // a note whose scan still runs (its lock is held) is no crash
    let mut running = Marker::open(&data);
    assert!(filmcraft_render::plugins::ScanWatch::reading(&mut running, &plugins.join("a.clap")).is_none());
    assert!(data.join(LOCK_FILE).exists());
    let mut read = Vec::new();
    assert!(watched_reads(&mut Marker::open(&data), &plugins, &mut read).is_empty());
    assert!(data.join(SCANNING_FILE).exists(), "the other scan's note is not touched");
}

#[test]
fn each_format_is_saved_as_it_ends_and_a_cancelled_scan_puts_the_old_list_back() {
    let _turn = turn();
    filmcraft_render::plugins::install(Arc::new(StandIn));
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    let mut old = gain("/plugins/old/gain.vst3");
    old.uid = "old".into();
    let list = crate::audio_plugins::SavedScan { plugins: vec![old], ..Default::default() };
    crate::audio_plugins::write_cache(&dir, &list).unwrap();
    let cache = dir.join(crate::audio_plugins::CACHE_FILE);
    let previous = std::fs::read_to_string(&cache).unwrap();
    // two formats, read in their sorted order: VST3 (where the stand-in finds a plug-in), then CLAP
    let folders = vec![(PluginFormat::Vst3, PathBuf::from("/plugins/with-gain")), (PluginFormat::Clap, PathBuf::from("/plugins/empty"))];
    assert!(PluginFormat::Vst3 < PluginFormat::Clap);
    let midway = std::sync::Mutex::new(String::new());
    let found = crate::audio_plugins::scan_with(&folders, Some(&dir), &|i, _, _| {
        if i == 1 {
            *midway.lock().unwrap() = std::fs::read_to_string(&cache).unwrap();
        }
        i == 0
    });
    assert!(found.is_none(), "cancelled after the first format");
    let midway = midway.into_inner().unwrap();
    assert_ne!(midway, previous, "VST3 was saved as it ended");
    let midway: crate::audio_plugins::SavedScan = serde_json::from_str(&midway).unwrap();
    let uids: Vec<&str> = midway.plugins.iter().map(|p| p.uid.as_str()).collect();
    // what was found, and the old entries of the format still to read
    assert_eq!(uids, ["test.engine-gain", "old"]);
    assert_eq!(std::fs::read_to_string(&cache).unwrap(), previous, "cancel keeps the previous list");
    // and a scan that goes on ends with the whole result
    let found = crate::audio_plugins::scan_with(&folders, Some(&dir), &|_, _, _| true).unwrap();
    assert!(found.saved, "{:?}", found.save_error);
}

#[test]
fn a_scan_leaves_alone_the_file_the_last_one_stopped_in() {
    use crate::audio_plugins::marker::SCANNING_FILE;
    let _turn = turn();
    filmcraft_render::plugins::install(Arc::new(StandIn));
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    // what a scan that crashed while reading the file leaves behind
    let note = serde_json::json!({"path": "/plugins/with-gain/gain.clap", "size": 0, "modified": 0});
    std::fs::write(dir.join(SCANNING_FILE), note.to_string()).unwrap();
    let folders = vec![(PluginFormat::Clap, PathBuf::from("/plugins/with-gain"))];
    for scan in ["the next", "the one after"] {
        let found = crate::audio_plugins::scan_with(&folders, Some(&dir), &|_, _, _| true).unwrap();
        assert!(found.plugins.is_empty(), "{scan} scan read it: {:?}", found.plugins);
        assert!(found.failures.iter().any(|(p, why)| p.ends_with("gain.clap") && why.contains("crashed")), "{scan}: {:?}", found.failures);
    }
}
