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
        if plugin.path.contains("with-gain") { Ok(Box::new(Gain(0.0))) } else { Err("not here".into()) }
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
