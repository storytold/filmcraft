//! The host against a real plug-in: `tests/fixture`, a gain built here as a VST3, a CLAP and an
//! LV2 plug-in and installed into temporary plug-in folders (vendor sub-folders included, as real
//! installers do). Linux only: the bundle layouts differ per OS and only this one is exercised.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use filmcraft_audio_dsp::AudioEffect;
use filmcraft_media::MediaSource;
use filmcraft_media::generators::{Generator, GeneratorSource};
use filmcraft_project::keyframe::ParamValue;
use filmcraft_project::plugin::{PluginDescriptor, PluginFormat};
use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_render::SourceMap;
use filmcraft_render::plugins::{PluginHost, ScanReport};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

const SR: u32 = 48_000;

const MANIFEST_TTL: &str = r#"@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
<urn:filmcraft:test-gain> a lv2:Plugin ; lv2:binary <test-gain.so> ; rdfs:seeAlso <dsp.ttl> .
"#;

const DSP_TTL: &str = r#"@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix atom: <http://lv2plug.in/ns/ext/atom#> .
@prefix patch: <http://lv2plug.in/ns/ext/patch#> .
@prefix urid: <http://lv2plug.in/ns/ext/urid#> .
@prefix doap: <http://usefulinc.com/ns/doap#> .
@prefix units: <http://lv2plug.in/ns/extensions/units#> .
@prefix plug: <urn:filmcraft:test-gain:> .

plug:trim a lv2:Parameter ; rdfs:label "Trim" ; rdfs:range atom:Float ;
    lv2:default 0.0 ; lv2:minimum -24.0 ; lv2:maximum 0.0 ; units:unit units:db .

<urn:filmcraft:test-gain#ui> a <http://lv2plug.in/ns/extensions/ui#X11UI> ;
    <http://lv2plug.in/ns/extensions/ui#binary> <test-gain.so> ; lv2:requiredFeature urid:map .

<urn:filmcraft:test-gain> a lv2:Plugin , lv2:AmplifierPlugin ;
    <http://lv2plug.in/ns/extensions/ui#ui> <urn:filmcraft:test-gain#ui> ;
    doap:name "FilmCraft Test Gain" ;
    lv2:requiredFeature urid:map ;
    patch:writable plug:trim ;
    lv2:port [ a lv2:InputPort , lv2:AudioPort ; lv2:index 0 ; lv2:symbol "in_l" ; lv2:name "In L" ] ,
        [ a lv2:InputPort , lv2:AudioPort ; lv2:index 1 ; lv2:symbol "in_r" ; lv2:name "In R" ] ,
        [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 2 ; lv2:symbol "out_l" ; lv2:name "Out L" ] ,
        [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 3 ; lv2:symbol "out_r" ; lv2:name "Out R" ] ,
        [ a lv2:InputPort , lv2:ControlPort ; lv2:index 4 ; lv2:symbol "gain" ; lv2:name "Gain" ;
          lv2:default 0.0 ; lv2:minimum -24.0 ; lv2:maximum 12.0 ; units:unit units:db ] ,
        [ a lv2:InputPort , atom:AtomPort ; atom:bufferType atom:Sequence ; atom:supports patch:Message ;
          lv2:designation lv2:control ; lv2:index 5 ; lv2:symbol "control" ; lv2:name "Control" ] ,
        [ a lv2:OutputPort , lv2:ControlPort ; lv2:index 6 ; lv2:symbol "latency" ; lv2:name "Latency" ;
          lv2:portProperty lv2:reportsLatency , lv2:integer ] ,
        [ a lv2:InputPort , lv2:ControlPort ; lv2:index 7 ; lv2:symbol "enabled" ; lv2:name "Enabled" ;
          lv2:designation lv2:enabled ; lv2:default 1 ; lv2:minimum 0 ; lv2:maximum 1 ; lv2:portProperty lv2:toggled ] .
"#;

/// Builds the fixture library once per test process.
fn library() -> &'static Path {
    static LIB: OnceLock<PathBuf> = OnceLock::new();
    LIB.get_or_init(|| {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixture/Cargo.toml");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("plugin-fixture");
        std::fs::create_dir_all(&target).unwrap();
        // one build at a time across test processes sharing the target
        let lock = std::fs::File::options().read(true).write(true).create(true).truncate(false).open(target.join(".build.lock")).unwrap();
        lock.lock().unwrap();
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let out = std::process::Command::new(cargo)
            .args(["build", "--quiet", "--message-format=json", "--manifest-path"])
            .arg(&manifest)
            .arg("--target-dir")
            .arg(&target)
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_TARGET_DIR")
            .stderr(std::process::Stdio::inherit())
            .output()
            .unwrap();
        assert!(out.status.success(), "building the fixture plug-in failed");
        // where cargo wrote it (under the selected target's folder when `CARGO_BUILD_TARGET` is set)
        let built = fixture_artifact(&String::from_utf8_lossy(&out.stdout)).expect("cargo names the fixture library it built");
        // a private copy: the host keeps libraries loaded, and another process may rebuild
        let copy = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("plugin-fixture-{}.so", std::process::id()));
        std::fs::copy(built, &copy).unwrap();
        copy
    })
}

/// The fixture's dynamic library in cargo's `--message-format=json` build output.
fn fixture_artifact(messages: &str) -> Option<PathBuf> {
    messages.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).find_map(|m| {
        if m["reason"] != "compiler-artifact" || m["target"]["name"] != "filmcraft_plugin_fixture" {
            return None;
        }
        let files = m["filenames"].as_array()?;
        files.iter().filter_map(serde_json::Value::as_str).find(|f| f.ends_with(std::env::consts::DLL_SUFFIX)).map(PathBuf::from)
    })
}

#[test]
fn the_fixture_library_is_found_where_cargo_says_it_built_it() {
    let line = |name: &str, file: &str| serde_json::json!({"reason": "compiler-artifact", "target": {"name": name}, "filenames": [file]}).to_string();
    let lib = format!("/t/x86_64-unknown-linux-gnu/debug/libfilmcraft_plugin_fixture{}", std::env::consts::DLL_SUFFIX);
    let out = [line("other", "/t/debug/libother.rlib"), "not json".into(), line("filmcraft_plugin_fixture", &lib)].join("\n");
    assert_eq!(fixture_artifact(&out), Some(PathBuf::from(&lib)), "the selected target's folder, not target/debug");
    assert_eq!(fixture_artifact(&line("other", "/t/debug/libother.so")), None);
}

/// Installs the fixture as the three formats under `root`, each in a vendor sub-folder.
fn install(root: &Path) -> Vec<(PluginFormat, PathBuf)> {
    let lib = library();
    let vst3 = root.join("vst3");
    let contents = vst3.join(format!("FilmCraft/Test Gain.vst3/Contents/{}-linux", std::env::consts::ARCH));
    std::fs::create_dir_all(&contents).unwrap();
    std::fs::copy(lib, contents.join("Test Gain.so")).unwrap();
    let clap = root.join("clap");
    std::fs::create_dir_all(clap.join("FilmCraft")).unwrap();
    std::fs::copy(lib, clap.join("FilmCraft/test-gain.clap")).unwrap();
    let lv2 = root.join("lv2");
    let bundle = lv2.join("Test Gain.lv2");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::copy(lib, bundle.join("test-gain.so")).unwrap();
    std::fs::write(bundle.join("manifest.ttl"), MANIFEST_TTL).unwrap();
    std::fs::write(bundle.join("dsp.ttl"), DSP_TTL).unwrap();
    vec![(PluginFormat::Vst3, vst3), (PluginFormat::Clap, clap), (PluginFormat::Lv2, lv2)]
}

/// The folders [`install`] made under `root`.
fn install_folders(root: &Path) -> Vec<(PluginFormat, PathBuf)> {
    vec![(PluginFormat::Vst3, root.join("vst3")), (PluginFormat::Clap, root.join("clap")), (PluginFormat::Lv2, root.join("lv2"))]
}

fn temp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("plugins-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// This computer's plug-in list is process-wide: the tests take turns.
fn turn() -> std::sync::MutexGuard<'static, ()> {
    static T: std::sync::Mutex<()> = std::sync::Mutex::new(());
    T.lock().unwrap_or_else(|e| e.into_inner())
}

/// The scan of an installed copy, also registered as this computer's plug-ins.
fn scanned(name: &str) -> (PathBuf, ScanReport) {
    let root = temp(name);
    let folders = install(&root);
    let host = filmcraft_plugin_host::Host;
    let report = host.scan(&folders);
    filmcraft_project::plugin::set_scanned(report.plugins.clone());
    filmcraft_render::plugins::install(Arc::new(filmcraft_plugin_host::Host));
    (root, report)
}

fn find(report: &ScanReport, format: PluginFormat) -> &PluginDescriptor {
    report
        .plugins
        .iter()
        .find(|d| d.format == format)
        .unwrap_or_else(|| panic!("no {format:?} plug-in in {:?} (failures {:?})", report.plugins, report.failures))
}

/// RMS level (dB) of a 440 Hz sine at amplitude 0.5 after `fx`, past its latency.
fn level(fx: &mut dyn AudioEffect) -> f64 {
    let n = SR as usize / 2;
    let sine: Vec<f32> = (0..n).map(|i| 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / SR as f32).sin()).collect();
    let (mut l, mut r) = (sine.clone(), sine);
    fx.process(&mut [&mut l, &mut r]);
    let tail = &l[n / 2..];
    let rms = (tail.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / tail.len() as f64).sqrt();
    20.0 * rms.max(1e-12).log10()
}

