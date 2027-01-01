//! Mixer graph tests: gain and pan laws, automation, solo/mute, sends, latency, identity, speed.

use std::sync::Arc;

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource};
use filmcraft_project::mixer::{LANE_MUTE, LANE_PAN, LANE_VOLUME, send_lane};
use filmcraft_project::{
    AudioChannels, AutomationMode, ItemId, ItemKind, Keyframe, Label, MediaClip, MediaRef, ParamValue, Project, SequenceSettings, TrackKind, TrackSend,
    Transition, TransitionId,
};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange};

use crate::mixer::{LiveMix, balance, graph_latency, mix_graph, pan_law_mono};
use crate::{SourceMap, mixer};

#[path = "../tests/support/mixer.rs"]
mod support;
use support::{Rig, SR, busy_rig, kf, noise};

fn dc(_: i64, _: usize) -> f32 {
    0.5
}

fn close(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol
}

/// The renderer must request the stream selected by each clip, rather than reading stream zero
/// twice when a container item has clips on two audio tracks.
#[test]
fn audio_clips_from_one_container_mix_distinct_streams() {
    struct TwoStreams(MediaInfo);
    impl MediaSource for TwoStreams {
        fn info(&self) -> &MediaInfo {
            &self.0
        }
        fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
            Err(MediaError::NoStream("video"))
        }
        fn audio(&self, start: i64, frames: usize, sr: u32) -> filmcraft_media::Result<AudioBuffer> {
            self.audio_stream(0, start, frames, sr)
        }
        fn audio_stream(&self, stream: usize, _start: i64, frames: usize, sr: u32) -> filmcraft_media::Result<AudioBuffer> {
            let v = match stream {
                0 => 0.25,
                1 => -0.125,
                _ => return Err(MediaError::NoStream("audio")),
            };
            Ok(AudioBuffer { sample_rate: sr, channels: vec![vec![v; frames], vec![v; frames]] })
        }
    }
    let mut p = Project::new("streams");
    let seq = p.new_sequence("mix", SequenceSettings::default(), 0, 2, None);
    let mut info = MediaInfo {
        name: "two.mov".into(),
        kind: MediaKind::AudioOnly,
        duration: Tick(TICKS_PER_SECOND),
        video: None,
        audio_streams: vec![AudioStreamInfo { sample_rate: 48_000, channels: 2, codec: "PCM".into(), bits_per_sample: Some(16) }],
        container: "MOV".into(),
        start_timecode: None,
        drop_frame_timecode: false,
        file_size: None,
    };
    info.audio_streams.push(info.audio_streams[0].clone());
    let id = p.add_item(
        "two.mov",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::File { path: "two.mov".into() },
            info: info.clone(),
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    let mut map = SourceMap::default();
    map.0.insert(id, Arc::new(TwoStreams(info)));
    for stream in 0..2 {
        let mut clip = p.make_track_item(id, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)), FrameRate::FPS_24).unwrap();
        clip.audio_stream = stream;
        p.sequence_mut(seq).unwrap().audio_tracks[stream].items.push(clip);
    }
    let buffer = crate::audio::mix_sequence(&p, p.sequence(seq).unwrap(), 0, 32, &map);
    assert!(buffer.channels.iter().all(|c| c.iter().all(|&v| close(v, 0.125, 1e-6))));
}

#[test]
fn fader_gain_is_sample_exact() {
    let mut r = Rig::new(&[dc]);
    r.track(0).volume_db = -6.0;
    let [l, rr] = r.mix(1000, 256);
    let g = 0.5 * 10f32.powf(-6.0 / 20.0);
    assert!(l.iter().chain(&rr).all(|&s| close(s, g, 1e-6)), "{} vs {g}", l[0]);
    // −∞ silences; +15 dB is the top of the fader
    r.track(0).volume_db = -96.0;
    assert!(r.mix(0, 64)[0].iter().all(|&s| s == 0.0));
    r.track(0).volume_db = 15.0;
    assert!(close(r.mix(0, 64)[0][10], 0.5 * 10f32.powf(0.75), 1e-5));
    // Mix fader multiplies on top
    r.track(0).volume_db = -6.0;
    r.p.sequence_mut(r.seq).unwrap().master_volume_db = -6.0;
    assert!(close(r.mix(0, 64)[0][3], 0.5 * 10f32.powf(-12.0 / 20.0), 1e-6));
}

#[test]
fn pan_laws() {
    // mono track: −3 dB constant power (centre 0.7071 per side, power constant across the arc)
    for p in [-100.0, -50.0, 0.0, 25.0, 100.0] {
        let (l, r) = pan_law_mono((p / 100.0) as f32);
        assert!(close(l * l + r * r, 1.0, 1e-6), "power at {p}");
    }
    let (l, r) = pan_law_mono(0.0);
    assert!(close(20.0 * l.log10(), -3.0103, 1e-3) && close(l, r, 1e-7));
    let mut rig = Rig::new(&[dc]);
    rig.track(0).channels = AudioChannels::Mono;
    rig.track(0).pan = 50.0;
    let [l, r] = rig.mix(0, 128);
    let a = 1.5 * std::f32::consts::FRAC_PI_4;
    assert!(close(l[64], 0.5 * a.cos(), 1e-6) && close(r[64], 0.5 * a.sin(), 1e-6), "{} {}", l[64], r[64]);
    rig.track(0).pan = -100.0;
    let [l, r] = rig.mix(0, 128);
    assert!(close(l[1], 0.5, 1e-6) && r[1].abs() < 1e-6);
    // stereo track: balance (centre unity, far side attenuated)
    rig.track(0).channels = AudioChannels::Stereo;
    rig.track(0).pan = 0.0;
    let [l, r] = rig.mix(0, 64);
    assert!(close(l[5], 0.5, 1e-7) && close(r[5], 0.5, 1e-7));
    rig.track(0).pan = 50.0;
    let (bl, br) = balance(0.5);
    let [l, r] = rig.mix(0, 64);
    assert!(close(l[5], 0.5 * bl, 1e-6) && close(r[5], 0.5 * br, 1e-6) && br == 1.0 && bl < 0.6);
}

#[test]
fn volume_automation_is_sample_accurate_and_block_invariant() {
    let mut r = Rig::new(&[dc]);
    {
        let t = r.track(0);
        let lane = t.lane_mut(LANE_VOLUME).unwrap();
        lane.keyframes = vec![kf(0, 0.0), kf(1000, -20.0), kf(1500, -20.0), kf(1600, 0.0)];
    }
    let whole = r.mix(0, 2000);
    for k in [0usize, 1, 63, 64, 65, 127, 128, 500, 999, 1000, 1500, 1550, 1599, 1600] {
        let db = if k <= 1000 {
            -20.0 * k as f64 / 1000.0
        } else if k <= 1500 {
            -20.0
        } else if k <= 1600 {
            -20.0 + 20.0 * (k - 1500) as f64 / 100.0
        } else {
            0.0
        };
        let want = 0.5 * 10f64.powf(db / 20.0);
        assert!((whole[0][k] as f64 - want).abs() < 1e-6, "sample {k}: {} vs {want}", whole[0][k]);
    }
    // the same range cut into odd-sized requests is bit-identical
    for sizes in [&[1usize, 63, 64, 65][..], &[333], &[7, 1024, 5]] {
        let cut = r.mix_cut(0, 2000, sizes, None);
        assert_eq!(cut, whole, "cut {sizes:?}");
    }
    // Off mode ignores the automation
    r.track(0).mixer.mode = AutomationMode::Off;
    assert!(close(r.mix(1200, 16)[0][0], 0.5, 1e-7));
}

#[test]
fn fresh_gain_ranges_match_the_settled_mix() {
    for (id, param) in [("amplify", "gain"), ("volume_a", "level")] {
        for track in [false, true] {
            for automated in [false, true] {
                let mut r = Rig::new(&[dc]);
                let mut effect = filmcraft_project::find_effect(id).unwrap().instance();
                let gain = effect.param_mut(param).unwrap();
                if automated {
                    gain.keyframes = vec![kf(0, 0.0), kf(SR / 2, -18.0)];
                } else {
                    gain.value = ParamValue::Float(-18.0);
                }
                if track {
                    r.track(0).effects.push(effect);
                } else {
                    r.track(0).items[0].effects.push(effect);
                }

                let whole = r.mix(0, SR as usize);
                // Start off the automation grid, well after the last key.
                let start = 36_421;
                let fresh = r.mix(start, 1600);
                let expected = 0.5 * 10f32.powf(-18.0 / 20.0);
                for (channel, samples) in fresh.iter().enumerate() {
                    let reference = &whole[channel][start as usize..][..samples.len()];
                    assert!(reference.iter().all(|&v| close(v, expected, 1e-6)));
                    assert!(samples == reference, "{id} track={track} automated={automated}: first sample {} vs {}", samples[0], reference[0]);
                }
            }
        }
    }
}

#[test]
fn effect_and_pan_automation_on_the_block_grid() {
    let mut r = Rig::new(&[dc]);
    {
        let t = r.track(0);
        let mut amp = filmcraft_project::find_effect("amplify").unwrap().instance();
        let g = amp.param_mut("gain").unwrap();
        g.keyframes = vec![kf(0, 0.0), kf(4800, 6.0)];
        t.effects.push(amp);
        t.lane_mut(LANE_PAN).unwrap().keyframes = vec![kf(0, -100.0), kf(4800, 100.0)];
    }
    let whole = r.mix(0, 4800);
    for sizes in [&[100usize, 17][..], &[64], &[4800]] {
        assert_eq!(r.mix_cut(0, 4800, sizes, None), whole, "{sizes:?}");
    }
    // hard left at the start, hard right at the end
    assert!(whole[1][0].abs() < 1e-6 && whole[0][4799].abs() < 1e-3);
}

#[test]
fn clip_volume_and_track_automation_both_apply() {
    let mut r = Rig::new(&[dc]);
    {
        let t = r.track(0);
        let it = &mut t.items[0];
        let lvl = it.effect_mut("volume").unwrap().param_mut("level").unwrap();
        lvl.keyframes = vec![Keyframe::new(Tick::ZERO, ParamValue::Float(-6.0)), Keyframe::new(Tick(TICKS_PER_SECOND), ParamValue::Float(-6.0))];
        t.lane_mut(LANE_VOLUME).unwrap().keyframes = vec![kf(0, -6.0), kf(48_000, -6.0)];
    }
    let [l, _] = r.mix(100, 64);
    assert!(close(l[0], 0.5 * 10f32.powf(-12.0 / 20.0), 1e-6), "{}", l[0]);
}

fn level(r: &Rig) -> f32 {
    r.mix(2000, 64)[0][10]
}

fn dc1(_: i64, _: usize) -> f32 {
    0.1
}
fn dc2(_: i64, _: usize) -> f32 {
    0.2
}
fn dc4(_: i64, _: usize) -> f32 {
    0.4
}

#[test]
fn solo_and_mute_logic() {
    let mut r = Rig::new(&[dc1, dc2, dc4]);
    let s1 = r.add_submix("Submix 1");
    r.track(1).mixer.output = Some(s1);
    assert!(close(level(&r), 0.7, 1e-6));
    r.track(0).solo = true;
    assert!(close(level(&r), 0.1, 1e-6), "solo A1");
    r.track(0).muted = true;
    assert!(close(level(&r), 0.0, 1e-6), "soloed but muted");
    r.track(0).muted = false;
    r.track(0).solo = false;
    // soloing a submix keeps its sources
    r.submix(s1).solo = true;
    assert!(close(level(&r), 0.2, 1e-6), "solo S1");
    r.submix(s1).solo = false;
    // soloing a track keeps its destination submix
    r.track(1).solo = true;
    assert!(close(level(&r), 0.2, 1e-6), "solo A2 through S1");
    // solo safe: a solo-safe submix and its sources stay audible while others solo
    let s2 = r.add_submix("Dialogue");
    r.track(2).mixer.output = Some(s2);
    r.submix(s2).mixer.solo_safe = true;
    assert!(close(level(&r), 0.6, 1e-6), "solo A2 + solo-safe S2");
    r.submix(s2).mixer.solo_safe = false;
    assert!(close(level(&r), 0.2, 1e-6));
    r.track(1).solo = false;
    // mute automation (hold)
    r.track(2).lane_mut(LANE_MUTE).unwrap().keyframes = vec![kf(0, 0.0), kf(2005, 1.0)];
    let x = r.mix(2000, 10)[0].clone();
    assert!(close(x[4], 0.7, 1e-6) && close(x[5], 0.3, 1e-6), "{x:?}");
}

