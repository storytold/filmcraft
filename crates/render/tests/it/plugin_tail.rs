//! Hosted plug-ins in the renderer, against stand-ins: what is heard from a point must not depend
//! on where playback started (a tail, after a jump), nor on what was rendered before it (a playback
//! graph continued by an export).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use filmcraft_media::SharedSource;
use filmcraft_project::ItemId;
use filmcraft_project::plugin::{PluginDescriptor, PluginFormat};
use filmcraft_render::plugins::{PluginHost, PluginInstance, ScanReport};
use filmcraft_render::{SourceMap, SourceProvider, mixer};

#[path = "../support/mixer.rs"]
mod support;
use support::{Rig, SR};

const ECHO: usize = 48_000;
/// An echo needs this much history to be heard again at 2.0 s, and this plug-in reports as much.
const TAIL: usize = 2 * ECHO;
const LATENCY: usize = 4_800;

/// Repeats its input every second at 60 %, a block of latency behind.
struct Echo {
    lines: [VecDeque<f32>; 2],
    delayed: [VecDeque<f32>; 2],
}

impl Echo {
    fn new() -> Echo {
        let quiet = |n: usize| std::iter::repeat_n(0.0, n).collect::<VecDeque<f32>>();
        Echo { lines: [quiet(ECHO), quiet(ECHO)], delayed: [quiet(LATENCY), quiet(LATENCY)] }
    }
}

impl PluginInstance for Echo {
    fn set_param(&mut self, _: usize, _: f64) {}
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        for (ch, (line, delayed)) in channels.iter_mut().zip(self.lines.iter_mut().zip(self.delayed.iter_mut())) {
            for s in ch.iter_mut() {
                let y = *s + 0.6 * line.pop_front().unwrap_or(0.0);
                line.push_back(y);
                delayed.push_back(y);
                *s = delayed.pop_front().unwrap_or(0.0);
            }
        }
    }
    fn reset(&mut self) {
        *self = Echo::new();
    }
    fn latency(&self) -> usize {
        LATENCY
    }
    fn tail(&self) -> Option<usize> {
        Some(TAIL)
    }
}

/// Half as loud when started offline, so the two modes can be told apart.
struct Mode(f32);

impl PluginInstance for Mode {
    fn set_param(&mut self, _: usize, _: f64) {}
    fn process(&mut self, channels: &mut [&mut [f32]]) {
        channels.iter_mut().for_each(|c| c.iter_mut().for_each(|s| *s *= self.0));
    }
    fn reset(&mut self) {}
}

struct EchoHost;

impl PluginHost for EchoHost {
    fn formats(&self) -> Vec<PluginFormat> {
        vec![PluginFormat::Clap]
    }
    fn default_folders(&self) -> Vec<(PluginFormat, PathBuf)> {
        Vec::new()
    }
    fn scan(&self, _: &[(PluginFormat, PathBuf)]) -> ScanReport {
        ScanReport::default()
    }
    fn instantiate(&self, d: &PluginDescriptor, _: f32, _: usize, _: usize, offline: bool) -> Result<Box<dyn PluginInstance>, String> {
        Ok(if d.uid == "test.mode" { Box::new(Mode(if offline { 0.5 } else { 1.0 })) } else { Box::new(Echo::new()) })
    }
}

/// An effect of the stand-in `uid`, with both stand-ins scanned and their host installed.
fn stand_in(uid: &str) -> filmcraft_project::effect::EffectInstance {
    static SETUP: std::sync::Once = std::sync::Once::new();
    let descriptor = |uid: &str| PluginDescriptor {
        format: PluginFormat::Clap,
        uid: uid.into(),
        name: uid.into(),
        vendor: String::new(),
        version: String::new(),
        path: "/nonexistent/stand-in.clap".into(),
        params: Vec::new(),
        inputs: 2,
        outputs: 2,
        native_layout: String::new(),
    };
    SETUP.call_once(|| {
        filmcraft_project::plugin::set_scanned(vec![descriptor("test.echo"), descriptor("test.mode")]);
        filmcraft_render::plugins::install(Arc::new(EchoHost));
    });
    filmcraft_project::find_effect(&descriptor(uid).effect_id()).expect("scanned").instance()
}

/// A tenth of a second of sound at the start.
fn burst(i: i64, _: usize) -> f32 {
    if (0..SR / 10).contains(&i) { 0.5 } else { 0.0 }
}

#[test]
fn a_plugins_tail_is_there_when_playback_starts_inside_it() {
    let effect = stand_in("test.echo");
    for on_clip in [true, false] {
        let mut rig = Rig::new(&[burst]);
        if on_clip {
            rig.track(0).items[0].effects.push(effect.clone());
        } else {
            rig.track(0).effects.push(effect.clone());
        }
        // played from the start, the second repeat sounds at 2.0 s
        let through = rig.mix_cut(0, 3 * SR as usize, &[1024], None);
        let at = 2 * SR as usize + 100;
        assert!((through[0][at] - 0.18).abs() < 1e-3, "clip effect {on_clip}: {}", through[0][at]);
        let jumped = rig.mix(2 * SR, 1024);
        assert!((jumped[0][100] - through[0][at]).abs() < 1e-3, "clip effect {on_clip}: {} after a jump", jumped[0][100]);
    }
}

/// The sources of a render that is written out.
struct Offline<'a>(&'a SourceMap);

impl SourceProvider for Offline<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.0.source(item)
    }
    fn renders_offline(&self) -> bool {
        true
    }
}

fn steady(_: i64, _: usize) -> f32 {
    0.4
}

#[test]
fn an_export_does_not_continue_the_graph_of_a_playback() {
    // a plug-in on the clip, and on the track a built-in effect that holds samples back
    let mut rig = Rig::new(&[steady]);
    rig.track(0).items[0].effects.push(stand_in("test.mode"));
    let limiter = filmcraft_project::find_effect("hard_limiter").expect("built in").instance();
    rig.track(0).effects.push(limiter);
    let seq = rig.p.sequence(rig.seq).unwrap();
    let at = SR;
    let played = mixer::mix_graph(&rig.p, seq, 0, at as usize, &rig.map, None);
    assert!((played.channels[0][at as usize - 1] - 0.4).abs() < 1e-3, "played in real time");
    let exported = mixer::mix_graph(&rig.p, seq, at, 1024, &Offline(&rig.map), None);
    for (i, &s) in exported.channels[0].iter().enumerate() {
        assert!((s - 0.2).abs() < 1e-3, "sample {i} of the export is {s}: playback's audio");
    }
}