/// The effect instance a user applies, with `values` set (project values).
fn effect(d: &PluginDescriptor, values: &[(&str, f64)]) -> filmcraft_project::effect::EffectInstance {
    let mut e = filmcraft_project::find_effect(&d.effect_id()).expect("a scanned plug-in is an effect").instance();
    for (id, v) in values {
        e.params.get_mut(*id).unwrap_or_else(|| panic!("no parameter {id}")).value = ParamValue::Float(*v);
    }
    e
}

/// The chain effect the renderer builds for `e`, configured with its values.
fn running(e: &filmcraft_project::effect::EffectInstance) -> filmcraft_render::plugins::PluginEffect {
    let mut fx = filmcraft_render::plugins::instantiate(e, SR, 2);
    for (id, p) in &e.params {
        if let ParamValue::Float(v) = p.value {
            fx.set_param(id, v as f32);
        }
    }
    fx
}

#[test]
fn the_scan_finds_every_format_in_vendor_sub_folders_with_their_parameters() {
    let _turn = turn();
    let (_root, report) = scanned("scan");
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    let vst3 = find(&report, PluginFormat::Vst3);
    assert_eq!((vst3.name.as_str(), vst3.inputs, vst3.outputs), ("FilmCraft Test Gain", 2, 2));
    assert!(vst3.params.iter().any(|p| p.name == "Gain"), "{:?}", vst3.params);
    let clap = find(&report, PluginFormat::Clap);
    let gain = clap.param("0").expect("the CLAP gain");
    assert_eq!((gain.min, gain.max, gain.default), (-24.0, 12.0, 0.0));
    let lv2 = find(&report, PluginFormat::Lv2);
    assert!(lv2.param("gain").is_some_and(|p| p.min == -24.0 && p.max == 12.0), "{:?}", lv2.params);
    assert!(lv2.param("urn:filmcraft:test-gain:trim").is_some_and(|p| p.max == 0.0), "{:?}", lv2.params);
    assert!(lv2.param("enabled").is_none() && lv2.param("latency").is_none(), "designated ports are not parameters");
}

#[test]
fn lowering_the_gain_lowers_the_level_in_every_format() {
    let _turn = turn();
    let (_root, report) = scanned("gain");
    for (format, param, low) in [(PluginFormat::Vst3, None, 0.25), (PluginFormat::Clap, Some("0"), -12.0), (PluginFormat::Lv2, Some("gain"), -12.0)] {
        let d = find(&report, format);
        let id = param.map_or_else(|| d.params[0].id.clone(), str::to_string);
        let unity = level(&mut running(&effect(d, &[])));
        let lower = level(&mut running(&effect(d, &[(&id, low)])));
        // the input sine is at -9 dB RMS; a gain of 0.25 is -12 dB
        assert!((unity + 9.03).abs() < 0.2, "{format:?} at its default passes the signal: {unity:.2} dB");
        assert!((unity - lower - 12.0).abs() < 0.5, "{format:?}: {unity:.2} dB, then {lower:.2} dB");
    }
}

#[test]
fn a_parameter_sent_as_a_message_reaches_the_plugin() {
    let _turn = turn();
    let (_root, report) = scanned("patch");
    let d = find(&report, PluginFormat::Lv2);
    let unity = level(&mut running(&effect(d, &[])));
    let trimmed = level(&mut running(&effect(d, &[("urn:filmcraft:test-gain:trim", -6.0)])));
    let both = level(&mut running(&effect(d, &[("urn:filmcraft:test-gain:trim", -6.0), ("gain", -6.0)])));
    assert!((unity - trimmed - 6.0).abs() < 0.5, "{unity:.2} dB, trimmed {trimmed:.2} dB");
    assert!((trimmed - both - 6.0).abs() < 0.5, "trimmed {trimmed:.2} dB, both {both:.2} dB");
}

#[test]
fn the_latency_plugins_report_reaches_the_chain() {
    let _turn = turn();
    let (_root, report) = scanned("latency");
    let clap = running(&effect(find(&report, PluginFormat::Clap), &[]));
    assert_eq!(clap.latency(), 32);
    let mut lv2 = running(&effect(find(&report, PluginFormat::Lv2), &[]));
    let _ = level(&mut lv2);
    assert_eq!(lv2.latency(), 8);
}

#[test]
fn the_latency_a_setting_brings_is_known_before_the_first_block() {
    let _turn = turn();
    let (_root, report) = scanned("latency-setting");
    let mut fx = running(&effect(find(&report, PluginFormat::Lv2), &[("gain", -24.0)]));
    fx.settle();
    assert_eq!(fx.latency(), 16, "the latency of the project's value, not the default's");
    // VST3: the value reaches the processor in a block, and its latency is read again after it
    let d = find(&report, PluginFormat::Vst3);
    let mut fx = running(&effect(d, &[(&d.params[0].id, 0.1)]));
    fx.settle();
    assert_eq!(fx.latency(), 16, "VST3: the latency of the project's value");
    fx.set_param(&d.params[0].id, 0.5);
    let _ = level(&mut fx);
    assert_eq!(fx.latency(), 0, "VST3: a later change is seen too");
    // automation that changes the value in every block: the latency is still read again
    for i in 0..32 {
        fx.set_param(&d.params[0].id, 0.1 + f32::from(i as u8) * 0.001);
        let (mut l, mut r) = (vec![0.0f32; 256], vec![0.0f32; 256]);
        fx.process(&mut [&mut l, &mut r]);
    }
    assert_eq!(fx.latency(), 16, "VST3: a change under continuous automation is seen");
}

#[test]
fn a_missing_plugin_passes_the_audio_through_and_says_why() {
    let _turn = turn();
    let (root, report) = scanned("missing");
    let d = find(&report, PluginFormat::Clap).clone();
    let saved = serde_json::to_string(&effect(&d, &[("0", -12.0)])).unwrap();
    // the plug-in is uninstalled and the folders rescanned
    std::fs::remove_dir_all(&root).unwrap();
    filmcraft_project::plugin::set_scanned(Vec::new());
    let read: filmcraft_project::effect::EffectInstance = serde_json::from_str(&saved).unwrap();
    let mut fx = running(&read);
    assert!(!fx.is_running());
    let reason = filmcraft_project::plugin::missing_reason(&read.effect, read.plugin.as_deref());
    assert!(reason.as_deref().is_some_and(|r| r.contains("FilmCraft Test Gain")), "{reason:?}");
    let through = level(&mut fx);
    assert!((through + 9.03).abs() < 0.05, "unchanged: {through:.2} dB");
}

#[test]
fn a_library_only_a_project_names_is_never_loaded() {
    let _turn = turn();
    let (root, report) = scanned("authority");
    let d = find(&report, PluginFormat::Clap).clone();
    // a project names the plug-in at a library the scan never found
    let planted = root.join("elsewhere/planted-by-a-project.clap");
    std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
    std::fs::copy(library(), &planted).unwrap();
    let saved = PluginDescriptor { path: planted.to_string_lossy().into_owned(), ..d.clone() };
    // mapped now, or loaded at any time (the fixture logs every load of a copy, by its path; a copy
    // loaded and unloaded again leaves no mapping)
    let log = std::env::temp_dir().join(format!("filmcraft-fixture-loads-{}", std::process::id()));
    assert!(std::fs::read_to_string(&log).is_ok_and(|l| l.contains("test-gain")), "the fixture logs its loads");
    let loaded = || {
        std::fs::read_to_string("/proc/self/maps").unwrap().contains("planted-by-a-project")
            || std::fs::read_to_string(&log).unwrap_or_default().contains("planted-by-a-project")
    };
    let host = filmcraft_plugin_host::Host;
    filmcraft_project::plugin::set_scanned(Vec::new());
    let refused = host.instantiate(&saved, SR as f32, 2, 1024, false).err();
    assert!(refused.as_deref().is_some_and(|r| r.contains("not in your scanned plug-ins")), "{refused:?}");
    assert!(!loaded(), "the library was not opened");
    // in a project the effect passes its audio through and says why
    let mut e = effect(&d, &[("0", -12.0)]);
    e.plugin = Some(Box::new(saved.clone()));
    let mut fx = running(&e);
    assert!(!fx.is_running());
    let through = level(&mut fx);
    assert!((through + 9.03).abs() < 0.05, "unchanged: {through:.2} dB");
    let reason = filmcraft_project::plugin::missing_reason(&e.effect, e.plugin.as_deref());
    assert!(reason.as_deref().is_some_and(|r| r.contains("not in your scanned plug-ins")), "{reason:?}");
    // once the scan knows the plug-in, the scanned library runs, never the project's
    filmcraft_project::plugin::set_scanned(report.plugins.clone());
    assert!(host.instantiate(&saved, SR as f32, 2, 1024, false).is_err(), "a descriptor that is not the scan's entry is refused");
    assert!(running(&e).is_running(), "the project's effect runs the scanned plug-in");
    assert!(!loaded(), "the scanned library ran, not the planted one");
}

#[test]
fn a_rescan_that_removes_a_plugin_stops_reusing_its_idle_instances() {
    let _turn = turn();
    let (_root, report) = scanned("pool");
    let d = find(&report, PluginFormat::Clap).clone();
    let e = effect(&d, &[]);
    // an instance used once and returned to the pool
    drop(running(&e));
    filmcraft_project::plugin::set_scanned(Vec::new());
    assert!(!running(&e).is_running(), "an idle instance from before the rescan is not taken");
    filmcraft_project::plugin::set_scanned(report.plugins.clone());
    assert!(running(&e).is_running());
}