#[test]
fn sends_route_to_submixes() {
    let mut r = Rig::new(&[dc]);
    let fx = r.add_submix("Reverb");
    {
        let t = r.track(0);
        let mut s = TrackSend::new(fx);
        s.level_db = -6.0;
        t.mixer.sends.push(s);
    }
    let g6 = 10f32.powf(-6.0 / 20.0);
    assert!(close(level(&r), 0.5 + 0.5 * g6, 1e-6), "post-fader send adds to the Mix");
    // post-fader send follows the fader
    r.track(0).volume_db = -6.0;
    assert!(close(level(&r), 0.5 * g6 + 0.5 * g6 * g6, 1e-6));
    // pre-fader send ignores fader and mute
    r.track(0).mixer.sends[0].pre_fader = true;
    r.track(0).muted = true;
    assert!(close(level(&r), 0.5 * g6, 1e-6), "pre-fader send of a muted track");
    r.track(0).muted = false;
    r.track(0).volume_db = -96.0;
    assert!(close(level(&r), 0.5 * g6, 1e-6));
    // send level automation and submix fader
    r.track(0).lane_mut(&send_lane(0)).unwrap().keyframes = vec![kf(0, 0.0), kf(4000, 0.0)];
    r.submix(fx).volume_db = -6.0;
    assert!(close(level(&r), 0.5 * g6, 1e-6));
    // the track output can go to a submix; submixes chain forward only
    r.track(0).volume_db = 0.0;
    r.track(0).mixer.sends.clear();
    r.track(0).mixer.output = Some(fx);
    let fx2 = r.add_submix("Bus 2");
    r.submix(fx).mixer.output = Some(fx2);
    r.submix(fx2).volume_db = -6.0;
    assert!(close(level(&r), 0.5 * g6 * g6, 1e-6));
    // a backwards route (feedback) falls back to the Mix
    r.submix(fx2).mixer.output = Some(fx);
    assert!(close(level(&r), 0.5 * g6 * g6, 1e-6));
}

fn impulse(i: i64, _: usize) -> f32 {
    if i == 10_000 { 0.25 } else { 0.0 }
}

