//! Integration tests of the iPad engine host, run on the build machine (CPU rendering, no audio
//! device: the tests call the render callback themselves).

use std::time::{Duration, Instant};

use filmcraft_ios::profile::{DeviceInfo, Profile, Tier, chip};
use filmcraft_ios::{Config, Host};
use serde_json::{Value, json};

const GIB: u64 = 1 << 30;

fn device(physical_gib: u64, available_gib: u64) -> DeviceInfo {
    DeviceInfo {
        physical_memory: physical_gib * GIB,
        available_memory: available_gib * GIB,
        performance_cores: 4,
        efficiency_cores: 4,
        model: "iPad13,8".into(),
        ..Default::default()
    }
}

#[test]
fn larger_ipads_get_larger_budgets_and_play_more_at_full_resolution() {
    let small = Profile::for_device(&device(8, 5));
    let mid = Profile::for_device(&device(12, 9));
    let large = Profile::for_device(&device(16, 12));
    assert_eq!((small.tier, mid.tier, large.tier), (Tier::Standard, Tier::Plus, Tier::Max));
    assert!(small.frame_cache_mb < mid.frame_cache_mb && mid.frame_cache_mb < large.frame_cache_mb);
    assert!(small.decoder_cache_mb < large.decoder_cache_mb);
    assert!(small.prefetch_frames < large.prefetch_frames);
    // UHD plays at half resolution on 8 GB and at full resolution on 16 GB
    assert!(small.playback_scale(3840, 2160) < 1.0);
    assert!(large.playback_scale(3840, 2160) >= 1.0);
    assert!(small.playback_scale(1920, 1080) >= 1.0);
    // 8 GB makes proxies for UHD on import, 16 GB leaves UHD alone and still proxies 8K
    assert!(small.wants_proxy(3840, 2160));
    assert!(!large.wants_proxy(3840, 2160));
    assert!(large.wants_proxy(8192, 4320));
}

#[test]
fn a_16gb_ipad_without_the_increased_memory_limit_is_tuned_lower() {
    let limited = Profile::for_device(&device(16, 3));
    assert!(limited.tier < limited.hardware_tier, "{limited:?}");
    let unknown = Profile::for_device(&device(16, 0));
    assert_eq!(unknown.tier, Tier::Max, "unknown available memory does not lower the tier");
}

#[test]
fn heat_and_low_power_trim_playback() {
    let p = Profile::for_device(&device(16, 12));
    let hot = p.under_conditions(2, false);
    assert!(hot.prefetch_frames < p.prefetch_frames);
    assert!(hot.playback_scale(3840, 2160) < p.playback_scale(3840, 2160));
    let saving = p.under_conditions(0, true);
    assert!(saving.frame_workers <= p.frame_workers);
    assert_eq!(p.under_conditions(0, false), p);
}

#[test]
fn ipad_pro_model_identifiers_name_their_chip() {
    assert_eq!(chip("iPad13,4"), "M1");
    assert_eq!(chip("iPad14,6"), "M2");
    assert_eq!(chip("iPad16,5"), "M4");
    assert_eq!(chip("iPad17,2"), "M5");
    assert_eq!(chip("iPad7,5"), "");
    assert_eq!(chip("iPhone15,2"), "");
}

struct Fixture {
    _root: tempfile::TempDir,
    host: Host,
}

fn host() -> Fixture {
    let root = tempfile::tempdir().expect("temp dir");
    let p = |s: &str| root.path().join(s).to_string_lossy().into_owned();
    let cfg = Config { data_dir: p("data"), cache_dir: p("cache"), documents_dir: p("docs"), device: device(8, 5) };
    let host = Host::new(cfg).expect("host starts");
    Fixture { _root: root, host }
}

/// Ask until `f` answers (frames, peaks and jobs arrive from worker threads).
fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let t0 = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t0.elapsed() < Duration::from_secs(120), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn demo(h: &Host) {
    h.execute("file.openDemoProject", json!({"force": true})).expect("demo project opens");
}

#[test]
fn the_demo_project_shows_in_the_bins_and_the_timeline() {
    let f = host();
    demo(&f.host);
    let project = f.host.project();
    let items = project["items"].as_object().expect("items");
    assert!(items.values().any(|i| i["kind"] == "sequence"), "{project}");
    assert!(items.values().any(|i| i["media"]["hasAudio"] == true));
    let timeline = f.host.timeline(None);
    let video = timeline["video"].as_array().expect("video tracks");
    let clips: Vec<&Value> = video.iter().flat_map(|t| t["items"].as_array().into_iter().flatten()).collect();
    assert!(!clips.is_empty());
    assert!(clips.iter().all(|c| c["kind"].is_string() && c["labelColor"].as_str().is_some_and(|s| s.starts_with('#'))));
    assert!(timeline["frameTicks"].as_i64().is_some_and(|t| t > 0));
}