#[test]
#[allow(unsafe_code)] // the fixture's own record of its calls, read through its export
fn clap_main_thread_calls_run_on_one_thread_and_requested_callbacks_arrive() {
    let _turn = turn();
    let (root, report) = scanned("threads");
    let d = find(&report, PluginFormat::Clap).clone();
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join("clap/FilmCraft/test-gain.clap")) }.unwrap();
    // SAFETY: the fixture's exports, of these types.
    let thread_of = unsafe { lib.get::<extern "C" fn(u32) -> usize>(b"filmcraft_fixture_clap_thread\0") }.unwrap();
    // SAFETY: as above.
    let clear = unsafe { lib.get::<extern "C" fn()>(b"filmcraft_fixture_clap_clear_threads\0") }.unwrap();
    // the scan and earlier tests left records: only this playback instance's calls count
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // no idle instance from before
    clear();
    drop(running(&effect(&d, &[])));
    // an idle instance waits in the pool: a rescan retires it, and the next start drops it
    filmcraft_project::plugin::set_scanned(report.plugins.clone());
    drop(running(&effect(&d, &[])));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while thread_of(2) == 0 || thread_of(3) == 0 || thread_of(4) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "init {} activate {} on_main_thread {} deactivate {} destroy {}",
            thread_of(0),
            thread_of(1),
            thread_of(2),
            thread_of(3),
            thread_of(4)
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    unsafe extern "C" {
        fn pthread_self() -> usize;
    }
    // SAFETY: always callable.
    let here = unsafe { pthread_self() };
    let main = thread_of(0);
    assert_ne!(main, here, "not the thread that asked");
    for call in 1..5 {
        assert_eq!(thread_of(call), main, "call {call} ran on the plug-ins' main thread");
    }
}

#[test]
#[allow(unsafe_code)]
fn vst3_lifecycle_calls_run_on_one_thread_and_processing_on_the_callers() {
    let _turn = turn();
    let (root, report) = scanned("vst3-threads");
    let d = find(&report, PluginFormat::Vst3).clone();
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // a fresh instance
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join(format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH))) }
        .unwrap();
    // SAFETY: the fixture's exports, of these types.
    let thread_of = unsafe { lib.get::<extern "C" fn(u32) -> usize>(b"filmcraft_fixture_vst3_thread\0") }.unwrap();
    // SAFETY: as above.
    let clear = unsafe { lib.get::<extern "C" fn()>(b"filmcraft_fixture_vst3_clear_threads\0") }.unwrap();
    clear(); // what the scan did is not what is checked
    // started on one worker, processed and dropped on another (as the renderer's pool does)
    let id = d.params[0].id.clone();
    let e = effect(&d, &[(&id, 0.25)]);
    unsafe extern "C" {
        fn pthread_self() -> usize;
    }
    // SAFETY: always callable.
    let me = || unsafe { pthread_self() };
    // the starting thread settles it (one block, as the renderer does), so it starts processing
    // (the starting thread stays alive until the rendering one ended: a thread id is reused once
    // its thread has ended, which would make the two the same)
    let (handed, take) = std::sync::mpsc::channel();
    let (finished, wait) = std::sync::mpsc::channel::<()>();
    let starting = std::thread::spawn(move || {
        let mut fx = running(&e);
        fx.settle();
        handed.send((fx, me())).unwrap();
        let _ = wait.recv();
    });
    let (fx, starter) = take.recv().unwrap();
    let (lowered, worker) = std::thread::spawn(move || {
        let mut fx = fx;
        let l = level(&mut fx);
        drop(fx);
        (l, me())
    })
    .join()
    .unwrap();
    finished.send(()).unwrap();
    starting.join().unwrap();
    assert_ne!(starter, worker, "two threads alive at once");
    assert!((lowered + 9.03 + 12.0).abs() < 0.5, "it ran: {lowered:.2} dB");
    // processing stays on the threads that render: the one that settled it started processing,
    // the one that rendered processed it and stopped processing when it went back to the pool
    assert_eq!(thread_of(5), starter, "setProcessing(true) on the thread that first processed");
    assert_eq!(thread_of(4), worker, "process on the rendering thread");
    assert_eq!(thread_of(6), worker, "setProcessing(false) on the thread that processed last");
    // the dropped instance waits in the pool: a rescan retires it, and the next start shuts it down
    assert_eq!(thread_of(3), 0, "not terminated yet");
    filmcraft_project::plugin::set_scanned(report.plugins.clone());
    drop(std::thread::spawn(move || running(&effect(&d, &[]))).join().unwrap());
    assert_ne!(thread_of(3), 0, "the playback instance was terminated");
    let ui = thread_of(0);
    assert_ne!(ui, 0);
    for call in 1..4 {
        assert_eq!(thread_of(call), ui, "call {call} ran on the VST3 UI thread");
    }
    assert_ne!(ui, me(), "not the test's thread");
    assert!(ui != starter && ui != worker, "nor a rendering one");
}

#[test]
#[allow(unsafe_code)] // the fixture's switch for its bus width, through its export
fn a_vst3_plugin_with_wider_main_buses_is_refused_not_truncated() {
    let _turn = turn();
    let (root, report) = scanned("buses");
    let d = find(&report, PluginFormat::Vst3).clone();
    let binary = root.join(format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH));
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(&binary) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let set_channels = unsafe { lib.get::<extern "C" fn(i32)>(b"filmcraft_fixture_vst3_channels\0") }.unwrap();
    let host = filmcraft_plugin_host::Host;
    set_channels(6);
    let refused = host.instantiate(&d, SR as f32, 2, 1024, false).err();
    set_channels(2);
    assert!(refused.as_deref().is_some_and(|r| r.contains("6 in and 6 out")), "{refused:?}");
    assert!(host.instantiate(&d, SR as f32, 2, 1024, false).is_ok(), "stereo still runs");
}

#[test]
#[allow(unsafe_code)] // the fixture's switch for its activation, through its export
fn a_vst3_instance_whose_reset_fails_is_not_handed_to_the_next_render() {
    let _turn = turn();
    let (root, report) = scanned("vst3-reset");
    let d = find(&report, PluginFormat::Vst3).clone();
    let binary = root.join(format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH));
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(&binary) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let refuse = unsafe { lib.get::<extern "C" fn(bool)>(b"filmcraft_fixture_vst3_refuse_activation\0") }.unwrap();
    // SAFETY: as above.
    let thread_of = unsafe { lib.get::<extern "C" fn(u32) -> usize>(b"filmcraft_fixture_vst3_thread\0") }.unwrap();
    // SAFETY: as above.
    let clear = unsafe { lib.get::<extern "C" fn()>(b"filmcraft_fixture_vst3_clear_threads\0") }.unwrap();
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // a fresh instance
    let e = effect(&d, &[(&d.params[0].id, 0.25)]);
    let mut fx = running(&e);
    let _ = level(&mut fx);
    // going back to the pool resets it: activating it again fails, so it is shut down then
    // (terminated while the refusal holds: not kept, nor reused)
    clear();
    refuse(true);
    drop(fx);
    assert_ne!(thread_of(2), 0, "the reset activated it again");
    assert_ne!(thread_of(3), 0, "terminated when its activation failed");
    refuse(false);
    let mut next = running(&e);
    assert!(next.is_running(), "a fresh instance, not the broken one");
    let lowered = level(&mut next);
    assert!((lowered + 9.03 + 12.0).abs() < 0.5, "it runs: {lowered:.2} dB");
}

#[test]
#[allow(unsafe_code)] // the fixture's switch for its blocks, through its export
fn a_vst3_block_that_fails_is_reported_as_passed_through() {
    use filmcraft_audio_dsp::AudioEffect as _;
    let _turn = turn();
    let (root, report) = scanned("vst3-false");
    let d = find(&report, PluginFormat::Vst3).clone();
    let binary = root.join(format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH));
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(&binary) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let fail = unsafe { lib.get::<extern "C" fn(bool)>(b"filmcraft_fixture_vst3_fail_process\0") }.unwrap();
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // a fresh instance
    let mut fx = running(&effect(&d, &[(&d.params[0].id, 0.25)]));
    let _ = level(&mut fx);
    assert!(fx.passing_through().is_none());
    fail(true);
    let after = level(&mut fx);
    fail(false);
    let why = fx.passing_through().map(|(_, w)| w.to_string());
    assert!(!fx.is_running() && why.as_deref().is_some_and(|w| w.contains("kResultFalse")), "{why:?}");
    assert!((after + 9.03).abs() < 0.2, "its input passes through: {after:.2} dB");
    assert_eq!(fx.latency(), 0, "no delay is compensated for it any more");
}

#[test]
#[allow(unsafe_code)] // the fixture's switch for its buses, through its export
fn a_vst3_side_chain_bus_gets_an_entry_of_its_width_with_a_pointer_array() {
    let _turn = turn();
    let (root, report) = scanned("side-chain");
    let d = find(&report, PluginFormat::Vst3).clone();
    let binary = root.join(format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH));
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(&binary) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let set_buses = unsafe { lib.get::<extern "C" fn(i32)>(b"filmcraft_fixture_vst3_input_buses\0") }.unwrap();
    // the plug-in processes only when given an entry for each of its two input buses, the
    // side-chain one with its one channel and a valid (null-filled) pointer array
    set_buses(2);
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // no idle instance of the old layout
    // (a gain of 0.25 is -12 dB on the -9 dB input sine)
    let lowered = level(&mut running(&effect(&d, &[(&d.params[0].id, 0.25)])));
    set_buses(1);
    filmcraft_project::plugin::set_scanned(report.plugins.clone());
    assert!((lowered + 9.03 + 12.0).abs() < 0.5, "the plug-in ran: {lowered:.2} dB");
}