#[test]
fn latency_compensation_aligns_paths() {
    // A1 goes through a look-ahead limiter (latency), A2 is dry; both carry the same impulse.
    let mut r = Rig::new(&[impulse, impulse]);
    let mut lim = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
    lim.param_mut("max").unwrap().value = ParamValue::Float(0.0);
    r.track(0).effects.push(lim.clone());
    let lat = graph_latency(r.p.sequence(r.seq).unwrap());
    assert!(lat > 0, "limiter reports look-ahead");
    let [l, _] = r.mix(9_000, 2_000);
    let peak = l.iter().enumerate().fold((0usize, 0f32), |m, (i, &s)| if s.abs() > m.1 { (i, s.abs()) } else { m });
    assert_eq!(peak.0 + 9_000, 10_000, "aligned impulse lands on its timeline sample");
    assert!(close(peak.1, 0.5, 1e-3), "both paths sum coherently: {}", peak.1);
    // through a submix with its own latency, a send and a dry path stay aligned
    let bus = r.add_submix("Bus");
    r.submix(bus).effects.push(lim);
    r.track(1).mixer.sends.push(TrackSend::new(bus));
    let [l, _] = r.mix(9_000, 2_000);
    let peak = l.iter().enumerate().fold((0usize, 0f32), |m, (i, &s)| if s.abs() > m.1 { (i, s.abs()) } else { m });
    assert_eq!(peak.0 + 9_000, 10_000);
    assert!(close(peak.1, 0.75, 2e-3), "{}", peak.1);
    // automation is evaluated at content time: a volume step on A1 at the impulse applies to it
    r.track(0).lane_mut(LANE_VOLUME).unwrap().keyframes = vec![kf(0, 0.0), kf(9_999, 0.0), kf(10_000, -96.0)];
    r.track(0).lane_mut(LANE_VOLUME).unwrap().keyframes[1].interp = filmcraft_project::Interpolation::Hold;
    let [l, _] = r.mix(9_000, 2_000);
    assert!(close(l[1000], 0.5, 2e-3), "A1 silenced exactly at its content sample: {}", l[1000]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_tracks_do_not_queue_on_video_workers() {
    // An ordinary parallel mix inherits the caller's Rayon pool. Mark that pool so
    // we can catch playback joining the video queue without timing a render.
    fn signal(i: i64, c: usize) -> f32 {
        assert_ne!(std::thread::current().name(), Some("video-worker"));
        noise(i, c)
    }
    let video = rayon::ThreadPoolBuilder::new().num_threads(1).thread_name(|_| "video-worker".into()).build().unwrap();
    let r = Rig::new(&[signal, signal]);
    let expected = r.mix(0, 2048);
    let actual = video.install(|| r.mix_cut(0, 2048, &[1024], Some(&LiveMix::new())));
    assert_eq!(actual, expected);
}

#[test]
fn render_and_playback_paths_are_identical() {
    // export renders in large batches; playback pulls small device blocks with live meters
    let r = busy_rig(4);
    let export = r.mix_cut(0, 24_000, &[8_000], None);
    let live = LiveMix::new();
    let playback = r.mix_cut(0, 24_000, &[512, 480, 1024], Some(&live));
    assert_eq!(export, playback);
    assert!(export[0].iter().any(|s| s.abs() > 1e-3));
    let m = live.take_meters();
    assert!(m.get(&crate::mixer::MASTER).is_some_and(|p| p[0] > 0.0), "meters published");
    // deterministic: a second render from scratch is identical
    let again = Rig::new(&[]);
    drop(again);
    assert_eq!(busy_rig(4).mix_cut(0, 24_000, &[8_000], None), export);
}

#[test]
fn constant_insert_refresh_matches_grid_refresh_and_live_edits() {
    // A constant keyframe forces the old per-grid refresh path without changing any values.
    fn key_all(r: &mut Rig) {
        let seq = r.p.sequence_mut(r.seq).unwrap();
        for t in seq.audio_tracks.iter_mut().chain(seq.submix_tracks.iter_mut()) {
            for e in &mut t.effects {
                for p in e.params.values_mut() {
                    p.keyframes = vec![Keyframe::new(Tick::ZERO, p.value.clone())];
                }
            }
        }
    }
    fn render(keyed: bool) -> [Vec<f32>; 2] {
        let mut r = busy_rig(2);
        if keyed {
            key_all(&mut r);
        }
        let mut out = r.mix_cut(0, 12_000, &[511, 1, 1024, 63], None);
        for (slot, id, value) in [(0, "mid_gain", 8.0), (1, "threshold", -30.0), (2, "room", 80.0)] {
            r.track(0).effects[slot].param_mut(id).unwrap().value = ParamValue::Float(value);
        }
        if keyed {
            key_all(&mut r);
        }
        let edited = r.mix_cut(12_000, 24_000, &[17, 512, 63, 1024], None);
        for (out, more) in out.iter_mut().zip(edited) {
            out.extend(more);
        }
        out
    }
    assert_eq!(render(false), render(true));
}

#[test]
fn live_override_holds_and_ramps_back() {
    let mut r = Rig::new(&[dc]);
    r.track(0).lane_mut(LANE_VOLUME).unwrap().keyframes = vec![kf(0, 0.0), kf(96_000, 0.0)];
    let id = r.track(0).id;
    let live = LiveMix::new();
    live.hold(id, LANE_VOLUME, -6.0);
    let b = mix_graph(&r.p, r.p.sequence(r.seq).unwrap(), 0, 64, &r.map, Some(&live));
    assert!(close(b.channels[0][0], 0.5 * 10f32.powf(-0.3), 1e-6));
    // released at sample 4800 with a 4800-sample ramp: halfway back at 7200
    live.release(id, LANE_VOLUME, Tick::from_units(4800, SR), Tick::from_units(4800, SR));
    let b = mix_graph(&r.p, r.p.sequence(r.seq).unwrap(), 7200, 1, &r.map, Some(&live));
    assert!(close(b.channels[0][0], 0.5 * 10f32.powf(-3.0 / 20.0), 1e-6), "{}", b.channels[0][0]);
    let b = mix_graph(&r.p, r.p.sequence(r.seq).unwrap(), 9600, 1, &r.map, Some(&live));
    assert!(close(b.channels[0][0], 0.5, 1e-6));
}

#[test]
fn audio_transition_curves() {
    use crate::transitions::audio_gains;
    for i in 0..=20 {
        let p = i as f32 / 20.0;
        let (a, b) = audio_gains("constant_power", p);
        assert!(close(a * a + b * b, 1.0, 1e-5), "constant power keeps power at {p}");
        let (a, b) = audio_gains("constant_gain", p);
        assert!(close(a + b, 1.0, 1e-6), "constant gain keeps amplitude at {p}");
        let (a, b) = audio_gains("exponential_fade", p);
        assert!((0.0..=1.0).contains(&a) && (0.0..=1.0).contains(&b));
    }
    for k in ["constant_power", "constant_gain", "exponential_fade"] {
        assert_eq!(audio_gains(k, 0.0), (1.0, 0.0), "{k} starts on A");
        let (a, b) = audio_gains(k, 1.0);
        assert!(a.abs() < 1e-6 && close(b, 1.0, 1e-6), "{k} ends on B");
    }
}

/// A transition centred on a cut mixes both clips across its whole length: the outgoing clip plays
/// on past its out point and the incoming one starts before its in point (their handles), as the
/// picture does, so the two overlap instead of each just dipping at the cut. The incoming source is
/// a ramp, so its handle must come from the media just before its in point.
#[test]
fn audio_transition_on_a_cut_crossfades_through_the_handles() {
    fn ramp(i: i64, _: usize) -> f32 {
        i as f32 * 1e-6
    }
    let mut r = Rig::new(&[dc1, ramp]);
    let (a_src, b_src) = (r.track(0).items[0].item, r.track(1).items[0].item);
    let sec = |s: f64| Tick::from_seconds_f64(s);
    let a = r.p.make_track_item(a_src, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, sec(1.0)), FrameRate::FPS_24).unwrap();
    let b = r.p.make_track_item(b_src, TrackKind::Audio, sec(1.0), TimeRange::new(sec(2.0), sec(1.0)), FrameRate::FPS_24).unwrap();
    let effect = filmcraft_project::vtransition::find_transition("constant_gain", filmcraft_project::EffectKind::AudioTransition).unwrap().instance();
    let tr = Transition {
        id: TransitionId(1),
        effect,
        start: sec(0.75),
        duration: sec(0.5),
        from: Some(a.id),
        to: Some(b.id),
        align: Default::default(),
        reverse: false,
    };
    r.track(1).items.clear();
    let t0 = r.track(0);
    t0.items = vec![a, b];
    t0.transitions.push(tr);
    // the incoming clip plays media sample 96 000 at the cut (sample 48 000)
    let b_at = |s: i64| ramp(s + 48_000, 0);
    // constant gain at p = 0.25, 0.5 (the cut), 0.75: (1 - p)·A + p·B
    for (s, p) in [(42_000, 0.25), (48_000, 0.5), (54_000, 0.75)] {
        let want = (1.0 - p) * 0.1 + p * b_at(s);
        let [l, rr] = r.mix(s, 1);
        assert!(close(l[0], want, 1e-5) && close(rr[0], want, 1e-5), "sample {s}: {} (want {want})", l[0]);
    }
    // outside the transition each clip plays alone, at full level
    for (s, want) in [(35_000, 0.1), (61_000, b_at(61_000))] {
        assert!(close(r.mix(s, 1)[0][0], want, 1e-6), "sample {s}");
    }
}

// ------------------------------------------------------------------------------------- 5.1

/// Distinct DC level per source channel: 0.1, 0.2, … (L, R, C, LFE, Ls, Rs for 6-channel sources).
fn chan_dc(_: i64, c: usize) -> f32 {
    (c + 1) as f32 * 0.1
}

fn set_master_51(r: &mut Rig) {
    r.p.sequence_mut(r.seq).unwrap().settings.audio_master = AudioChannels::Surround51;
}

fn mix_all(r: &Rig, start: i64, n: usize) -> Vec<Vec<f32>> {
    mix_graph(&r.p, r.p.sequence(r.seq).unwrap(), start, n, &r.map, None).channels
}

#[test]
fn stereo_and_mono_tracks_into_a_51_mix_use_the_51_panner() {
    use filmcraft_project::mixer::{LANE_PAN51_CENTER, LANE_PAN51_LFE, LANE_PAN51_X, LANE_PAN51_Y};
    let mut r = Rig::new(&[chan_dc]);
    set_master_51(&mut r);
    // stereo track at the default puck (front centre): L → L, R → R, nothing else
    let m = mix_all(&r, 0, 256);
    assert_eq!(m.len(), 6);
    let at = |m: &Vec<Vec<f32>>, c: usize| m[c][100];
    assert!(close(at(&m, 0), 0.1, 1e-6) && close(at(&m, 1), 0.2, 1e-6), "{:?}", m.iter().map(|c| c[100]).collect::<Vec<_>>());
    for c in 2..6 {
        assert!(at(&m, c).abs() < 1e-6, "channel {c} = {}", at(&m, c));
    }
    // LFE knob: mean of the source channels
    r.track(0).set_lane_static(LANE_PAN51_LFE, 0.0);
    let m = mix_all(&r, 0, 256);
    assert!(close(at(&m, 3), 0.15, 1e-6));
    r.track(0).set_lane_static(LANE_PAN51_LFE, -96.0);
    // mono track: folded, then a point source; front centre at 100 % centre = C only
    r.track(0).channels = AudioChannels::Mono;
    let m = mix_all(&r, 0, 256);
    assert!(close(at(&m, 2), 0.15, 1e-6) && at(&m, 0).abs() < 1e-6 && at(&m, 4).abs() < 1e-6);
    // hard rear right
    r.track(0).set_lane_static(LANE_PAN51_X, 100.0);
    r.track(0).set_lane_static(LANE_PAN51_Y, -100.0);
    let m = mix_all(&r, 0, 256);
    assert!(close(at(&m, 5), 0.15, 1e-6));
    // room centre, 0 % centre: equal power over L, R, Ls, Rs (−6 dB each)
    r.track(0).set_lane_static(LANE_PAN51_X, 0.0);
    r.track(0).set_lane_static(LANE_PAN51_Y, 0.0);
    r.track(0).set_lane_static(LANE_PAN51_CENTER, 0.0);
    let m = mix_all(&r, 0, 256);
    for c in [0, 1, 4, 5] {
        assert!(close(at(&m, c), 0.075, 1e-6), "channel {c}");
    }
    let power: f32 = (0..6).map(|c| at(&m, c) * at(&m, c)).sum();
    assert!(close(power, 0.15 * 0.15, 1e-6), "equal power: {power}");
}

#[test]
fn a_51_track_passes_through_a_51_mix_and_folds_into_stereo() {
    let mut r = Rig::with_channels(&[chan_dc], 6);
    r.track(0).channels = AudioChannels::Surround51;
    set_master_51(&mut r);
    let m = mix_all(&r, 0, 256);
    for (c, ch) in m.iter().enumerate() {
        assert!(close(ch[17], (c + 1) as f32 * 0.1, 1e-6), "channel {c} = {}", ch[17]);
    }
    // the same track into a stereo Mix: ITU-R BS.775 downmix (LFE omitted)
    r.p.sequence_mut(r.seq).unwrap().settings.audio_master = AudioChannels::Stereo;
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let st = mix_all(&r, 0, 256);
    assert_eq!(st.len(), 2);
    assert!(close(st[0][9], 0.1 + k * 0.3 + k * 0.5, 1e-6) && close(st[1][9], 0.2 + k * 0.3 + k * 0.6, 1e-6));
    // mix_sequence of a 5.1 Mix is the BS.775 stereo fold of the 6-channel mix
    set_master_51(&mut r);
    let folded = crate::audio::mix_sequence(&r.p, r.p.sequence(r.seq).unwrap(), 0, 256, &r.map);
    assert_eq!(folded.channels.len(), 2);
    assert!(close(folded.channels[0][9], st[0][9], 1e-6) && close(folded.channels[1][9], st[1][9], 1e-6));
    // Front Only mixdown for playback devices drops the surrounds
    let front = crate::audio::mix_sequence_layout(
        &r.p,
        r.p.sequence(r.seq).unwrap(),
        0,
        256,
        &r.map,
        filmcraft_audio_dsp::channels::Layout::Stereo,
        filmcraft_audio_dsp::channels::Mixdown::Front,
    );
    assert!(close(front.channels[0][9], 0.1 + k * 0.3, 1e-6));
    // meters: one per channel of the strip
    let live = LiveMix::new();
    mix_graph(&r.p, r.p.sequence(r.seq).unwrap(), 0, 256, &r.map, Some(&live));
    let meters = live.take_meters();
    assert_eq!(meters.get(&crate::mixer::MASTER).map(Vec::len), Some(6));
    assert!(close(meters[&crate::mixer::MASTER][5], 0.6, 1e-6));
}

#[test]
fn a_51_source_on_a_stereo_track_folds_down_instead_of_dropping_centre_and_surrounds() {
    // the default after New Sequence From Clip: a 5.1 file on a stereo track in a stereo Mix
    let mut r = Rig::with_channels(&[chan_dc], 6);
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let (lo, ro) = (0.1 + k * 0.3 + k * 0.5, 0.2 + k * 0.3 + k * 0.6);
    let st = mix_all(&r, 0, 256);
    assert_eq!(st.len(), 2);
    assert!(close(st[0][9], lo, 1e-6) && close(st[1][9], ro, 1e-6), "BS.775 fold, got {} / {}", st[0][9], st[1][9]);
    // a six-channel pick folds the picked channels (here the source reversed: Rs, Ls, LFE, C, R, L)
    r.track(0).items[0].source_channels = vec![5, 4, 3, 2, 1, 0];
    let st = mix_all(&r, 0, 256);
    assert!(close(st[0][9], 0.6 + k * 0.4 + k * 0.2, 1e-6) && close(st[1][9], 0.5 + k * 0.4 + k * 0.1, 1e-6));
    // a stereo pick still plays exactly those two channels
    r.track(0).items[0].source_channels = vec![2, 4];
    let st = mix_all(&r, 0, 256);
    assert!(close(st[0][9], 0.3, 1e-6) && close(st[1][9], 0.5, 1e-6));
}

#[test]
fn stereo_track_through_a_51_submix_into_a_stereo_mix() {
    let mut r = Rig::new(&[chan_dc]);
    let sub = r.add_submix("5.1 bus");
    r.submix(sub).channels = AudioChannels::Surround51;
    r.track(0).mixer.output = Some(sub);
    // puck hard left at the front: source L on L, source R at front centre (C); folded into stereo
    // L = L + k·C, R = k·C
    r.track(0).set_lane_static(filmcraft_project::mixer::LANE_PAN51_X, -100.0);
    let st = mix_all(&r, 0, 128);
    let k = std::f32::consts::FRAC_1_SQRT_2;
    assert!(close(st[0][50], 0.1 + k * 0.2, 1e-6) && close(st[1][50], k * 0.2, 1e-6), "{} {}", st[0][50], st[1][50]);
}

#[test]
fn pan51_automation_is_block_invariant() {
    use filmcraft_project::mixer::LANE_PAN51_X;
    let mut r = Rig::new(&[noise]);
    set_master_51(&mut r);
    let p = r.track(0).lane_mut(LANE_PAN51_X).unwrap();
    p.keyframes.push(kf(0, -100.0));
    p.keyframes.push(kf(12_000, 100.0));
    let whole = mix_all(&r, 0, 12_000);
    let mut cut: Vec<Vec<f32>> = vec![Vec::new(); 6];
    let mut pos = 0i64;
    for m in [97usize, 1000, 4000, 6903] {
        let b = mix_all(&r, pos, m);
        for (c, ch) in b.into_iter().enumerate() {
            cut[c].extend(ch);
        }
        pos += m as i64;
    }
    assert_eq!(whole, cut);
    // the puck moved from left to right: L dominates early, R late
    let energy = |c: usize, a: usize, b: usize| whole[c][a..b].iter().map(|x| x * x).sum::<f32>();
    assert!(energy(0, 0, 2000) > 5.0 * energy(1, 0, 2000));
    assert!(energy(1, 10_000, 12_000) > 5.0 * energy(0, 10_000, 12_000));
}

/// A damaged project can hold a sequence that contains itself (the editor refuses to make one).
/// Mixing it must end: this used to recurse until the stack overflowed.
#[test]
fn a_sequence_nested_in_itself_mixes_to_an_end() {
    let mut p = Project::new("cycle");
    let a = p.new_sequence("a", SequenceSettings::default(), 1, 1, None);
    let b = p.new_sequence("b", SequenceSettings::default(), 1, 1, None);
    let rate = FrameRate::default();
    let second = TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND));
    // a holds itself and b; b holds a
    for (outer, inner) in [(a, a), (a, b), (b, a)] {
        let it = p.make_track_item(inner, TrackKind::Audio, Tick::ZERO, second, rate).unwrap();
        p.sequence_mut(outer).unwrap().audio_tracks[0].items.push(it);
    }
    let seq = p.sequence(a).unwrap();
    let out = mix_graph(&p, seq, 0, 4800, &SourceMap::default(), None);
    assert_eq!(out.channels.len(), 2);
    assert!(out.channels.iter().all(|c| c.len() == 4800 && c.iter().all(|s| *s == 0.0)), "no source: silence");
}

// ---- the sound of nested sequences

/// A mono-in-stereo sine that knows its sample rate: the same pitch at whatever rate it is read.
struct Tone {
    info: MediaInfo,
    hz: f64,
}

impl Tone {
    fn at(&self, seconds: f64) -> f32 {
        (std::f64::consts::TAU * self.hz * seconds).sin() as f32 * 0.5
    }
}

impl MediaSource for Tone {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        Err(MediaError::Unsupported("audio only".into()))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        let ch: Vec<f32> = (0..frames).map(|i| self.at((start + i as i64) as f64 / sample_rate as f64)).collect();
        Ok(AudioBuffer { sample_rate, channels: vec![ch.clone(), ch] })
    }
}