#[test]
fn the_program_monitor_renders_the_frame_at_the_playhead() {
    let f = host();
    demo(&f.host);
    let ask = filmcraft_ios::host::FrameAsk { view: "program".into(), ..Default::default() };
    let frame = wait_for("a program frame", || f.host.frame(&ask).filter(|fr| fr.w > 1));
    assert_eq!(frame.px.len(), (frame.w * frame.h * 4) as usize);
    // a scope of what the monitor shows
    let scope = f.host.scope(&filmcraft_ios::scopes::ScopeRequest { kind: "waveform".into(), ..Default::default() });
    let (w, h, px) = scope.expect("a waveform of the program frame");
    assert!(w > 0 && h > 0 && px.len() == w * h * 4);
    // moving the playhead brings a different frame
    f.host.execute("playhead.set", json!({"seconds": 6.0})).expect("playhead moves");
    let later = wait_for("the frame at the new playhead", || f.host.frame(&ask).filter(|fr| fr.time != frame.time));
    assert!(later.time > frame.time);
}

#[test]
fn bins_thumbnails_and_waveform_peaks_arrive() {
    let f = host();
    demo(&f.host);
    let project = f.host.project();
    let items = project["items"].as_object().expect("items");
    let video = items.values().find(|i| i["media"]["hasVideo"] == true).and_then(|i| i["id"].as_u64()).expect("a video item");
    let ask = filmcraft_ios::host::FrameAsk { view: "thumbnail".into(), item: Some(video), width: Some(160.0), ..Default::default() };
    let thumb = wait_for("a thumbnail", || f.host.frame(&ask));
    assert!(thumb.w <= 160 && thumb.w > 0);
    let audio = items.values().find(|i| i["media"]["hasAudio"] == true).and_then(|i| i["id"].as_u64()).expect("an audio item");
    let peaks = wait_for("peaks", || f.host.peaks(audio, 0));
    assert!(!peaks.is_empty());
}

#[test]
fn playback_mixes_sound_ahead_and_the_clock_moves() {
    let f = host();
    demo(&f.host);
    let audio = f.host.player().clone();
    audio.configure_audio(48_000, 2, 0.0);
    f.host.execute("playhead.set", json!({"seconds": 1.0})).expect("playhead");
    let started = f.host.play(&json!({})).expect("plays");
    assert!(started["end"].as_i64() > started["origin"].as_i64());
    let mut buf = vec![0f32; 1024 * 2];
    wait_for("sound from the mix", || {
        audio.render_audio(&mut buf, 2);
        buf.iter().any(|s| s.abs() > 1e-4).then_some(())
    });
    let t0 = f.host.player_state()["time"].as_i64().expect("a playing time");
    for _ in 0..20 {
        audio.render_audio(&mut buf, 2);
    }
    let t1 = f.host.player_state()["time"].as_i64().expect("still playing");
    assert!(t1 > t0, "the clock follows the samples played");
    // the meters saw the sound
    let meters = f.host.meters();
    assert!(meters["peakDb"].as_array().is_some_and(|p| p.iter().any(|d| d.as_f64().is_some_and(|d| d > -90.0))), "{meters}");
    let stopped = f.host.stop();
    assert_eq!(stopped["stopped"], true);
    // the playhead stays where playback was
    let poll = f.host.poll();
    assert!(poll["playhead"].as_i64() >= Some(t0));
    assert!(poll["playing"].is_null());
}

#[test]
fn an_adjustment_layer_goes_on_a_new_top_track_over_the_selection() {
    let f = host();
    demo(&f.host);
    let before = f.host.timeline(None)["video"].as_array().map_or(0, Vec::len);
    let clip = f.host.timeline(None)["video"][0]["items"][0]["clip"].as_u64().expect("a clip on V1");
    f.host.execute("timeline.select", json!({"clips": [clip], "add": false, "toggle": false})).expect("select");
    let made = f.host.add_adjustment_layer(&json!({})).expect("adjustment layer");
    assert!(made["item"].as_u64().is_some());
    let t = f.host.timeline(None);
    let tracks = t["video"].as_array().expect("tracks");
    assert_eq!(tracks.len(), before + 1);
    let top = tracks.last().and_then(|tr| tr["items"].as_array()).and_then(|i| i.first()).expect("the layer on the new track");
    assert_eq!(top["kind"], "adjustment");
    assert_eq!(top["start"], t["video"][0]["items"][0]["start"]);
}

#[test]
fn effect_controls_lists_parameters_with_their_values() {
    let f = host();
    demo(&f.host);
    let clip = f.host.timeline(None)["video"][0]["items"][0]["clip"].as_u64().expect("a clip");
    f.host.execute("effects.setParam", json!({"clip": clip, "effect": "opacity", "param": "opacity", "value": 40.0})).expect("set opacity");
    let fx = f.host.clip_effects(clip, None);
    let opacity = fx["effects"].as_array().and_then(|e| e.iter().find(|e| e["effect"] == "opacity")).expect("opacity effect");
    let param = opacity["params"].as_array().and_then(|p| p.iter().find(|p| p["id"] == "opacity")).expect("opacity param");
    assert_eq!(param["value"], json!(40.0));
    assert_eq!(param["kind"]["type"], "float");
}

#[test]
fn calls_answer_json_envelopes() {
    let f = host();
    let v = filmcraft_ios::ffi::call(&f.host, "info", &json!({}));
    assert_eq!(v["ok"], true);
    assert!(v["result"]["profile"]["tier"].is_string());
    let v = filmcraft_ios::ffi::call(&f.host, "no.such.method", &json!({}));
    assert_eq!(v["ok"], false);
    let v = filmcraft_ios::ffi::execute(&f.host, "no.such.command", json!({}));
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()));
}