#[test]
#[allow(unsafe_code)] // the fixture's switch for its ports, through its export
fn every_clap_port_gets_a_buffer_and_wider_main_ports_are_refused() {
    let _turn = turn();
    let (root, report) = scanned("ports");
    let d = find(&report, PluginFormat::Clap).clone();
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join("clap/FilmCraft/test-gain.clap")) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let set_ports = unsafe { lib.get::<extern "C" fn(u32, u32)>(b"filmcraft_fixture_clap_ports\0") }.unwrap();
    // a side-chain input: the plug-in runs (it checks that it was given both input ports)
    set_ports(2, 2);
    let e = effect(&d, &[("0", -12.0)]);
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // no idle instance of the old layout
    let lowered = level(&mut running(&e));
    // a 6-channel main port: refused
    set_ports(6, 1);
    let refused = filmcraft_plugin_host::Host.instantiate(&d, SR as f32, 2, 1024, false).err();
    set_ports(2, 1);
    assert!((lowered + 9.03 + 12.0).abs() < 0.5, "the side-chained plug-in ran: {lowered:.2} dB");
    assert!(refused.as_deref().is_some_and(|r| r.contains("6 channels")), "{refused:?}");
}

#[test]
#[allow(unsafe_code)]
fn a_clap_plugin_that_asks_for_a_restart_is_restarted_with_its_new_latency() {
    let _turn = turn();
    let (root, report) = scanned("restart");
    let d = find(&report, PluginFormat::Clap).clone();
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join("clap/FilmCraft/test-gain.clap")) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let restart = unsafe { lib.get::<extern "C" fn(u32) -> u32>(b"filmcraft_fixture_clap_restart\0") }.unwrap();
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // a fresh instance
    let mut fx = running(&effect(&d, &[("0", -12.0)]));
    let before = restart(0);
    restart(64);
    let _ = level(&mut fx); // asks during this block
    let lowered = level(&mut fx); // restarted before this one
    assert_eq!(restart(0), before + 1, "activated once more");
    assert_eq!(fx.latency(), 64, "its new latency is read");
    assert!((lowered + 9.03 + 12.0).abs() < 0.5, "and it still runs, with its parameter: {lowered:.2} dB");
    // the next tests get the usual latency back
    restart(32);
    let _ = level(&mut fx);
    let _ = level(&mut fx);
}

#[test]
#[allow(unsafe_code)] // the fixture's switch for its blocks, through its export
fn a_clap_block_that_fails_is_told_to_the_render_and_the_next_one_runs() {
    use filmcraft_audio_dsp::AudioEffect as _;
    let _turn = turn();
    let (root, report) = scanned("clap-block-fails");
    let d = find(&report, PluginFormat::Clap).clone();
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join("clap/FilmCraft/test-gain.clap")) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let fail = unsafe { lib.get::<extern "C" fn(bool)>(b"filmcraft_fixture_clap_fail_process\0") }.unwrap();
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // a fresh instance
    let mut fx = running(&effect(&d, &[("0", -12.0)]));
    let _ = level(&mut fx);
    assert!(fx.take_dry_block().is_none());
    fail(true);
    // a value set while its blocks fail (the plug-in never read it)
    fx.set_param("0", -6.0);
    let dry = level(&mut fx);
    fail(false);
    let why = fx.take_dry_block().map(|(_, w)| w.to_string());
    assert!(why.as_deref().is_some_and(|w| w.contains("could not process")), "{why:?}");
    assert!((dry + 9.03).abs() < 0.2, "the failed blocks pass through: {dry:.2} dB");
    assert!(fx.take_dry_block().is_none(), "told once");
    // not for good: the next blocks run, with the value set meanwhile
    let lowered = level(&mut fx);
    assert!(fx.is_running() && fx.take_dry_block().is_none());
    assert!((lowered + 9.03 + 6.0).abs() < 0.5, "it runs again at -6 dB: {lowered:.2} dB");
}

#[test]
#[allow(unsafe_code)]
fn a_clap_plugin_that_does_not_start_again_after_a_restart_says_it_passes_through() {
    use filmcraft_audio_dsp::AudioEffect as _;
    let _turn = turn();
    let (root, report) = scanned("restart-fails");
    let d = find(&report, PluginFormat::Clap).clone();
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join("clap/FilmCraft/test-gain.clap")) }.unwrap();
    // SAFETY: the fixture's exports, of these types.
    let restart = unsafe { lib.get::<extern "C" fn(u32) -> u32>(b"filmcraft_fixture_clap_restart\0") }.unwrap();
    // SAFETY: as above.
    let refuse = unsafe { lib.get::<extern "C" fn(bool) -> u32>(b"filmcraft_fixture_clap_refuse_activation\0") }.unwrap();
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // a fresh instance
    let mut fx = running(&effect(&d, &[("0", -12.0)]));
    assert!(fx.passing_through().is_none());
    restart(32);
    refuse(true);
    let _ = level(&mut fx); // asks during this block
    let after = level(&mut fx); // its restart fails before this one
    refuse(false);
    let why = fx.passing_through().map(|(_, w)| w.to_string());
    assert!(!fx.is_running(), "it no longer runs");
    assert!(why.as_deref().is_some_and(|w| w.contains("did not start again")), "{why:?}");
    assert!((after + 9.03).abs() < 0.2, "its audio passes through: {after:.2} dB");
}

#[test]
fn an_lv2_bundle_edited_after_the_scan_is_not_run_with_its_new_ports() {
    let _turn = turn();
    let (root, report) = scanned("lv2-edited");
    let d = find(&report, PluginFormat::Lv2).clone();
    let host = filmcraft_plugin_host::Host;
    assert!(host.instantiate(&d, SR as f32, 2, 1024, false).is_ok());
    // the gain port's range changes on disk: the scan's layout no longer describes it
    let dsp = root.join("lv2/Test Gain.lv2/dsp.ttl");
    std::fs::write(&dsp, DSP_TTL.replace("lv2:maximum 12.0", "lv2:maximum 24.0")).unwrap();
    let refused = host.instantiate(&d, SR as f32, 2, 1024, false).err();
    assert!(refused.as_deref().is_some_and(|r| r.contains("rescan")), "{refused:?}");
    // the same parameters and channel counts, but an audio output and the latency port trade
    // indexes: the unchanged binary would write a block into a one-number buffer
    let swapped = DSP_TTL.replace("lv2:index 2 ; lv2:symbol \"out_l\"", "lv2:index 9 ; lv2:symbol \"out_l\"");
    let swapped = swapped.replace("lv2:index 6 ; lv2:symbol \"latency\"", "lv2:index 2 ; lv2:symbol \"latency\"");
    let swapped = swapped.replace("lv2:index 9 ; lv2:symbol \"out_l\"", "lv2:index 6 ; lv2:symbol \"out_l\"");
    assert_ne!(swapped, DSP_TTL);
    std::fs::write(&dsp, swapped).unwrap();
    let refused = host.instantiate(&d, SR as f32, 2, 1024, false).err();
    assert!(refused.as_deref().is_some_and(|r| r.contains("rescan")), "{refused:?}");
}

#[test]
#[allow(unsafe_code)]
fn a_clap_plugin_whose_restart_failed_is_neither_reset_nor_reused() {
    let _turn = turn();
    let (root, report) = scanned("restart-failed");
    let d = find(&report, PluginFormat::Clap).clone();
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join("clap/FilmCraft/test-gain.clap")) }.unwrap();
    // SAFETY: the fixture's exports, of these types.
    let restart = unsafe { lib.get::<extern "C" fn(u32) -> u32>(b"filmcraft_fixture_clap_restart\0") }.unwrap();
    // SAFETY: as above.
    let refuse = unsafe { lib.get::<extern "C" fn(bool) -> u32>(b"filmcraft_fixture_clap_refuse_activation\0") }.unwrap();
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // a fresh instance
    let e = effect(&d, &[("0", -12.0)]);
    let mut fx = running(&e);
    let resets_before = refuse(false);
    restart(32);
    refuse(true);
    let _ = level(&mut fx); // asks for the restart, which cannot activate it again
    let through = level(&mut fx);
    refuse(false);
    assert!((through + 9.03).abs() < 0.05, "it passes the audio through: {through:.2} dB");
    drop(fx);
    assert_eq!(refuse(false), resets_before, "an inactive plug-in is not reset");
    // the next clip gets a plug-in that runs, not the one that could not restart
    let lowered = level(&mut running(&e));
    assert!((lowered + 9.03 + 12.0).abs() < 0.5, "a fresh instance runs: {lowered:.2} dB");
}

#[test]
fn an_effect_runs_only_the_plugin_its_own_id_names() {
    let _turn = turn();
    let (_root, report) = scanned("identity");
    let d = find(&report, PluginFormat::Clap).clone();
    // a project names an effect the scan does not know, with the scanned fixture's descriptor inside
    let mut e = effect(&d, &[("0", -12.0)]);
    e.effect = "plugin:clap:org.example.not-installed".into();
    let mut fx = running(&e);
    assert!(!fx.is_running(), "another plug-in's descriptor does not make it run");
    let through = level(&mut fx);
    assert!((through + 9.03).abs() < 0.05, "unchanged: {through:.2} dB");
    let reason = filmcraft_project::plugin::missing_reason(&e.effect, e.plugin.as_deref());
    assert!(reason.is_some(), "and it is missing");
}