/// An outer 48 kHz sequence whose A1 holds one clip of an inner sequence (at `inner_rate`) that
/// holds 10 s of a 500 Hz tone. Returns the project, the outer sequence, the sources and the tone.
fn nested_tone(inner_rate: u32) -> (Project, ItemId, SourceMap, Arc<Tone>) {
    let mut p = Project::new("nest");
    let ten = TimeRange::new(Tick::ZERO, Tick(10 * TICKS_PER_SECOND));
    let info = MediaInfo {
        name: "tone".into(),
        kind: MediaKind::AudioOnly,
        duration: ten.duration,
        video: None,
        audio_streams: vec![AudioStreamInfo { sample_rate: 48_000, channels: 2, codec: "test".into(), bits_per_sample: Some(32) }],
        container: "test".into(),
        start_timecode: None,
        drop_frame_timecode: false,
        file_size: None,
    };
    let media = p.add_item(
        "tone",
        Label::Iris,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::File { path: "/tone.wav".into() },
            info: info.clone(),
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: vec![],
            offline: false,
            proxy: None,
            proxy_made_from: None,
            identity: None,
            last_read: None,
        })),
        None,
    );
    let tone = Arc::new(Tone { info, hz: 500.0 });
    let mut map = SourceMap::default();
    map.0.insert(media, tone.clone());
    let inner = p.new_sequence("inner", SequenceSettings { sample_rate: inner_rate, ..SequenceSettings::default() }, 1, 1, None);
    let clip = p.make_track_item(media, TrackKind::Audio, Tick::ZERO, ten, FrameRate::FPS_24).unwrap();
    p.sequence_mut(inner).unwrap().audio_tracks[0].items.push(clip);
    let outer = p.new_sequence("outer", SequenceSettings { sample_rate: 48_000, ..SequenceSettings::default() }, 1, 1, None);
    let nest = p.make_track_item(inner, TrackKind::Audio, Tick::ZERO, ten, FrameRate::FPS_24).unwrap();
    p.sequence_mut(outer).unwrap().audio_tracks[0].items.push(nest);
    (p, outer, map, tone)
}

/// The largest difference between the mix's left channel and `want(seconds)`, over samples
/// `skip..` (resampling and fades settle within the first few samples).
fn worst(mix: &AudioBuffer, start: i64, skip: usize, want: impl Fn(f64) -> f32) -> f32 {
    mix.channels[0].iter().enumerate().skip(skip).map(|(i, s)| (s - want((start + i as i64) as f64 / 48_000.0)).abs()).fold(0.0, f32::max)
}

#[test]
fn a_nest_plays_its_sequence_as_it_sounds_there() {
    let (p, outer, map, tone) = nested_tone(48_000);
    let start = 48_000 * 2;
    let mix = mix_graph(&p, p.sequence(outer).unwrap(), start, 4800, &map, None);
    assert!(worst(&mix, start, 0, |t| tone.at(t)) < 1e-4);
}

#[test]
fn a_nest_at_another_sample_rate_keeps_its_pitch_and_timing() {
    // the nested sequence used to be read sample for sample: a 44.1 kHz nest in a 48 kHz
    // sequence played 8.8% fast and sharp
    for rate in [44_100, 96_000, 32_000] {
        let (p, outer, map, tone) = nested_tone(rate);
        let start = 48_000 * 3 + 17;
        let mix = mix_graph(&p, p.sequence(outer).unwrap(), start, 4800, &map, None);
        assert_eq!(mix.channels[0].len(), 4800);
        assert!(worst(&mix, start, 8, |t| tone.at(t)) < 0.01, "{rate} Hz nest: off by {}", worst(&mix, start, 8, |t| tone.at(t)));
    }
}

#[test]
fn speed_and_reverse_on_a_nest_change_its_sound_like_a_clips() {
    // speed and reverse used to be ignored for the sound of a nest
    let (mut p, outer, map, tone) = nested_tone(48_000);
    let nest = &mut p.sequence_mut(outer).unwrap().audio_tracks[0].items[0];
    nest.speed = 2.0;
    nest.duration = Tick(5 * TICKS_PER_SECOND);
    let start = 48_000 + 5;
    let mix = mix_graph(&p, p.sequence(outer).unwrap(), start, 4800, &map, None);
    assert!(worst(&mix, start, 8, |t| tone.at(2.0 * t)) < 0.01, "double speed: twice as far into the sequence, an octave up");
    // reversed at normal speed: the 10 s nest plays from its end
    let nest = &mut p.sequence_mut(outer).unwrap().audio_tracks[0].items[0];
    nest.speed = 1.0;
    nest.duration = Tick(10 * TICKS_PER_SECOND);
    nest.reverse = true;
    let mix = mix_graph(&p, p.sequence(outer).unwrap(), start, 4800, &map, None);
    // (a reversed clip reads its source a sample or two off, media and nests alike)
    let w = (0..4).map(|k| worst(&mix, start, 8, |t| tone.at(10.0 - t - k as f64 / 48_000.0))).fold(f32::MAX, f32::min);
    assert!(w < 0.01, "reversed: off by {w}");
}

#[test]
fn a_nest_trimmed_in_starts_later_in_its_sequence() {
    let (mut p, outer, map, tone) = nested_tone(44_100);
    let nest = &mut p.sequence_mut(outer).unwrap().audio_tracks[0].items[0];
    nest.source_in = Tick(3 * TICKS_PER_SECOND);
    nest.duration = Tick(7 * TICKS_PER_SECOND);
    let start = 48_000;
    let mix = mix_graph(&p, p.sequence(outer).unwrap(), start, 4800, &map, None);
    assert!(worst(&mix, start, 8, |t| tone.at(t + 3.0)) < 0.01);
}

#[test]
fn a_graph_with_absurd_latency_is_refused_not_allocated() {
    let mut r = Rig::new(&[impulse]);
    let mut lim = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
    lim.param_mut("max").unwrap().value = ParamValue::Float(0.0);
    // a chain of submixes, each through its own look-ahead limiter
    let chain: Vec<_> = (0..600).map(|i| r.add_submix(&format!("S{i}"))).collect();
    for (i, id) in chain.iter().enumerate() {
        for _ in 0..filmcraft_project::mixer::MAX_INSERTS {
            r.submix(*id).effects.push(lim.clone());
        }
        r.submix(*id).mixer.output = chain.get(i + 1).copied();
    }
    r.track(0).mixer.output = Some(chain[0]);
    // hundreds of limiters of about 26 ms each add up past 10 s of latency at 48 kHz
    assert_eq!(graph_latency(r.p.sequence(r.seq).unwrap()), 0);
    let [l, _] = r.mix(0, 1_000);
    assert!(l.iter().all(|s| *s == 0.0));
    // the refusal is remembered: the next block is silent too, without building the graph again
    let [l, _] = r.mix(1_000, 1_000);
    assert!(l.iter().all(|s| *s == 0.0));
}

#[test]
fn a_refused_51_graph_returns_six_channels_of_silence() {
    let mut r = Rig::new(&[dc]);
    set_master_51(&mut r);
    let mut lim = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
    lim.param_mut("max").unwrap().value = ParamValue::Float(0.0);
    let chain: Vec<_> = (0..600).map(|i| r.add_submix(&format!("S{i}"))).collect();
    for (i, id) in chain.iter().enumerate() {
        for _ in 0..filmcraft_project::mixer::MAX_INSERTS {
            r.submix(*id).effects.push(lim.clone());
        }
        r.submix(*id).mixer.output = chain.get(i + 1).copied();
    }
    r.track(0).mixer.output = Some(chain[0]);
    let out = mix_all(&r, 0, 1_000);
    assert_eq!(out.len(), 6, "a 5.1 Mix keeps its width when the graph is refused");
    assert!(out.iter().all(|c| c.iter().all(|s| *s == 0.0)));
}

// ---- Speed/Duration ▸ Maintain Audio Pitch

/// Positive-going zero crossings per second of the mix's left channel.
fn pitch_hz(mix: &AudioBuffer) -> f64 {
    let x = &mix.channels[0];
    let n = x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    n as f64 * 48_000.0 / x.len() as f64
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt()
}

/// The 500 Hz nest of [`nested_tone`] at `speed` (reversed with `reverse`), with Maintain Audio
/// Pitch on or off. Each test picks its own speed and length: chains are kept per clip.
fn tone_at_speed(speed: f64, reverse: bool, maintain_pitch: bool) -> (Project, ItemId, SourceMap) {
    let (mut p, outer, map, _) = nested_tone(48_000);
    let nest = &mut p.sequence_mut(outer).unwrap().audio_tracks[0].items[0];
    nest.speed = speed;
    nest.reverse = reverse;
    nest.maintain_pitch = maintain_pitch;
    nest.duration = Tick((10.0 / speed * TICKS_PER_SECOND as f64) as i64);
    (p, outer, map)
}

#[test]
fn maintain_audio_pitch_keeps_a_faster_or_slower_clip_at_its_pitch() {
    for (speed, reverse) in [(2.0, false), (0.5, false), (1.5, true), (3.0, false)] {
        let (p, outer, map) = tone_at_speed(speed, reverse, true);
        let start = 48_000 + 123;
        let mix = mix_graph(&p, p.sequence(outer).unwrap(), start, 24_000, &map, None);
        let hz = pitch_hz(&mix);
        assert!((hz - 500.0).abs() < 10.0, "{speed}× (reversed: {reverse}) with Maintain Audio Pitch: {hz} Hz");
        // in-phase grains: the level of the tone (0.5 peak), with no dips at the crossfades
        let level = rms(&mix.channels[0]);
        assert!((level - 0.5 / 2f64.sqrt()).abs() < 0.02, "{speed}×: rms {level}");
        assert!(mix.channels.iter().flatten().all(|s| s.is_finite() && s.abs() <= 0.51));
    }
    // without it the clip is resampled: an octave up at double speed
    let (p, outer, map) = tone_at_speed(2.0, false, false);
    let mix = mix_graph(&p, p.sequence(outer).unwrap(), 48_000, 24_000, &map, None);
    assert!((pitch_hz(&mix) - 1000.0).abs() < 10.0, "{}", pitch_hz(&mix));
}

/// A read whose source span is longer than one stretch can take (a very fast clip read in one long
/// request) is left to varispeed: `stretch::read` declines it without reading the source.
#[test]
fn a_stretch_too_long_for_one_read_falls_back_to_varispeed() {
    let (p, outer, _) = tone_at_speed(100.0, false, true);
    let mut item = p.sequence(outer).unwrap().audio_tracks[0].items[0].clone();
    item.duration = Tick(1000 * TICKS_PER_SECOND);
    let reads = std::cell::Cell::new(0);
    let src = |_: i64, n: usize| {
        reads.set(reads.get() + 1);
        Some(AudioBuffer::silence(48_000, 2, n))
    };
    // 200 000 output samples at 100× read 20 million source samples, more than 2^24
    assert!(crate::stretch::read(&item, &src, 0, 200_000, 48_000, 2).is_none());
    assert_eq!(reads.get(), 0, "the source is not read");
    // a short read of the same clip is stretched
    assert!(crate::stretch::read(&item, &src, 0, 4_800, 48_000, 2).is_some());
}

#[test]
fn a_time_stretched_clip_sounds_the_same_however_playback_cuts_its_reads() {
    let (p, outer, map) = tone_at_speed(1.25, false, true);
    let seq = p.sequence(outer).unwrap();
    let start = 48_000 * 2 + 7;
    let whole = mix_graph(&p, seq, start, 30_000, &map, None);
    // the same samples read in playback-sized blocks, and in odd sizes, continue one chain
    for block in [1024usize, 997, 4096] {
        let mut cut = vec![Vec::new(), Vec::new()];
        let mut at = start;
        while (at - start) < 30_000 {
            let n = block.min(30_000 - (at - start) as usize);
            let b = mix_graph(&p, seq, at, n, &map, None);
            for (c, ch) in cut.iter_mut().zip(&b.channels) {
                c.extend_from_slice(ch);
            }
            at += n as i64;
        }
        for (a, b) in whole.channels.iter().zip(&cut) {
            let diff = a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max);
            assert!(diff < 1e-6, "blocks of {block}: off by {diff}");
        }
    }
    // a read somewhere else (a seek) starts a new chain: still the tone, at its pitch
    let seek = mix_graph(&p, seq, 48_000 * 5 + 31, 12_000, &map, None);
    assert!((pitch_hz(&seek) - 500.0).abs() < 12.0, "{}", pitch_hz(&seek));
}

// Maintain Audio Pitch on noise: a pure tone looks right from any aligned grain (chains that
// differ by whole periods give the same samples), so these compare reads sample for sample on
// white noise, where any grain at another position shows.