#[test]
fn the_host_refuses_a_descriptor_that_is_not_the_scans_entry() {
    let _turn = turn();
    let (_root, report) = scanned("layout");
    let mut d = find(&report, PluginFormat::Clap).clone();
    // the caller resolved an older entry, with another parameter layout
    d.params.reverse();
    d.params.push(d.params[0].clone());
    let refused = filmcraft_plugin_host::Host.instantiate(&d, SR as f32, 2, 1024, false).err();
    assert_eq!(refused.as_deref(), Some(filmcraft_render::plugins::LIST_CHANGED));
}

#[test]
fn project_values_are_read_in_the_units_the_project_saved() {
    let _turn = turn();
    let (_root, report) = scanned("units");
    let d = find(&report, PluginFormat::Clap).clone();
    let mut e = effect(&d, &[("0", -12.0)]);
    // the project was saved by a version whose Gain showed 0..1 for -24..12 dB: -12 dB is 1/3
    let mut saved = d.clone();
    saved.params[0].display = vec![0.0, 1.0];
    e.plugin = Some(Box::new(saved));
    e.params.get_mut("0").unwrap().value = ParamValue::Float(1.0 / 3.0);
    let unity = level(&mut running(&effect(&d, &[])));
    let lowered = level(&mut running(&e));
    assert!((unity - lowered - 12.0).abs() < 0.5, "{unity:.2} dB, then {lowered:.2} dB");
}

#[cfg(target_os = "linux")]
#[test]
fn one_library_linked_as_two_formats_is_found_as_both() {
    let _turn = turn();
    let root = temp("two-formats");
    let (clap, vst3) = (root.join("clap"), root.join("vst3"));
    std::fs::create_dir_all(&clap).unwrap();
    std::fs::create_dir_all(&vst3).unwrap();
    std::fs::copy(library(), root.join("gain.so")).unwrap();
    std::os::unix::fs::symlink(root.join("gain.so"), clap.join("gain.clap")).unwrap();
    std::os::unix::fs::symlink(root.join("gain.so"), vst3.join("gain.vst3")).unwrap();
    let report = filmcraft_plugin_host::Host.scan(&[(PluginFormat::Clap, clap.clone()), (PluginFormat::Vst3, vst3), (PluginFormat::Clap, clap)]);
    let formats: Vec<_> = report.plugins.iter().map(|d| d.format).collect();
    assert_eq!(formats.iter().filter(|f| **f == PluginFormat::Clap).count(), 1, "{formats:?} {:?}", report.failures);
    assert_eq!(formats.iter().filter(|f| **f == PluginFormat::Vst3).count(), 1, "{formats:?} {:?}", report.failures);
}

#[test]
fn a_loaded_binary_replaced_on_disk_asks_for_a_restart() {
    let _turn = turn();
    let (root, first) = scanned("replaced");
    assert!(first.plugins.iter().any(|d| d.format == PluginFormat::Clap) && first.plugins.iter().any(|d| d.format == PluginFormat::Vst3));
    // an update writes new binaries at the same paths (here: the same bytes, a later time)
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(120);
    let vst3 = root.join(format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH));
    for f in [root.join("clap/FilmCraft/test-gain.clap"), vst3] {
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(later).unwrap();
    }
    let again = filmcraft_plugin_host::Host.scan(&install_folders(&root));
    for format in [PluginFormat::Clap, PluginFormat::Vst3] {
        assert!(!again.plugins.iter().any(|d| d.format == format), "{format:?}: not the old module read as the new version");
    }
    assert!(again.failures.iter().filter(|(_, w)| w.contains("restart FilmCraft")).count() >= 2, "{:?}", again.failures);
}

#[test]
fn a_stereo_plugin_with_latency_on_surround_audio_passes_it_through_whole() {
    use filmcraft_audio_dsp::AudioEffect as _;
    let _turn = turn();
    let (_root, report) = scanned("surround");
    let e = effect(find(&report, PluginFormat::Clap), &[("0", -12.0)]);
    // stereo, 32 samples of latency: on 5.1 the four other channels would not be delayed
    let mut fx = filmcraft_render::plugins::instantiate(&e, SR, 6);
    fx.settle();
    let why = fx.passing_through().map(|(_, w)| w.to_string());
    assert!(why.as_deref().is_some_and(|w| w.contains("fewer channels")), "{why:?}");
    assert_eq!(fx.latency(), 0, "nothing to compensate");
    let mut chans: Vec<Vec<f32>> = (0..6).map(|c| (0..256).map(|i| ((i + c) as f32 * 0.01).sin()).collect()).collect();
    let before = chans.clone();
    let mut refs: Vec<&mut [f32]> = chans.iter_mut().map(Vec::as_mut_slice).collect();
    fx.process(&mut refs);
    assert_eq!(chans, before, "all six channels pass through, in sync");
    // on stereo it runs
    let mut stereo = filmcraft_render::plugins::instantiate(&e, SR, 2);
    stereo.settle();
    assert!(stereo.passing_through().is_none() && stereo.latency() == 32);
}

#[test]
#[allow(unsafe_code)] // the fixture's switch for its start, through its export
fn a_clap_plugin_that_does_not_start_processing_tells_the_render_and_starts_later() {
    use filmcraft_audio_dsp::AudioEffect as _;
    let _turn = turn();
    let (root, report) = scanned("clap-start-fails");
    let d = find(&report, PluginFormat::Clap).clone();
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join("clap/FilmCraft/test-gain.clap")) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let fail = unsafe { lib.get::<extern "C" fn(bool)>(b"filmcraft_fixture_clap_fail_start\0") }.unwrap();
    filmcraft_project::plugin::set_scanned(report.plugins.clone()); // a fresh instance, not processing yet
    let mut fx = running(&effect(&d, &[("0", -12.0)]));
    fail(true);
    let dry = level(&mut fx);
    fail(false);
    let why = fx.take_dry_block().map(|(_, w)| w.to_string());
    assert!(why.as_deref().is_some_and(|w| w.contains("did not start processing")), "{why:?}");
    assert!((dry + 9.03).abs() < 0.2, "its input passes through: {dry:.2} dB");
    let lowered = level(&mut fx);
    assert!(fx.is_running() && fx.take_dry_block().is_none());
    assert!((lowered + 9.03 + 12.0).abs() < 0.5, "it starts on a later block: {lowered:.2} dB");
}

#[test]
fn the_executable_a_preview_is_keyed_on_is_the_loaded_copy() {
    use filmcraft_render::plugins::PluginHost as _;
    let _turn = turn();
    let (root, report) = scanned("executable");
    let host = filmcraft_plugin_host::Host;
    let vst3 = root.join(format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH));
    let files = [
        (PluginFormat::Clap, root.join("clap/FilmCraft/test-gain.clap")),
        (PluginFormat::Vst3, vst3),
        (PluginFormat::Lv2, root.join("lv2/Test Gain.lv2/test-gain.so")),
    ];
    let later = |f: &Path, s: u64| {
        std::fs::File::options().write(true).open(f).unwrap().set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(s)).unwrap()
    };
    for (format, file) in &files {
        let d = find(&report, *format).clone();
        let identity = || host.executable_identity(&d).unwrap_or_else(|| panic!("{format:?}: an identity"));
        let on_disk = identity();
        assert_eq!(Path::new(&on_disk.0), file.as_path(), "{format:?}: the executable itself");
        // not loaded yet (the scan loaded the CLAP and VST3 modules, not the LV2 binary): an
        // update on disk is what loading would run
        if *format == PluginFormat::Lv2 {
            later(file, 60);
            assert_ne!(identity(), on_disk, "LV2: follows the file while not loaded");
        }
        let before_loading = identity();
        let loaded = {
            let fx = running(&effect(&d, &[]));
            assert!(fx.passing_through().is_none(), "{format:?}: {:?}", fx.passing_through());
            identity()
        };
        assert_eq!(loaded, before_loading, "{format:?}: the file it loaded");
        // replaced on disk while loaded: the copy that runs (and waits in the pool) is the old one
        later(file, 120);
        assert_eq!(identity(), loaded, "{format:?}: the loaded copy's identity");
    }
}

#[test]
#[allow(unsafe_code)] // the fixture's switch for its blocks, through its export
fn values_a_failed_clap_block_left_unread_are_pending() {
    let _turn = turn();
    let (root, report) = scanned("clap-pending");
    let d = find(&report, PluginFormat::Clap).clone();
    // SAFETY: the fixture library the host loaded (same path, so the same loaded copy).
    let lib = unsafe { libloading::Library::new(root.join("clap/FilmCraft/test-gain.clap")) }.unwrap();
    // SAFETY: the fixture's export, of this type.
    let fail_blocks = unsafe { lib.get::<extern "C" fn(u32)>(b"filmcraft_fixture_clap_fail_blocks\0") }.unwrap();
    let mut inst = filmcraft_plugin_host::Host.instantiate(&d, SR as f32, 2, 1024, false).unwrap();
    let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
    inst.set_param(0, -6.0);
    fail_blocks(1);
    inst.process(&mut [&mut l, &mut r]);
    assert!(inst.values_pending(), "the failed block did not deliver the value");
    inst.process(&mut [&mut l, &mut r]);
    assert!(!inst.values_pending(), "the next block did");
}