/// Deterministic white noise in [-0.5, 0.5), a different sequence per channel.
fn noise_at(c: usize, s: i64) -> f32 {
    let mut z = (s as u64).wrapping_add((c as u64) << 48).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z ^= z >> 31;
    z = z.wrapping_mul(0xBF58_4476_D1CE_4E5B);
    z ^= z >> 29;
    (z >> 40) as f32 / (1u64 << 24) as f32 - 0.5
}

/// `len` samples from source sample `m0` of a two-channel source whose channel `c` at sample `s`
/// is `f(c, s)`.
fn noise_source(f: impl Fn(usize, i64) -> f32, m0: i64, len: usize) -> Option<AudioBuffer> {
    Some(AudioBuffer { sample_rate: 48_000, channels: (0..2).map(|c| (0..len as i64).map(|i| f(c, m0 + i)).collect()).collect() })
}

/// A 2 s clip at timeline 1 s of source from 3 s on, at `speed` (reversed with `reverse`), with
/// Maintain Audio Pitch. `id` keys its chains: each test uses its own ids.
fn stretched_clip(id: u64, speed: f64, reverse: bool) -> filmcraft_project::TrackItem {
    let (p, outer, _) = tone_at_speed(speed, reverse, true);
    let mut item = p.sequence(outer).unwrap().audio_tracks[0].items[0].clone();
    item.id = filmcraft_project::ClipId(id);
    item.start = Tick(TICKS_PER_SECOND);
    item.duration = Tick(2 * TICKS_PER_SECOND);
    item.source_in = Tick(3 * TICKS_PER_SECOND);
    item
}

/// Timeline samples `[a0, a0 + total)` of `item` read with `stretch::read` in blocks of `block`.
fn stretched(item: &filmcraft_project::TrackItem, src: &dyn Fn(i64, usize) -> Option<AudioBuffer>, a0: i64, total: usize, block: usize) -> Vec<Vec<f32>> {
    let mut out = vec![Vec::new(), Vec::new()];
    let mut at = a0;
    while ((at - a0) as usize) < total {
        let n = block.min(total - (at - a0) as usize);
        let b = crate::stretch::read(item, src, at, n, 48_000, 2).expect("stretched");
        for (o, c) in out.iter_mut().zip(&b.channels) {
            o.extend_from_slice(c);
        }
        at += n as i64;
    }
    out
}

#[test]
fn a_stretched_noise_clip_reads_the_same_whole_or_in_blocks() {
    let src = |m0: i64, len: usize| noise_source(noise_at, m0, len);
    for (i, (speed, reverse)) in [(1.25, false), (0.5, false), (2.0, true), (3.0, false)].into_iter().enumerate() {
        let a0 = 48_000 + 4_321;
        let whole = stretched(&stretched_clip(0x1684_0100 + i as u64, speed, reverse), &src, a0, 30_000, 30_000);
        assert!(whole[0].iter().any(|s| s.abs() > 0.1), "{speed}×: not silent");
        for (j, block) in [1024usize, 997, 4096, 333].into_iter().enumerate() {
            let id = 0x1684_0200 + (i as u64) * 16 + j as u64;
            let cut = stretched(&stretched_clip(id, speed, reverse), &src, a0, 30_000, block);
            assert_eq!(whole, cut, "{speed}× (reversed: {reverse}) in blocks of {block}");
        }
    }
}

/// Two readers of one clip at once (an export and a scrub just before each of its blocks, say)
/// each get exactly what they get alone: neither continues the other's chain.
#[test]
fn two_interleaved_readers_of_a_stretched_clip_each_read_as_if_alone() {
    let src = |m0: i64, len: usize| noise_source(noise_at, m0, len);
    let (speed, base, blocks) = (1.5, 48_000 + 5_000, 24);
    // reader A plays blocks of 1024 in order; reader B reads 500 samples starting 600 before each
    let a_reads: Vec<i64> = (0..blocks).map(|b| base + b * 1024).collect();
    let alone_a = stretched(&stretched_clip(0x1684_0300, speed, false), &src, base, blocks as usize * 1024, 1024);
    let alone_b: Vec<Vec<Vec<f32>>> = a_reads.iter().map(|&a| stretched(&stretched_clip(0x1684_0301, speed, false), &src, a - 600, 500, 500)).collect();
    let shared = stretched_clip(0x1684_0302, speed, false);
    let mut a = vec![Vec::new(), Vec::new()];
    for (&at, b_alone) in a_reads.iter().zip(&alone_b) {
        assert_eq!(&stretched(&shared, &src, at - 600, 500, 500), b_alone, "reader B at {at}");
        for (o, c) in a.iter_mut().zip(stretched(&shared, &src, at, 1024, 1024)) {
            o.extend_from_slice(&c);
        }
    }
    assert_eq!(a, alone_a, "reader A");
}

/// Grains read only the clip's own source: what lies past its in and out points (the handles)
/// never plays, forwards or reversed, slower or faster.
#[test]
fn a_stretched_clip_plays_none_of_its_handles() {
    for (i, (speed, reverse)) in [(0.5, false), (0.25, false), (3.0, false), (0.5, true), (3.0, true)].into_iter().enumerate() {
        let item = stretched_clip(0x1684_0400 + 2 * i as u64, speed, reverse);
        // the clip's source span at 48 kHz, and a loud burst just outside it on both sides
        let (s_in, s_out) = (item.source_in.to_units_floor(48_000), item.source_out().to_units_floor(48_000));
        let clean = |m0: i64, len: usize| noise_source(|c, s| if (s_in..s_out).contains(&s) { noise_at(c, s) } else { 0.0 }, m0, len);
        let burst = |m0: i64, len: usize| noise_source(|c, s| if (s_in..s_out).contains(&s) { noise_at(c, s) } else { 100.0 }, m0, len);
        let (a0, total) = (48_000, 96_000);
        let want = stretched(&item, &clean, a0, total, 1024);
        let got = stretched(&stretched_clip(0x1684_0401 + 2 * i as u64, speed, reverse), &burst, a0, total, 1024);
        assert!(got.iter().flatten().all(|s| s.abs() <= 0.5), "{speed}× (reversed: {reverse}): the handles play");
        assert_eq!(got, want, "{speed}× (reversed: {reverse})");
    }
}

/// A clip that plays one channel of a two-channel source is aligned on that channel alone: what
/// the other channel holds (another mic, LTC) changes nothing it plays, and it isn't stretched.
#[test]
fn a_stretched_clip_aligns_on_the_channels_it_plays() {
    let mut mono = stretched_clip(0x1684_0500, 1.5, false);
    mono.source_channels = vec![0];
    let mut other = mono.clone();
    other.id = filmcraft_project::ClipId(0x1684_0501);
    let quiet = |m0: i64, len: usize| noise_source(|c, s| if c == 0 { noise_at(0, s) } else { 0.0 }, m0, len);
    let ltc = |m0: i64, len: usize| noise_source(|c, s| if c == 0 { noise_at(0, s) } else { 0.9 * noise_at(1, s).signum() }, m0, len);
    let a = stretched(&mono, &quiet, 60_000, 20_000, 1024);
    let b = stretched(&other, &ltc, 60_000, 20_000, 1024);
    assert_eq!(a[0], b[0], "the played channel");
    assert!(b[1].iter().all(|s| *s == 0.0), "the unplayed channel isn't stretched");
    // the same clip playing both channels stretches both
    let mut both = stretched_clip(0x1684_0502, 1.5, false);
    both.source_channels = vec![0, 1];
    assert!(stretched(&both, &ltc, 60_000, 4_800, 1024)[1].iter().any(|s| s.abs() > 0.5));
}

// ------------------------------------------------------------------------------------- live ducking

/// A voice that speaks from 2 s to 3 s of its clip.
fn voice(i: i64, _: usize) -> f32 {
    if (2 * SR..3 * SR).contains(&i) { 0.5 } else { 0.0 }
}

/// A second voice that speaks from 5 s to 6 s of its clip.
fn late_voice(i: i64, _: usize) -> f32 {
    if (5 * SR..6 * SR).contains(&i) { 0.5 } else { 0.0 }
}

/// Sample index of a time in seconds.
fn at(seconds: f64) -> usize {
    (seconds * SR as f64).round() as usize
}

/// How far `x` is under `full`, in dB.
fn down_db(full: f32, x: f32) -> f32 {
    20.0 * (full / x).log10()
}

/// Ids of its own for the rig's tracks and clips. The mixer keeps graph state in one cache per process, found by
/// track ids, and every rig starts with the same ids: without this one test could go on with another's ducker.
fn own_ids(r: &mut Rig, base: u64) {
    let mut next = base;
    r.p.sequence_mut(r.seq).unwrap().reassign_ids(&mut || {
        next += 1;
        next
    });
}

fn ducking(listen: &[filmcraft_project::TrackId]) -> filmcraft_project::EffectInstance {
    let mut e = filmcraft_project::find_effect("ducking").unwrap().instance();
    filmcraft_project::mixer::set_ducking_listen(&mut e, listen);
    e
}

/// Track 0 = the voice with its fader at −∞, track 1 = steady music (0.5) with Ducking that listens to
/// track 0. Only the music is heard, so the mix is the music's gain curve times 0.5.
fn duck_rig(base: u64) -> Rig {
    let mut r = Rig::new(&[voice, dc]);
    own_ids(&mut r, base);
    r.track(0).volume_db = -96.0;
    let voice_id = r.track(0).id;
    r.track(1).effects.push(ducking(&[voice_id]));
    r
}

fn duck_param(r: &mut Rig, id: &str, v: ParamValue) {
    r.track(1).effects.iter_mut().find(|e| e.effect == "ducking").unwrap().params.insert(id.into(), filmcraft_project::Param::new(v));
}

/// The left channel of the first `seconds` of the mix.
fn left(r: &Rig, seconds: f64) -> Vec<f32> {
    let [l, _] = r.mix(0, at(seconds));
    l
}

/// The level of the steady music at full level: 0.5 through the mixer's centre balance, which is a hair under 1.
fn full_level() -> f32 {
    Rig::new(&[dc]).mix(0, 64)[0][10]
}

#[test]
fn ducking_lowers_the_music_under_the_voice_by_about_the_amount() {
    let full = full_level();
    // defaults: 12 dB, attack 100 ms, hold 800 ms, release 500 ms; the voice speaks 2 s … 3 s
    for (base, amount) in [(1_000_000, 12.0f32), (1_010_000, 20.0)] {
        let mut r = duck_rig(base);
        duck_param(&mut r, "amount", ParamValue::Float(amount as f64));
        let l = left(&r, 5.0);
        assert_eq!(l[at(1.0)], full, "full level in the gap before the voice");
        let under = l[at(2.5)];
        assert!((down_db(full, under) - amount).abs() <= 0.5, "{} dB down under the voice, set {amount}", down_db(full, under));
        // it starts to fall one attack before the first word and is fully down when it starts
        let attack = at(0.1);
        assert_eq!(l[at(2.0)], under, "fully down at the first voice sample");
        assert!(l[at(2.0) - 1] > under, "and not before it");
        assert_eq!(l[at(2.0) - attack], full, "still full one attack before");
        assert!(l[at(2.0) - attack / 2] < full && l[at(2.0) - attack / 2] > under, "on its way down in between");
        // the voice stops at 3 s: down through the hold, back up after the release
        assert_eq!(l[at(3.7)], under, "still down inside the hold");
        assert!(l[at(4.0)] > under && l[at(4.0)] < full, "rising in the release");
        assert_eq!(l[at(4.5)], full, "back at full level");
    }
    // it hears the voice after the clip's own Volume: a voice clip turned down under the threshold does not duck,
    // while the voice fader (at −∞ in all of these) changes nothing
    let mut r = duck_rig(1_020_000);
    assert!(left(&r, 3.0)[at(2.5)] < 0.6 * full, "ducked with the clip at its own level");
    let mut r2 = duck_rig(1_030_000);
    r2.track(0).items[0].effect_mut("volume").unwrap().param_mut("level").unwrap().value = ParamValue::Float(-60.0);
    assert_eq!(left(&r2, 3.0)[at(2.5)], full, "a voice clip at −66 dB is under the −40 dB threshold");
    r.track(0).volume_db = 0.0;
    let loud = left(&r, 3.0)[at(2.5)];
    assert!(loud > full, "the voice is heard now ({loud})");
    assert!(close(loud - full, left(&duck_rig(1_040_000), 3.0)[at(2.5)], 1e-6), "and the music under it is as low as with the voice fader down");
}

#[test]
fn ducking_follows_the_voice_clip_when_it_moves() {
    let full = full_level();
    let mut r = duck_rig(1_100_000);
    let before = left(&r, 6.0);
    assert!(before[at(2.5)] < 0.6 * full, "the dip is under the voice");
    assert_eq!(before[at(4.6)], full);
    // move the voice clip 2 s later: nothing else is touched
    r.track(0).items[0].start = Tick(2 * TICKS_PER_SECOND);
    let after = left(&r, 6.0);
    assert_eq!(after[at(4.5)], before[at(2.5)], "the dip went with the clip");
    assert_eq!(after[at(2.5)], full, "and the old place is at full level");
    // muting the clip (disabled) and deleting it take the dip away
    r.track(0).items[0].enabled = false;
    assert_eq!(left(&r, 6.0)[at(4.5)], full);
    r.track(0).items.clear();
    assert_eq!(left(&r, 6.0)[at(4.5)], full);
}

#[test]
fn ducking_is_the_same_in_big_batches_small_blocks_and_after_a_jump() {
    let full = full_level();
    let r = duck_rig(1_200_000);
    let (start, n) = (at(1.5) as i64, at(3.5));
    let export = r.mix_cut(start, n, &[8_000], None);
    assert!(export[0].iter().any(|&s| s < 0.6 * full) && export[0].contains(&full), "the part holds the dip and full level");
    let live = LiveMix::new();
    let playback = r.mix_cut(start, n, &[512, 480, 1024], Some(&live));
    assert_eq!(export, playback, "export batches and playback blocks");
    // a start from nowhere: inside the voice, inside the hold (the pre-roll starts after the first word), in the release
    for jump in [2.4, 3.7, 4.0] {
        let k = at(jump) - start as usize;
        let fresh = r.mix(at(jump) as i64, 4_800);
        assert!(fresh[0][0] < full, "ducked right at the jump to {jump} s");
        assert_eq!(fresh[0][..], export[0][k..k + 4_800], "jump to {jump} s");
    }
}

#[test]
fn ducking_adds_no_delay() {
    let full = full_level();
    // the first output sample at which the music is fully down
    fn fully_down_at(l: &[f32], full: f32) -> usize {
        let low = l[at(2.5)];
        assert!(low < 0.6 * full, "the dip is there");
        l.iter().position(|&s| s <= low * 1.00001).unwrap()
    }
    let mut r = duck_rig(1_300_000);
    let lat = |r: &Rig| graph_latency(r.p.sequence(r.seq).unwrap());
    let with = lat(&r);
    let alone = fully_down_at(&left(&r, 3.0), full);
    assert_eq!(alone, at(2.0), "fully down on the first voice sample");
    let duck = r.track(1).effects.remove(0);
    assert_eq!(with, lat(&r), "the same latency with and without Ducking");
    // an effect with latency before it in the chain: the dip stays on the same sample
    let mut lim = filmcraft_project::find_effect("hard_limiter").unwrap().instance();
    lim.param_mut("max").unwrap().value = ParamValue::Float(0.0);
    r.track(1).effects.push(lim);
    let limiter_only = lat(&r);
    assert!(limiter_only > 0, "the limiter has look-ahead");
    r.track(1).effects.push(duck.clone());
    assert_eq!(lat(&r), limiter_only);
    assert_eq!(fully_down_at(&left(&r, 3.0), full), alone, "after a limiter in the slot before");
    // the same when Ducking sits after the fader and the limiter before it
    r.track(1).effects[1].post_fader = true;
    assert_eq!(fully_down_at(&left(&r, 3.0), full), alone, "post-fader, after a pre-fader limiter");
}

#[test]
fn ducking_has_no_jump_at_the_edges() {
    let full = full_level();
    let l = left(&duck_rig(1_400_000), 5.0);
    let low = l.iter().copied().fold(full, f32::min);
    let drop = full - low;
    assert!(drop > 0.5 * full, "the dip is there ({drop})");
    assert_eq!(l[at(4.9)], full, "and a whole down-and-up is in the part");
    let step = l.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
    assert!(step < drop / 20.0, "largest step {step} of a drop of {drop}");
}

#[test]
fn bypassed_ducking_changes_nothing() {
    let full = full_level();
    let mut r = duck_rig(1_500_000);
    assert!(left(&r, 3.0)[at(2.5)] < 0.6 * full, "on: ducked");
    let mut plain = Rig::new(&[voice, noise]);
    own_ids(&mut plain, 1_510_000);
    let mut bypassed = Rig::new(&[voice, noise]);
    own_ids(&mut bypassed, 1_520_000);
    let voice_id = bypassed.track(0).id;
    let mut off = ducking(&[voice_id]);
    off.enabled = false;
    bypassed.track(1).effects.push(off);
    let want = plain.mix(0, at(3.0));
    assert!(want[0].iter().any(|&s| s != 0.0));
    assert_eq!(bypassed.mix(0, at(3.0)), want, "off: bit for bit as if it was never there");
    // turned off on the rig that ducked: full level again
    r.track(1).effects[0].enabled = false;
    assert_eq!(left(&r, 3.0)[at(2.5)], full);
}

/// The voice of [`voice`] on the right channel only.
fn right_voice(i: i64, c: usize) -> f32 {
    if c == 1 { voice(i, c) } else { 0.0 }
}

/// The voice of [`voice`] with its two channels in antiphase: nothing is left of it once they are folded to one.
fn antiphase_voice(i: i64, c: usize) -> f32 {
    if c == 1 { -voice(i, c) } else { voice(i, c) }
}

/// What the voice track's input map, or its mono fold, leaves out is not heard, so it does not turn the music down,
/// also in a render that comes to where one stopped before the map was changed.
#[test]
fn ducking_hears_only_what_the_voice_track_takes_of_its_clips() {
    let full = full_level();
    let second = SR as usize;
    let mut r = Rig::new(&[right_voice, dc]);
    own_ids(&mut r, 2_400_000);
    r.track(0).volume_db = -96.0;
    let voice_id = r.track(0).id;
    r.track(1).effects.push(ducking(&[voice_id]));
    let before = r.mix_cut(0, 3 * second, &[second], None);
    assert!(before[0][at(2.5)] < 0.6 * full, "control: the right channel is heard and ducks");
    r.track(0).mixer.input_map = filmcraft_project::InputMap::Left;
    let after = r.mix_cut(3 * SR, second, &[second], None);
    assert!(after[0].iter().all(|&s| s == full), "a render from 3 s does not keep the dip");
    assert!(left(&r, 3.0).iter().all(|&s| s == full), "input Left takes the silent side: full level");

    let mut r = Rig::new(&[antiphase_voice, dc]);
    own_ids(&mut r, 2_450_000);
    r.track(0).volume_db = -96.0;
    let voice_id = r.track(0).id;
    r.track(1).effects.push(ducking(&[voice_id]));
    assert!(left(&r, 3.0)[at(2.5)] < 0.6 * full, "control: heard on a stereo track");
    r.track(0).channels = filmcraft_project::AudioChannels::Mono;
    assert!(left(&r, 3.0).iter().all(|&s| s == full), "a mono track folds it to silence: full level");
}

#[test]
fn ducking_ignores_a_muted_track_a_missing_track_and_itself() {
    let full = full_level();
    let mut r = duck_rig(1_600_000);
    let (voice_id, music_id) = (r.track(0).id, r.track(1).id);
    let missing = filmcraft_project::TrackId(1_699_999);
    let low = left(&r, 3.0)[at(2.5)];
    assert!(low < 0.6 * full, "ducked while the voice track is listened to");
    // a missing track and the music itself in the list do not hide the voice, and do nothing alone
    r.track(1).effects[0] = ducking(&[missing, music_id, voice_id]);
    assert_eq!(left(&r, 3.0)[at(2.5)], low, "the voice still counts next to a missing track and itself");
    r.track(1).effects[0] = ducking(&[missing, music_id]);
    assert!(left(&r, 3.0).iter().all(|&s| s == full), "a missing track and itself: nothing to listen to, full level");
    r.track(1).effects[0] = ducking(&[]);
    assert!(left(&r, 3.0).iter().all(|&s| s == full), "an empty list: full level");
    // Mute on the voice track: not listened to. Solo on the music (which silences the voice) changes nothing.
    r.track(1).effects[0] = ducking(&[voice_id]);
    r.track(0).muted = true;
    assert!(left(&r, 3.0).iter().all(|&s| s == full), "a muted voice track does not duck");
    r.track(0).muted = false;
    r.track(1).solo = true;
    assert_eq!(left(&r, 3.0)[at(2.5)], low, "solo on the music keeps the dips");
}

/// A Ducking goes on hearing its tracks while its own strip is muted: unmuted after the voice has ended the music is
/// at full level, and unmuted in the middle of a phrase it is down at once. Both as a mix that was never muted.
#[test]
fn a_ducker_keeps_listening_while_its_strip_is_muted() {
    let full = full_level();
    let never_muted = left(&duck_rig(1_650_000), 7.0);
    // muted while the voice speaks (2 s to 3 s), back on long after it
    let mut r = duck_rig(1_660_000);
    assert!(r.mix(0, at(2.5))[0][at(2.4)] < 0.6 * full, "the premise: ducked under the voice");
    r.track(1).muted = true;
    assert!(r.mix(at(2.5) as i64, at(3.5))[0].iter().all(|&s| s == 0.0), "the premise: the muted music is not heard");
    r.track(1).muted = false;
    let back = r.mix(at(6.0) as i64, at(1.0));
    assert_eq!(back[0][0], full, "full level right when it is back on");
    assert_eq!(back[0][..], never_muted[at(6.0)..], "and from there on as if it was never muted");
    // muted before the voice, back on in the middle of it
    let mut r = duck_rig(1_670_000);
    r.track(1).muted = true;
    r.mix(0, at(2.5));
    r.track(1).muted = false;
    let back = r.mix(at(2.5) as i64, at(1.0));
    assert!(back[0][0] < 0.6 * full, "down right when it is back on, in the middle of the phrase");
    assert_eq!(back[0][..], never_muted[at(2.5)..at(3.5)], "and from there on as if it was never muted");
}

/// With the voice muted too, the Ducking listens to nothing, which is silence, so it still lets go while its strip is
/// muted: the music comes back at full level, not with the dip it had when it was muted.
#[test]
fn a_ducker_lets_go_while_its_strip_and_its_voice_are_both_muted() {
    let full = full_level();
    let mut r = duck_rig(1_680_000);
    // as playback, which keeps one state through the edits
    let live = LiveMix::new();
    let play = |r: &Rig, start: f64, seconds: f64| r.mix_cut(at(start) as i64, at(seconds), &[at(seconds)], Some(&live));
    assert!(play(&r, 0.0, 2.5)[0][at(2.4)] < 0.6 * full, "the premise: ducked under the voice");
    // both muted in the middle of the phrase, for 7 s of requests that follow on from each other
    r.track(0).muted = true;
    r.track(1).muted = true;
    assert!(play(&r, 2.5, 3.5)[0].iter().all(|&s| s == 0.0), "the premise: the muted music is not heard");
    play(&r, 6.0, 3.5);
    // only the music back on, 6.5 s after the voice was last heard: long past hold and release. Up to the end of the
    // rig's 10 s clip, which is as long as a stale dip would take to let go (Release, 500 ms).
    r.track(1).muted = false;
    let back = play(&r, 9.5, 0.5);
    assert_eq!(back[0][0], full, "full level right when it is back on");
    assert!(back[0].iter().all(|&s| s == full), "and no dip lets go after it");
}