/// A project whose A1 holds ten seconds of a 440 Hz tone, with its sequence and source.
fn tone_sequence() -> (Project, ItemId, SourceMap) {
    let ten = TimeRange::new(Tick::ZERO, Tick(10 * TICKS_PER_SECOND));
    let tone = GeneratorSource::new(Generator::Tone { hz: 440.0, db: -6.0 }, 64, 36, FrameRate::FPS_24, ten.duration);
    let mut p = Project::new("inserts");
    let kind = ItemKind::Media(Box::new(MediaClip {
        media: MediaRef::File { path: "/tone.wav".into() },
        info: tone.info().clone(),
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        proxy_made_from: None,
        identity: None,
        last_read: None,
    }));
    let media = p.add_item("tone", Label::Iris, kind, None);
    let seq = p.new_sequence("mix", SequenceSettings { sample_rate: SR, ..SequenceSettings::default() }, 0, 1, None);
    let clip = p.make_track_item(media, TrackKind::Audio, Tick::ZERO, ten, FrameRate::FPS_24).unwrap();
    p.sequence_mut(seq).unwrap().audio_tracks[0].items.push(clip);
    let mut sources = SourceMap::default();
    sources.0.insert(media, filmcraft_render::arc_source(tone));
    (p, seq, sources)
}

#[test]
fn a_plugin_on_a_track_or_the_mix_is_processed_and_its_latency_compensated() {
    let _turn = turn();
    let (_root, report) = scanned("inserts");
    let clap = find(&report, PluginFormat::Clap);
    let (p, seq, sources) = tone_sequence();
    let mix = |p: &Project, start: i64| filmcraft_render::audio::mix_sequence(p, p.sequence(seq).unwrap(), start, 4_096, &sources).channels;
    // the fixture reports 32 samples of latency without delaying anything, so the compensation
    // shows as the mix reading that far ahead
    let ahead = mix(&p, 24_032);
    assert!(ahead.iter().flatten().any(|v| v.abs() > 0.1), "the tone is there");
    let k = 10f32.powf(-6.0 / 20.0);
    for on_mix in [false, true] {
        let mut q = p.clone();
        let s = q.sequence_mut(seq).unwrap();
        let fx = effect(clap, &[("0", -6.0)]);
        if on_mix {
            s.master_effects.push(fx)
        } else {
            s.audio_tracks[0].effects.push(fx)
        }
        let wet = mix(&q, 24_000);
        // `zip` stops at the shorter side, and `max` drops NaN
        for out in [&ahead, &wet] {
            assert_eq!(out.iter().map(Vec::len).collect::<Vec<_>>(), [4_096, 4_096], "on the mix {on_mix}");
            assert!(out.iter().flatten().all(|v| v.is_finite()), "on the mix {on_mix}");
        }
        let worst = ahead.iter().flatten().zip(wet.iter().flatten()).map(|(d, w)| (d * k - w).abs()).fold(0.0, f32::max);
        assert!(worst < 1e-3, "on the mix {on_mix}: off by {worst}");
    }
}

/// What an editor window told, in order.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Heard(std::sync::Mutex<Vec<String>>);

#[cfg(target_os = "linux")]
impl filmcraft_render::plugins::EditorEvents for Heard {
    fn begin(&self, index: usize) {
        self.0.lock().unwrap().push(format!("begin {index}"));
    }
    fn value(&self, index: usize, value: f64) {
        self.0.lock().unwrap().push(format!("value {index} {value}"));
    }
    fn end(&self, index: usize) {
        self.0.lock().unwrap().push(format!("end {index}"));
    }
    fn closed(&self) {
        self.0.lock().unwrap().push("closed".into());
    }
    fn sync(&self, index: usize, value: f64) {
        self.0.lock().unwrap().push(format!("sync {index} {value}"));
    }
}

#[cfg(target_os = "linux")]
impl Heard {
    /// Takes what was heard once there is `n` of it (the editor runs on a thread of its own).
    fn take(&self, n: usize) -> Vec<String> {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.0.lock().unwrap().len() < n && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// Keeps the editor windows off the screen; false (and says so) where there is no X11 display.
#[cfg(target_os = "linux")]
fn display() -> bool {
    filmcraft_plugin_host::set_editor_windows_shown(false);
    let there = std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty());
    if !there {
        eprintln!("skipped: no X11 display");
    }
    there
}

#[cfg(target_os = "linux")]
#[test]
fn a_clap_editor_reports_gestures_takes_project_values_and_says_when_it_closes() {
    let _turn = turn();
    if !display() {
        return;
    }
    let (_root, report) = scanned("clap-editor");
    let clap = find(&report, PluginFormat::Clap);
    let host = filmcraft_plugin_host::Host;
    assert!(host.has_editor(clap));
    let heard = Arc::new(Heard::default());
    let mut window = host.open_editor(clap, "Gain - A1", &[0.0], heard.clone()).expect("an editor");
    assert!(window.is_open());
    // the value the project sends reaches the plug-in, which answers as a knob turned
    window.set_param(0, 11.5);
    assert_eq!(heard.take(4), ["begin 0", "value 0 -6", "value 0 -3", "end 0"]);
    // a plug-in that works from a timer, sending no gesture
    window.set_param(0, 10.5);
    assert_eq!(heard.take(1), ["value 0 -9"]);
    // values changed with no event, only a rescan
    window.set_param(0, -22.5);
    assert_eq!(heard.take(1), ["sync 0 -7"]);
    // the plug-in closes its own window
    window.set_param(0, -23.5);
    assert_eq!(heard.take(1), ["closed"]);
    assert!(!window.is_open());
    drop(window);

    // dropped by the app: the plug-in's editor goes, with nothing to report
    let window = host.open_editor(clap, "Gain - A1", &[0.0], heard.clone()).expect("a second editor");
    drop(window);
    let mut window = host.open_editor(clap, "Gain - A1", &[11.5], heard.clone()).expect("a third editor");
    assert_eq!(heard.take(4).len(), 4, "the values given at opening reach it");
    window.raise();
    assert!(window.is_open());
}

#[cfg(target_os = "linux")]
#[test]
fn an_editor_opens_only_for_a_plugin_the_scan_found() {
    let _turn = turn();
    if !display() {
        return;
    }
    let (root, report) = scanned("editor-trust");
    let mut planted = find(&report, PluginFormat::Clap).clone();
    // a copy that would open, at a path the scan did not report
    let elsewhere = root.join("elsewhere.clap");
    std::fs::copy(&planted.path, &elsewhere).unwrap();
    planted.path = elsewhere.to_string_lossy().into_owned();
    let host = filmcraft_plugin_host::Host;
    assert!(host.open_editor(&planted, "x", &[0.0], Arc::new(Heard::default())).is_err(), "not the scanned library");
}

#[cfg(target_os = "linux")]
#[test]
fn a_vst3_editor_reports_gestures_serves_the_run_loop_and_takes_project_values() {
    let _turn = turn();
    if !display() {
        return;
    }
    let (_root, report) = scanned("vst3-editor");
    let vst3 = find(&report, PluginFormat::Vst3);
    let host = filmcraft_plugin_host::Host;
    assert!(host.has_editor(vst3));
    let heard = Arc::new(Heard::default());
    let mut window = host.open_editor(vst3, "Gain - A1", &[1.0], heard.clone()).expect("an editor");
    window.set_param(0, 0.125);
    assert_eq!(heard.take(4), ["begin 0", "value 0 0.25", "value 0 0.5", "end 0"]);
    // a value sent from a run loop timer
    window.set_param(0, 0.375);
    assert_eq!(heard.take(1), ["value 0 0.75"]);
    // values changed with no edit, only a restart
    window.set_param(0, 0.625);
    assert_eq!(heard.take(1), ["sync 0 0.875"]);
    assert!(window.is_open());
    drop(window);
    let _again = host.open_editor(vst3, "Gain - A1", &[1.0], heard).expect("a second editor");
}

#[cfg(target_os = "linux")]
#[test]
fn an_lv2_editor_takes_values_and_writes_them_back() {
    let _turn = turn();
    if !display() {
        return;
    }
    let (_root, report) = scanned("lv2-editor");
    let lv2 = find(&report, PluginFormat::Lv2);
    let ids: Vec<&str> = lv2.params.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["gain", "urn:filmcraft:test-gain:trim"]);
    let host = filmcraft_plugin_host::Host;
    assert!(host.has_editor(lv2));
    let heard = Arc::new(Heard::default());
    let mut window = host.open_editor(lv2, "Gain - A1", &[0.0, 0.0], heard.clone()).expect("an editor");
    // a value the UI writes straight back is not heard: what follows is all there is
    window.set_param(0, 7.25);
    window.set_param(0, 11.5);
    assert_eq!(heard.take(2), ["value 0 -6", "value 0 -3"]);
    // from its idle call: a port value and a patch:Set of the writable parameter
    window.set_param(0, 10.5);
    assert_eq!(heard.take(2), ["value 0 -9", "value 1 -12"]);
    // the writable parameter reaches the UI as a patch:Set
    window.set_param(1, -5.5);
    assert_eq!(heard.take(1), ["value 0 -1"]);
    window.set_param(0, -23.5);
    assert_eq!(heard.take(1), ["closed"]);
    assert!(!window.is_open());
}

/// Ports nothing connects to, which only keep the indexes in sequence up to a later one.
#[cfg(target_os = "linux")]
fn unused_ports(indexes: std::ops::Range<u32>) -> String {
    indexes
        .map(|i| {
            format!(
                "[ a lv2:InputPort , <urn:filmcraft:test:Unused> ; lv2:portProperty lv2:connectionOptional ; \
                 lv2:index {i} ; lv2:symbol \"unused_{i}\" ; lv2:name \"Unused {i}\" ] ,\n"
            )
        })
        .collect()
}