/// The voice track's Mute automation, when the track reads it, decides when the voice is heard and so when it ducks:
/// Mute keyed on over the phrase keeps the music up (as the static Mute does), Mute keyed off ducks it even with the
/// track's Mute switch on.
#[test]
fn ducking_follows_the_mute_automation_of_the_voice_track() {
    let full = full_level();
    let low = left(&duck_rig(1_750_000), 3.0)[at(2.5)];
    assert!(low < 0.6 * full, "the premise: ducked under the voice");
    for (base, switch, keyed, ducks) in [(1_760_000, false, 1.0, false), (1_770_000, true, 0.0, true)] {
        let mut r = duck_rig(base);
        let t = r.track(0);
        t.muted = switch;
        t.mixer.mode = AutomationMode::Read;
        t.lane_mut(LANE_MUTE).unwrap().keyframes = vec![kf(0, keyed), kf(at(4.0) as i64, keyed)];
        let under = left(&r, 3.0)[at(2.5)];
        if ducks {
            assert_eq!(under, low, "Mute keyed off: the voice is heard, so it ducks");
        } else {
            assert_eq!(under, full, "Mute keyed on: the voice is not heard, so it does not duck");
        }
    }
}

#[test]
fn two_voice_tracks_both_duck() {
    let full = full_level();
    let mut r = Rig::new(&[voice, late_voice, dc]);
    own_ids(&mut r, 1_700_000);
    r.track(0).volume_db = -96.0;
    r.track(1).volume_db = -96.0;
    let (a, b) = (r.track(0).id, r.track(1).id);
    r.track(2).effects.push(ducking(&[a]));
    let one = left(&r, 6.0);
    assert!(one[at(2.5)] < 0.6 * full && one[at(5.5)] == full, "only the first voice is listened to");
    r.track(2).effects[0] = ducking(&[a, b]);
    let both = left(&r, 6.0);
    assert_eq!(both[at(2.5)], one[at(2.5)], "down under the first voice");
    assert_eq!(both[at(5.5)], one[at(2.5)], "and as far down under the second");
    assert_eq!(both[at(4.6)], full, "full level in the gap between them");
}

#[test]
fn ducking_works_on_a_submix_and_on_the_mix() {
    let full = full_level();
    // the music goes through a submix that ducks
    let mut r = Rig::new(&[voice, dc]);
    own_ids(&mut r, 1_800_000);
    r.track(0).volume_db = -96.0;
    let voice_id = r.track(0).id;
    let bus = filmcraft_project::TrackId(1_899_999);
    r.p.sequence_mut(r.seq).unwrap().submix_tracks.push(filmcraft_project::Track::new(bus, TrackKind::Audio, "Music".into()));
    r.track(1).mixer.output = Some(bus);
    r.submix(bus).effects.push(ducking(&[voice_id]));
    let l = left(&r, 5.0);
    let want = left(&duck_rig(1_810_000), 5.0);
    assert!(want[at(2.5)] < 0.6 * full);
    // (the balance stages sit in another order on these paths, so the last digit can differ)
    let same = |l: &[f32]| l.len() == want.len() && l.iter().zip(&want).all(|(a, b)| close(*a, *b, 1e-6));
    assert!(same(&l), "on a submix: the same curve as on the track");
    // on the Mix it lowers everything
    r.submix(bus).effects.clear();
    assert!(left(&r, 3.0)[at(2.5)] > 0.9 * full, "nothing ducks in between");
    r.p.sequence_mut(r.seq).unwrap().master_effects.push(ducking(&[voice_id]));
    assert!(same(&left(&r, 5.0)), "on the Mix");
}

#[test]
fn wild_stored_values_play_like_the_clamped_ones() {
    let full = full_level();
    use filmcraft_project::TrackId;
    use filmcraft_project::mixer::ducking_listen;
    let mut base = 1_900_000;
    let mut rig = |edit: &dyn Fn(&mut Rig)| {
        base += 10_000;
        // the same ids in the wild rig and its twin would share graph state; each gets its own
        let mut r = duck_rig(base);
        edit(&mut r);
        let l = left(&r, 5.0);
        assert!(l.iter().all(|s| s.is_finite()));
        l
    };
    let float = |id: &'static str, v: f64| move |r: &mut Rig| duck_param(r, id, ParamValue::Float(v));
    let plain = rig(&|_| {});
    assert!(plain[at(2.5)] < 0.6 * full, "the plain rig ducks");
    // times and levels out of range play like the range's end
    for (id, wild, clamped) in
        [("attack", 1e12, 200.0), ("attack", -3.0, 10.0), ("hold", -5.0, 0.0), ("hold", 1e300, 1500.0), ("release", 0.0, 50.0), ("amount", 1e9, 48.0)]
    {
        let (a, b) = (rig(&float(id, wild)), rig(&float(id, clamped)));
        assert!(a == b, "{id} {wild} plays like {clamped}");
        assert!(a != plain, "{id} {clamped} is not the default, so the value was read");
    }
    // not a number, or text where a number should be: the default
    for id in ["amount", "threshold", "attack", "hold", "release"] {
        assert!(rig(&float(id, f64::NAN)) == plain, "{id} NaN plays like the default");
        assert!(rig(&|r| duck_param(r, id, ParamValue::Text("loud".into()))) == plain, "{id} as text plays like the default");
    }
    // a number where the list should be: nothing to listen to
    let silent = rig(&|r| duck_param(r, "listen", ParamValue::Float(12.0)));
    assert!(silent.iter().all(|&s| s == full));
    // a very long list: only the first 16 ids are read
    let many = |voice_at: usize| {
        move |r: &mut Rig| {
            let voice = r.track(0).id;
            let ids: Vec<String> = (0..500).map(|k| if k == voice_at { voice.0.to_string() } else { (5_000_000 + k).to_string() }).collect();
            let text = ids.join(",");
            assert!(text.len() > 3_000);
            duck_param(r, "listen", ParamValue::Text(text));
        }
    };
    assert!(rig(&many(15)) == plain, "the voice as the 16th id is listened to");
    assert!(rig(&many(16)).iter().all(|&s| s == full), "as the 17th it is not");
    // and what the reader makes of odd text
    let read = |text: &str| {
        let mut e = ducking(&[]);
        e.params.insert("listen".into(), filmcraft_project::Param::new(ParamValue::Text(text.into())));
        ducking_listen(&e)
    };
    assert_eq!(read("12,15"), vec![TrackId(12), TrackId(15)]);
    assert_eq!(read("12,,x,-3,1.5,12, 7 ,99999999999999999999999,15"), vec![TrackId(12), TrackId(15)], "only whole numbers, no doubles");
    let long = format!("{}7", "1,".repeat(167)); // 335 characters, then an id cut in two by the limit
    assert_eq!(read(&format!("{long}77")), vec![TrackId(1)], "an id cut by the 335 character limit is dropped, not read as a shorter one");
    assert_eq!(read(&"é".repeat(400)), Vec::<TrackId>::new(), "text of many bytes per character is cut safely");
}

/// Threshold sets which key is loud: at 0 dB a voice at −6 dB does not duck, and a voice at −50 dB ducks only when the
/// threshold is under it.
#[test]
fn the_threshold_decides_which_voice_ducks() {
    let full = full_level();
    let under = |base: u64, threshold: f64, clip_db: f64| {
        let mut r = duck_rig(base);
        duck_param(&mut r, "threshold", ParamValue::Float(threshold));
        r.track(0).items[0].effect_mut("volume").unwrap().param_mut("level").unwrap().value = ParamValue::Float(clip_db);
        left(&r, 3.0)[at(2.5)]
    };
    let low = under(3_000_000, -40.0, 0.0);
    assert!(low < 0.6 * full, "the premise: a voice at −6 dB is over −40 dB");
    assert_eq!(under(3_010_000, 0.0, 0.0), full, "a voice at −6 dB is under 0 dB");
    assert_eq!(under(3_020_000, -40.0, -44.0), full, "a voice at −50 dB is under −40 dB");
    assert_eq!(under(3_030_000, -60.0, -44.0), low, "and over −60 dB");
}

/// A Ducking on a submix goes on hearing its tracks while the submix is muted, as one on a track does.
#[test]
fn a_ducker_keeps_listening_while_its_submix_is_muted() {
    let full = full_level();
    let rig = |base: u64| {
        let mut r = Rig::new(&[voice, dc]);
        own_ids(&mut r, base);
        r.track(0).volume_db = -96.0;
        let voice_id = r.track(0).id;
        let bus = filmcraft_project::TrackId(base + 9_999);
        r.p.sequence_mut(r.seq).unwrap().submix_tracks.push(filmcraft_project::Track::new(bus, TrackKind::Audio, "Music".into()));
        r.track(1).mixer.output = Some(bus);
        r.submix(bus).effects.push(ducking(&[voice_id]));
        (r, bus)
    };
    let never_muted = left(&rig(3_100_000).0, 7.0);
    // muted while the voice speaks (2 s to 3 s), back on long after it
    let (mut r, bus) = rig(3_110_000);
    assert!(r.mix(0, at(2.5))[0][at(2.4)] < 0.6 * full, "the premise: ducked under the voice");
    r.submix(bus).muted = true;
    assert!(r.mix(at(2.5) as i64, at(3.5))[0].iter().all(|&s| s == 0.0), "the premise: the muted submix is not heard");
    r.submix(bus).muted = false;
    assert_eq!(r.mix(at(6.0) as i64, at(1.0))[0][..], never_muted[at(6.0)..], "back on after the voice: as if it was never muted");
    // muted before the voice, back on in the middle of it
    let (mut r, bus) = rig(3_120_000);
    r.submix(bus).muted = true;
    r.mix(0, at(2.5));
    r.submix(bus).muted = false;
    let back = r.mix(at(2.5) as i64, at(1.0));
    assert!(back[0][0] < 0.6 * full, "down right when it is back on, in the middle of the phrase");
    assert_eq!(back[0][..], never_muted[at(2.5)..at(3.5)], "and from there on as if it was never muted");
}

/// Mute keyed on until the middle of the phrase: the voice is first heard there, so the music starts to fall one Attack
/// before that moment and is fully down at it.
#[test]
fn ducking_hears_the_voice_from_the_moment_its_mute_automation_opens() {
    let full = full_level();
    let low = left(&duck_rig(3_200_000), 3.0)[at(2.5)];
    let mut r = duck_rig(3_210_000);
    let t = r.track(0);
    t.mixer.mode = AutomationMode::Read;
    t.lane_mut(LANE_MUTE).unwrap().keyframes = vec![kf(0, 1.0), kf(at(2.5) as i64, 0.0)];
    let l = left(&r, 3.0);
    assert!(l[..=at(2.4)].iter().all(|&s| s == full), "full level up to one Attack (100 ms) before the voice opens");
    assert!(l[at(2.45)] < full && l[at(2.45)] > low, "on its way down in between");
    assert!(l[at(2.5) - 1] > low, "not fully down before the voice opens");
    assert_eq!(l[at(2.5)], low, "fully down when it opens");
}