/// The shape framework-built bundles have: the UI typed in the manifest, described in a file of
/// its own, and requiring `instance-access`.
#[cfg(target_os = "linux")]
#[test]
fn an_lv2_editor_requiring_instance_access_edits_an_instance_of_its_own() {
    let _turn = turn();
    if !display() {
        return;
    }
    let (root, _) = scanned("lv2-instance-editor");
    let bundle = root.join("lv2/Test Gain.lv2");
    let manifest = MANIFEST_TTL.to_string()
        + "<urn:filmcraft:test-gain#instance-ui> a <http://lv2plug.in/ns/extensions/ui#X11UI> ;\n\
           <http://lv2plug.in/ns/lv2core#binary> <test-gain.so> ; <http://www.w3.org/2000/01/rdf-schema#seeAlso> <ui.ttl> .\n";
    std::fs::write(bundle.join("manifest.ttl"), manifest).unwrap();
    std::fs::write(
        bundle.join("ui.ttl"),
        "@prefix lv2: <http://lv2plug.in/ns/lv2core#> . @prefix ui: <http://lv2plug.in/ns/extensions/ui#> .\n\
         <urn:filmcraft:test-gain#instance-ui> lv2:requiredFeature ui:idleInterface , ui:parent , <http://lv2plug.in/ns/ext/instance-access> .\n",
    )
    .unwrap();
    let dsp = DSP_TTL.replace("ui#ui> <urn:filmcraft:test-gain#ui>", "ui#ui> <urn:filmcraft:test-gain#instance-ui>").replace(
        "[ a lv2:OutputPort , lv2:ControlPort ; lv2:index 6",
        &format!(
            "{}[ a lv2:OutputPort , atom:AtomPort ; atom:bufferType atom:Sequence ; atom:supports patch:Message ;\n\
             lv2:index 12 ; lv2:symbol \"notify\" ; lv2:name \"Notify\" ] ,\n\
             [ a lv2:OutputPort , lv2:ControlPort ; lv2:index 6",
            unused_ports(8..12)
        ),
    );
    assert!(dsp.contains("instance-ui") && dsp.contains("lv2:index 8"));
    std::fs::write(bundle.join("dsp.ttl"), dsp).unwrap();
    let host = filmcraft_plugin_host::Host;
    let report = host.scan(&install_folders(&root));
    filmcraft_project::plugin::set_scanned(report.plugins.clone());
    let lv2 = find(&report, PluginFormat::Lv2);
    assert!(host.has_editor(lv2), "{:?}", report.failures);
    let heard = Arc::new(Heard::default());
    let mut window = host.open_editor(lv2, "Gain - A1", &[0.0, 0.0], heard.clone()).expect("an editor");
    // the UI changes its instance and tells nobody: the instance's own output does
    window.set_param(0, 10.5);
    assert_eq!(heard.take(1), ["value 1 -12"]);
    // the project's value reaches the instance the UI reads
    window.set_param(1, -5.5);
    assert_eq!(heard.take(1), ["value 0 -1"]);
}

#[cfg(target_os = "linux")]
#[test]
fn an_lv2_editor_outside_its_bundle_is_not_offered() {
    let _turn = turn();
    if !display() {
        return;
    }
    let (root, report) = scanned("lv2-editor-outside");
    let lv2 = find(&report, PluginFormat::Lv2);
    let bundle = root.join("lv2/Test Gain.lv2");
    // the UI's binary now lies outside the bundle
    std::fs::copy(bundle.join("test-gain.so"), root.join("lv2/elsewhere.so")).unwrap();
    let ttl = std::fs::read_to_string(bundle.join("dsp.ttl")).unwrap();
    let moved = ttl.replace("ui#binary> <test-gain.so>", "ui#binary> <../elsewhere.so>");
    assert_ne!(moved, ttl);
    std::fs::write(bundle.join("dsp.ttl"), moved).unwrap();
    let host = filmcraft_plugin_host::Host;
    assert!(host.open_editor(lv2, "x", &[0.0, 0.0], Arc::new(Heard::default())).is_err());
}

/// One block through `fx`: the clip's channels are the constants of `levels`; what comes out, per
/// channel (the fixtures' latency is only reported, not applied).
fn constants_through(fx: &mut dyn AudioEffect, levels: &[f32]) -> Vec<f32> {
    let mut chans: Vec<Vec<f32>> = levels.iter().map(|v| vec![*v; 256]).collect();
    let mut refs: Vec<&mut [f32]> = chans.iter_mut().map(Vec::as_mut_slice).collect();
    fx.process(&mut refs);
    chans.iter().map(|c| c[200]).collect()
}

/// The LV2 bundle under `root` with its description edited by `edit`, scanned again.
fn edited_lv2(root: &Path, edit: impl Fn(&str) -> String) -> PluginDescriptor {
    let ttl = edit(DSP_TTL);
    assert_ne!(ttl, DSP_TTL, "the edit applies");
    std::fs::write(root.join("lv2/Test Gain.lv2/dsp.ttl"), ttl).unwrap();
    let report = filmcraft_plugin_host::Host.scan(&install_folders(root));
    filmcraft_project::plugin::set_scanned(report.plugins.clone());
    find(&report, PluginFormat::Lv2).clone()
}

/// Further ports for the LV2 description (appended to the plug-in's).
fn with_ports(ttl: &str, ports: &str) -> String {
    ttl.replace("lv2:portProperty lv2:toggled ] .", &format!("lv2:portProperty lv2:toggled ] , {ports} ."))
}

/// `ttl` with the audio port at `index` turned into an optional one of a type no host knows (left
/// unconnected; the indexes stay 0, 1, 2…).
fn without_audio_port(ttl: &str, index: u32) -> String {
    ttl.replace(
        &format!("lv2:AudioPort ; lv2:index {index} ;"),
        &format!("<urn:filmcraft:test:Unused> ; lv2:portProperty lv2:connectionOptional ; lv2:index {index} ;"),
    )
}

/// A port at `index` that only keeps the indexes in sequence.
const UNUSED_PORT_8: &str = "[ a lv2:InputPort , <urn:filmcraft:test:Unused> ; lv2:portProperty lv2:connectionOptional ; \
     lv2:index 8 ; lv2:symbol \"unused\" ; lv2:name \"Unused\" ]";

#[test]
fn a_mono_plugin_hears_both_sides_of_a_stereo_clip() {
    let _turn = turn();
    let (root, _) = scanned("mono");
    switches::set_main_width(&root, 1);
    let mono = filmcraft_plugin_host::Host.scan(&install_folders(&root));
    let lv2 = edited_lv2(&root, |t| without_audio_port(&without_audio_port(t, 1), 3));
    filmcraft_project::plugin::set_scanned(mono.plugins.iter().filter(|d| d.format != PluginFormat::Lv2).cloned().chain([lv2]).collect());
    let mut heard = Vec::new();
    for format in [PluginFormat::Clap, PluginFormat::Vst3, PluginFormat::Lv2] {
        let d = mono.plugins.iter().find(|d| d.format == format).unwrap_or_else(|| panic!("no mono {format:?}: {:?}", mono.failures));
        let d = filmcraft_project::plugin::scanned_descriptor(&d.effect_id()).unwrap();
        assert_eq!((d.inputs, d.outputs), (1, 1), "{format:?}");
        // sound on the right only, as one microphone of a pair
        let mut fx = running(&effect(&d, &[]));
        let out = constants_through(&mut fx, &[0.0, 0.5]);
        assert!(fx.is_running(), "{format:?}: {:?}", fx.passing_through());
        heard.push((format, out));
    }
    switches::set_main_width(&root, 2);
    for (format, out) in &heard {
        // (every fixture's default gain is unity)
        assert!(out.iter().all(|v| (v - 0.25).abs() < 1e-6), "{format:?}: both sides get the average of the two: {out:?}");
    }
}

#[test]
fn an_lv2_side_chain_is_silent_and_outputs_past_the_second_leave_the_surrounds() {
    let _turn = turn();
    let (root, _) = scanned("lv2-ports");
    let d = edited_lv2(&root, |t| {
        with_ports(
            t,
            &format!(
                "{UNUSED_PORT_8} , [ a lv2:InputPort , lv2:AudioPort ; lv2:index 9 ; lv2:symbol \"sc\" ; lv2:name \"Side\" ] , \
             [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 10 ; lv2:symbol \"out_3\" ; lv2:name \"Out 3\" ] , \
             [ a lv2:OutputPort , lv2:AudioPort ; lv2:index 11 ; lv2:symbol \"out_4\" ; lv2:name \"Out 4\" ]"
            ),
        )
    });
    assert_eq!((d.inputs, d.outputs), (3, 4));
    let mut fx = filmcraft_render::plugins::instantiate(&effect(&d, &[]), SR, 6);
    let clip = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6];
    let out = constants_through(&mut fx, &clip);
    assert_eq!(out, clip, "unity gain: L and R as they were (nothing from the third input), the surrounds untouched");
}

#[test]
fn a_mono_lv2_plugin_with_a_declared_side_chain_averages_the_clip() {
    let _turn = turn();
    let (root, _) = scanned("lv2-side-chain");
    let d = edited_lv2(&root, |t| {
        with_ports(
            &without_audio_port(&without_audio_port(t, 1), 3),
            &format!(
                "{UNUSED_PORT_8} , [ a lv2:InputPort , lv2:AudioPort ; lv2:index 9 ; lv2:symbol \"sc\" ; lv2:name \"Side\" ; lv2:portProperty lv2:isSideChain ]"
            ),
        )
    });
    let mut fx = running(&effect(&d, &[]));
    assert_eq!(constants_through(&mut fx, &[0.0, 0.5]), [0.25, 0.25], "the average on the main input, silence on the side-chain");
}