/// Two music tracks that duck on one voice each get the curve they have when they duck alone, with different Attacks
/// (each reads the voice at its own look-ahead) and with equal ones (they share one read).
#[test]
fn two_duckings_on_one_voice_do_not_disturb_each_other() {
    let mut base = 3_300_000;
    let mut curve = |attacks: [Option<f64>; 2], heard: usize| {
        base += 10_000;
        let mut r = Rig::new(&[voice, dc, dc]);
        own_ids(&mut r, base);
        r.track(0).volume_db = -96.0;
        let voice_id = r.track(0).id;
        for (k, attack) in attacks.into_iter().enumerate() {
            if let Some(attack) = attack {
                let mut e = ducking(&[voice_id]);
                e.param_mut("attack").unwrap().value = ParamValue::Float(attack);
                r.track(k + 1).effects.push(e);
            }
            if k != heard {
                r.track(k + 1).volume_db = -96.0;
            }
        }
        left(&r, 5.0)
    };
    let (short, long) = (curve([Some(10.0), None], 0), curve([Some(200.0), None], 0));
    assert!(short != long, "the premise: the Attack changes the curve");
    for (attacks, alone) in [([10.0, 200.0], [&short, &long]), ([200.0, 10.0], [&long, &short]), ([200.0, 200.0], [&long, &long])] {
        for (heard, alone) in alone.into_iter().enumerate() {
            assert!(curve(attacks.map(Some), heard) == *alone, "Attacks {attacks:?}: track {heard} plays as it does alone");
        }
    }
}

/// Noise that counts the long reads: a chain or graph that goes on reads one block, a fresh one reads its pre-roll too.
struct CountsLongReads {
    info: MediaInfo,
    long: std::sync::atomic::AtomicUsize,
}

impl MediaSource for CountsLongReads {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        Err(MediaError::NoStream("video"))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        if frames > 10_000 {
            self.long.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(AudioBuffer { sample_rate, channels: (0..2).map(|c| (0..frames as i64).map(|i| noise(start + i, c)).collect()).collect() })
    }
}

/// Two Duckings read a voice clip beside its own output, for playback and for the meters: six streams of one clip with
/// different Attacks, four with equal ones, which share one read. Each goes on with its own saved effect state from
/// block to block; none is built again with its whole pre-roll. The same for a voice that is a nested sequence with a
/// track effect.
#[test]
fn ducking_reads_go_on_with_their_saved_effect_state() {
    for (base, nested, attacks, streams) in
        [(3_500_000, false, [100.0, 50.0], 6), (3_550_000, true, [100.0, 50.0], 6), (3_850_000, false, [100.0, 100.0], 4), (3_900_000, true, [100.0, 100.0], 4)]
    {
        let mut r = Rig::new(&[noise, dc, dc]);
        let clip = r.track(0).items[0].clone();
        let counter = Arc::new(CountsLongReads { info: r.map.0[&clip.item].info().clone(), long: Default::default() });
        r.map.0.insert(clip.item, counter.clone());
        let denoise = filmcraft_project::find_effect("denoise").unwrap().instance();
        if nested {
            let nest = r.p.new_sequence("nest", SequenceSettings::default(), 0, 1, None);
            let mut next = base + 20_000;
            let q = r.p.sequence_mut(nest).unwrap();
            q.audio_tracks[0].items.push(clip.clone());
            q.audio_tracks[0].effects.push(denoise);
            q.reassign_ids(&mut || {
                next += 1;
                next
            });
            r.track(0).items[0].item = nest;
        } else {
            r.track(0).items[0].effects.push(denoise);
        }
        own_ids(&mut r, base);
        let voice_id = r.track(0).id;
        for (k, attack) in [(1, attacks[0]), (2, attacks[1])] {
            let mut e = ducking(&[voice_id]);
            e.param_mut("attack").unwrap().value = ParamValue::Float(attack);
            r.track(k).effects.push(e);
        }
        const BLOCK: i64 = 480;
        let mut block = 0;
        // the number of chains built again in `n` blocks of both consumers, which play at different places
        let mut built = |n: i64| {
            let before = counter.long.load(std::sync::atomic::Ordering::Relaxed);
            for _ in 0..n {
                for start in [at(1.0) as i64, at(5.0) as i64] {
                    r.mix(start + block * BLOCK, BLOCK as usize);
                }
                block += 1;
            }
            counter.long.load(std::sync::atomic::Ordering::Relaxed) - before
        };
        assert!(built(3) >= streams, "the premise: each stream is built once with its pre-roll (nested {nested}, Attacks {attacks:?})");
        // other tests of this process share the caches and can empty them at any moment, so one quiet run is enough
        let runs: Vec<usize> = (0..6).map(|_| built(5)).collect();
        assert!(runs.contains(&0), "built again in every run of 5 blocks: {runs:?} (nested {nested}, Attacks {attacks:?})");
    }
}

/// A start from nowhere in a short Release, with an effect with latency on the Mix: as far down as the mix that
/// plays through.
#[test]
fn a_jump_into_a_short_release_with_latency_after_it_is_right() {
    let full = full_level();
    let mut r = duck_rig(3_600_000);
    duck_param(&mut r, "attack", ParamValue::Float(10.0));
    duck_param(&mut r, "release", ParamValue::Float(50.0));
    r.p.sequence_mut(r.seq).unwrap().master_effects.push(filmcraft_project::find_effect("fft_filter").unwrap().instance());
    assert!(graph_latency(r.p.sequence(r.seq).unwrap()) > at(0.02), "the premise: more latency than the pre-roll has to spare");
    let through = r.mix_cut(0, at(4.5), &[8_000], None);
    assert!(through[0][at(3.848)] < 0.8 * full, "the premise: still in the release (the voice ended at 3 s, Hold 800 ms)");
    for jump in [3.81, 3.83, 3.848, 3.86] {
        let fresh = r.mix(at(jump) as i64, 4_800);
        for (k, (a, b)) in fresh[0].iter().zip(&through[0][at(jump)..]).enumerate() {
            assert!(close(*a, *b, 1e-3), "jump to {jump} s, sample {k}: {a}, playing through {b}");
        }
    }
}

/// Ducking's numbers take no automation: keyframes in a file change nothing, the plain values play.
#[test]
fn stored_keyframes_on_ducking_settings_are_not_played() {
    let want = left(&duck_rig(3_700_000), 5.0);
    for (base, id, keyed) in
        [(3_710_000, "amount", 0.0), (3_720_000, "threshold", 0.0), (3_730_000, "attack", 200.0), (3_740_000, "hold", 0.0), (3_750_000, "release", 50.0)]
    {
        let mut r = duck_rig(base);
        r.track(1).mixer.mode = AutomationMode::Read;
        r.track(1).effects[0].param_mut(id).unwrap().keyframes = vec![kf(0, keyed), kf(at(4.0) as i64, keyed)];
        assert!(left(&r, 5.0) == want, "{id}: the plain value plays");
    }
}

/// Put the clip of audio track `k` into a nested sequence of its own, which takes its place.
fn nest_clip(r: &mut Rig, k: usize, base: u64) -> ItemId {
    let clip = r.track(k).items[0].clone();
    let nest = r.p.new_sequence("nest", SequenceSettings::default(), 0, 1, None);
    let mut next = base;
    let q = r.p.sequence_mut(nest).unwrap();
    q.audio_tracks[0].items.push(clip);
    q.reassign_ids(&mut || {
        next += 1;
        next
    });
    r.track(k).items[0].item = nest;
    nest
}

/// A render that stopped under the voice leaves a ducker state that is fully down. After an edit that takes the dip
/// away, a render that comes to the same sample, or starts there, plays the music at full level.
#[test]
fn a_render_after_an_edit_does_not_get_the_dip_of_the_render_before() {
    let full = full_level();
    let second = SR as usize;
    let edits: [(&str, bool, fn(&mut Rig, ItemId)); 4] = [
        ("the voice clip deleted", false, |r, _| r.track(0).items.clear()),
        ("the clip in the nested voice deleted", true, |r, nest| r.p.sequence_mut(nest).unwrap().audio_tracks[0].items.clear()),
        ("the Threshold over the voice", false, |r, _| duck_param(r, "threshold", ParamValue::Float(0.0))),
        ("nothing listened to", false, |r, _| duck_param(r, "listen", ParamValue::Text(String::new()))),
    ];
    let mut base = 3_950_000;
    for (what, nested, edit) in edits {
        for start in [0, 3] {
            base += 10_000;
            let mut r = duck_rig(base);
            let nest = if nested { nest_clip(&mut r, 0, base + 5_000) } else { r.seq };
            let before = r.mix_cut(0, 3 * second, &[second], None);
            assert!(before[0][at(2.5)] < 0.6 * full, "the premise: ducked under the voice");
            edit(&mut r, nest);
            let after = r.mix_cut(start * SR, (5 - start as usize) * second, &[second], None);
            let wrong = after[0].iter().position(|&s| s != full);
            assert_eq!(wrong, None, "{what}, rendered again from {start} s: full level all the way");
        }
    }
}

/// An edit during playback does not jump: the ducker goes on from the level it has, also in a nested sequence. That
/// state is playback's own: a render that starts at the same sample does not take it.
#[test]
fn an_edit_during_playback_glides_and_a_render_does_not_take_its_state() {
    let full = full_level();
    for (base, nested) in [(4_050_000, false), (4_070_000, true)] {
        let mut r = duck_rig(base);
        let inner = r.seq;
        if nested {
            let outer = r.p.new_sequence("outer", SequenceSettings::default(), 0, 1, None);
            let ti =
                r.p.make_track_item(inner, TrackKind::Audio, Tick::ZERO, TimeRange::new(Tick::ZERO, Tick(10 * TICKS_PER_SECOND)), FrameRate::FPS_24).unwrap();
            r.p.sequence_mut(outer).unwrap().audio_tracks[0].items.push(ti);
            r.seq = outer;
            own_ids(&mut r, base + 10_000);
        }
        let live = LiveMix::new();
        let before = r.mix_cut(0, at(2.5), &[4_800], Some(&live));
        let low = before[0][at(2.5) - 1];
        assert!(low < 0.6 * full, "the premise: ducked under the voice (nested {nested})");
        r.p.sequence_mut(inner).unwrap().audio_tracks[0].items.clear();
        let after = r.mix_cut(at(2.5) as i64, 4_800, &[4_800], Some(&live));
        assert_eq!(after[0][0], low, "no jump at the edit (nested {nested})");
        let render = r.mix(at(2.5) as i64 + 4_800, 4_800);
        assert!(render[0].iter().all(|&s| close(s, full, 1e-3)), "a render there has no dip (nested {nested})");
    }
}

/// Two saved states of a clip's effects wait at one sample, from before and after an edit: the newest goes on.
#[test]
fn a_clip_effect_goes_on_from_the_newest_state() {
    let rig = |base: u64| {
        let mut r = Rig::new(&[noise]);
        own_ids(&mut r, base);
        r.track(0).items[0].effects.push(filmcraft_project::find_effect("delay").unwrap().instance());
        r
    };
    let trim = |r: &mut Rig| r.track(0).items[0].source_in = Tick(5 * TICKS_PER_SECOND);
    let second = SR as usize;
    let mut edited = rig(4_100_000);
    let before = edited.mix(0, second);
    trim(&mut edited);
    let mut never = rig(4_110_000);
    trim(&mut never);
    let want = never.mix_cut(0, 2 * second, &[second], None);
    assert!(before[0][..] != want[0][..second], "the premise: the edit changes the sound");
    assert!(edited.mix_cut(0, 2 * second, &[second], None) == want, "the echo is the edited clip's");
}

/// Without a Ducking, plays from many places leave only a few saved states behind, for the clip and for the graph.
#[test]
fn a_mix_without_ducking_keeps_few_saved_states() {
    let mut r = Rig::new(&[noise]);
    own_ids(&mut r, 4_120_000);
    let echo = filmcraft_project::find_effect("delay").unwrap().instance();
    r.track(0).items[0].effects.push(echo.clone());
    r.track(0).effects.push(echo);
    for k in 0..10 {
        r.mix(k * 10_000, 480);
    }
    let clip = r.track(0).items[0].id;
    let (chains, graphs) = (crate::audio_fx::saved_chains(clip), mixer::saved_graphs(r.p.sequence(r.seq).unwrap()));
    assert!(chains <= 4 && graphs <= 4, "{chains} clip states, {graphs} graph states");
}