#[test]
fn an_offline_render_tells_every_format_and_a_realtime_one_does_not() {
    let _turn = turn();
    let (root, _) = scanned("offline");
    let lv2 = edited_lv2(&root, |t| {
        with_ports(
            t,
            "[ a lv2:InputPort , lv2:ControlPort ; lv2:index 8 ; lv2:symbol \"freewheel\" ; lv2:name \"Free wheel\" ; \
             lv2:designation lv2:freeWheeling ; lv2:default 0 ; lv2:minimum 0 ; lv2:maximum 1 ]",
        )
    });
    let report = filmcraft_plugin_host::Host.scan(&install_folders(&root));
    let clap = find(&report, PluginFormat::Clap);
    let vst3 = find(&report, PluginFormat::Vst3);
    for offline in [true, false] {
        switches::clap_render_mode(&root);
        for d in [clap, vst3, &lv2] {
            let mut inst = filmcraft_plugin_host::Host.instantiate(d, SR as f32, 2, 1024, offline).unwrap();
            let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
            inst.process(&mut [&mut l, &mut r]);
        }
        // CLAP_RENDER_OFFLINE is 1 (a realtime render leaves the default); VST3's kRealtime is 0
        // and kOffline 2
        assert_eq!(switches::clap_render_mode(&root), if offline { 1 } else { -1 }, "clap.render");
        let mode = if offline { 2 } else { 0 };
        assert_eq!((switches::vst3_mode(&root, 0), switches::vst3_mode(&root, 1)), (mode, mode), "VST3 set-up and block");
        assert_eq!(switches::lv2_free_wheeling(&root), i32::from(offline), "lv2:freeWheeling");
    }
}

/// The fixture's switches and records, through its exports, in the copies the host loaded.
#[allow(unsafe_code)]
mod switches {
    use std::path::Path;

    /// The library the host loads from `path`: the same path, so the same loaded copy.
    fn loaded(path: &Path) -> libloading::Library {
        // SAFETY: the test fixture, whose initialisers are safe to run.
        unsafe { libloading::Library::new(path) }.unwrap()
    }

    fn clap(root: &Path) -> libloading::Library {
        loaded(&root.join("clap/FilmCraft/test-gain.clap"))
    }

    fn vst3(root: &Path) -> libloading::Library {
        loaded(&root.join(format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH)))
    }

    /// The width of the CLAP and VST3 main ports.
    pub fn set_main_width(root: &Path, channels: u32) {
        let (clap, vst3) = (clap(root), vst3(root));
        // SAFETY: the fixture's export, of this type.
        let ports = unsafe { clap.get::<extern "C" fn(u32, u32)>(b"filmcraft_fixture_clap_ports\0") }.unwrap();
        // SAFETY: as above.
        let width = unsafe { vst3.get::<extern "C" fn(i32)>(b"filmcraft_fixture_vst3_channels\0") }.unwrap();
        ports(channels, 1);
        width(channels as i32);
    }

    /// The render mode set through `clap.render` since the last call (-1: none).
    pub fn clap_render_mode(root: &Path) -> i32 {
        let lib = clap(root);
        // SAFETY: the fixture's export, of this type.
        let f = unsafe { lib.get::<extern "C" fn() -> i32>(b"filmcraft_fixture_clap_render_mode\0") }.unwrap();
        f()
    }

    /// The VST3 process mode of the last set-up (`which` 0) or block (1).
    pub fn vst3_mode(root: &Path, which: u32) -> i32 {
        let lib = vst3(root);
        // SAFETY: the fixture's export, of this type.
        let f = unsafe { lib.get::<extern "C" fn(u32) -> i32>(b"filmcraft_fixture_vst3_mode\0") }.unwrap();
        f(which)
    }

    /// What the LV2 free-wheeling port held in the last block.
    pub fn lv2_free_wheeling(root: &Path) -> i32 {
        let lib = loaded(&root.join("lv2/Test Gain.lv2/test-gain.so"));
        // SAFETY: the fixture's export, of this type.
        let f = unsafe { lib.get::<extern "C" fn() -> i32>(b"filmcraft_fixture_lv2_free_wheeling\0") }.unwrap();
        f()
    }
}

/// A scan stuck in one module's entry must not hold up another module of the format: a changed
/// setting, a block, and another instance starting.
fn a_scan_waiting_in_one_module(format: PluginFormat, name: &str, latency: usize) {
    let _turn = turn();
    let (root, report) = scanned(name);
    let d = find(&report, format);
    let gain = d.params.iter().find(|p| p.name == "Gain").unwrap().id.clone();
    let lowered = if format == PluginFormat::Vst3 { 0.1 } else { -12.0 };
    let e = effect(d, &[]);
    let mut fx = running(&e);
    assert!(fx.is_running());
    // a second module whose entry waits until the test lets it go
    let slow = root.join("slow");
    let binary =
        if format == PluginFormat::Vst3 { slow.join(format!("Slow.vst3/Contents/{}-linux/Slow.so", std::env::consts::ARCH)) } else { slow.join("slow.clap") };
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::copy(library(), &binary).unwrap();
    let binary = binary.canonicalize().unwrap().display().to_string();
    let (hold, held) = (PathBuf::from(format!("{binary}.hold")), PathBuf::from(format!("{binary}.held")));
    std::fs::write(&hold, "").unwrap();
    let scan = std::thread::spawn(move || filmcraft_plugin_host::Host.scan(&[(format, slow)]));
    let start = std::time::Instant::now();
    while !held.exists() && start.elapsed().as_secs() < 30 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(held.exists(), "the scan is inside the slow module's entry");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        fx.set_param(&gain, lowered);
        let (mut l, mut r) = (vec![0.25f32; 256], vec![0.25f32; 256]);
        fx.process(&mut [&mut l, &mut r]);
        fx.settle();
        let latency = fx.latency();
        // and another instance starts
        let second = running(&e);
        let _ = tx.send((latency, second.is_running()));
    });
    let live = rx.recv_timeout(std::time::Duration::from_secs(10));
    let scan_still_waiting = !scan.is_finished();
    std::fs::remove_file(&hold).unwrap();
    let scanned_slow = scan.join().unwrap();
    assert_eq!(live, Ok((latency, true)), "the live plug-in waited for the scan of another module");
    assert!(scan_still_waiting);
    assert_eq!(scanned_slow.plugins.len(), 1, "{:?}", scanned_slow.failures);
}

#[test]
fn a_scan_waiting_in_one_vst3_module_does_not_hold_up_another() {
    a_scan_waiting_in_one_module(PluginFormat::Vst3, "slow-vst3", 16);
}

#[test]
fn a_scan_waiting_in_one_clap_module_does_not_hold_up_another() {
    a_scan_waiting_in_one_module(PluginFormat::Clap, "slow-clap", 32);
}

#[test]
fn the_run_up_after_a_jump_follows_the_tail_each_format_reports() {
    let _turn = turn();
    let (root, report) = scanned("tails");
    let binaries = [format!("vst3/FilmCraft/Test Gain.vst3/Contents/{}-linux/Test Gain.so", std::env::consts::ARCH), "clap/FilmCraft/test-gain.clap".into()];
    // what the fixture's VST3 and CLAP copies report, read from a file beside each
    let set = |samples: u32| {
        for b in &binaries {
            let path = root.join(b).canonicalize().unwrap();
            std::fs::write(format!("{}.tail", path.display()), samples.to_string()).unwrap();
        }
    };
    let second = SR as usize;
    for (reported, run_up) in [(3 * SR, 3 * second), (60 * SR, 10 * second), (u32::MAX, second / 2), (0, second / 2)] {
        set(reported);
        for format in [PluginFormat::Vst3, PluginFormat::Clap] {
            let mut fx = running(&effect(find(&report, format), &[]));
            fx.settle();
            assert_eq!(fx.tail(), run_up, "{format:?} reporting {reported}");
        }
    }
    // LV2 has no way to say
    assert_eq!(running(&effect(find(&report, PluginFormat::Lv2), &[])).tail(), second / 2);
}

#[test]
fn a_file_the_scan_watch_refuses_is_never_loaded() {
    use filmcraft_render::plugins::ScanWatch;

    /// Refuses the CLAP file, and counts the others it hears begin and end.
    struct Refuses(Vec<PathBuf>, usize);
    impl ScanWatch for Refuses {
        fn reading(&mut self, file: &Path) -> Option<String> {
            self.0.push(file.to_path_buf());
            file.extension().is_some_and(|e| e == "clap").then(|| "crashed during the last scan".into())
        }
        fn read(&mut self) {
            self.1 += 1;
        }
    }

    let _turn = turn();
    let root = temp("watched");
    let folders = install(&root);
    let mut watch = Refuses(Vec::new(), 0);
    let report = filmcraft_plugin_host::Host.scan_watched(&folders, &mut watch);
    assert_eq!((watch.0.len(), watch.1), (3, 2), "every file is announced, the ones read also when done: {:?}", watch.0);
    assert!(report.plugins.iter().all(|d| d.format != PluginFormat::Clap), "{:?}", report.plugins);
    assert!(report.failures.iter().any(|(p, why)| p.ends_with("test-gain.clap") && why.contains("crashed")), "{:?}", report.failures);
    let loads = std::fs::read_to_string(std::env::temp_dir().join(format!("filmcraft-fixture-loads-{}", std::process::id()))).unwrap_or_default();
    assert!(loads.lines().any(|l| l.contains("plugins-watched") && l.ends_with("Test Gain.so")), "the load log records this test's loads: {loads}");
    assert!(!loads.lines().any(|l| l.contains("plugins-watched") && l.ends_with("test-gain.clap")), "{loads}");
}
