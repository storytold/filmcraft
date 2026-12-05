//! The Learn lessons' demo project: generated media and a checkpoint per lesson.
//!
//! Every file is made in code at first use and written under `<data dir>/learn/demo/<checkpoint>/`,
//! never next to the user's projects: a narration from the built-in voice (`filmcraft_tts`), a
//! music bed, three sound effects (whoosh, pop, ding) and a 1280×720 PNG overlay with alpha. The
//! picture of the speaking clip is a procedural demo scene. Nothing is downloaded, and the same
//! checkpoint always gives the same files and the same project.
//!
//! A checkpoint is built by running the lessons' edits, as registered engine commands, on a fresh
//! session: each checkpoint holds the results of the ones before it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator};
use filmcraft_project::{ClipId, ItemId, ItemKind, Label, Project};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::{FsServices, MediaPool, Session};

/// Every checkpoint, in lesson order. Each one includes the results of those before it.
pub const CHECKPOINTS: [&str; 8] =
    ["basic/start", "basic/cut", "basic/audio", "basic/overlay", "basic/captions", "basic/speed", "basic/keyframes", "everything/full"];

/// What the narration says, one caption per sentence.
pub const SCRIPT: [&str; 3] = ["Welcome to FilmCraft.", "In this lesson you will cut, mix and caption a short video.", "Let's make something great together."];

/// Seconds of quiet before the narration starts (the Cutting lesson removes it).
pub const LEAD_IN: f64 = 2.0;
/// Quiet between sentences, in seconds.
const GAP: f64 = 0.4;
const CLIP_SECONDS: f64 = 20.0;
const MUSIC_SECONDS: f64 = 60.0;
const AUDIO_RATE: u32 = 48_000;
const OVERLAY: (u32, u32) = (1280, 720);

/// Build checkpoint `checkpoint` in the app's data directory and register its media in `pool`.
pub fn learn_demo(pool: &MediaPool, checkpoint: &str) -> Result<Project, String> {
    let dir = crate::autosave::default_data_dir().ok_or("no data directory for the demo project")?;
    learn_demo_in(pool, &dir, checkpoint)
}

/// The folder a checkpoint's files go to: `<data_dir>/learn/demo/<checkpoint>/`.
pub fn checkpoint_dir(data_dir: &Path, checkpoint: &str) -> Result<PathBuf, String> {
    if !CHECKPOINTS.contains(&checkpoint) {
        return Err(format!("unknown demo checkpoint `{checkpoint}`"));
    }
    Ok(checkpoint.split('/').fold(data_dir.join("learn").join("demo"), |d, part| d.join(part)))
}

/// Whether the narration is real speech. When the voice cannot speak on this platform the clip
/// is quiet and the captions come from the written script ([`SCRIPT`]): the captions lesson says so.
pub fn speech_available() -> bool {
    narration().spoke
}

/// [`learn_demo`] with an explicit data directory.
pub fn learn_demo_in(pool: &MediaPool, data_dir: &Path, checkpoint: &str) -> Result<Project, String> {
    let dir = checkpoint_dir(data_dir, checkpoint)?;
    let media = write_media(&dir)?;
    let mut s = Session::new(Arc::new(FsServices));
    let stage = CHECKPOINTS.iter().position(|c| *c == checkpoint).unwrap_or(0);
    let mut b = Builder { s: &mut s, media, items: Items::default(), clips: Clips::default() };
    b.start()?;
    for step in 1..=stage {
        match step {
            1 => b.cut(),
            2 => b.audio(),
            3 => b.overlay(),
            4 => b.captions(),
            5 => b.speed(),
            6 => b.keyframes(),
            _ => b.full(),
        }?;
    }
    let project = (*s.project).clone();
    let services = FsServices;
    for (id, item) in &project.items {
        if matches!(item.kind, ItemKind::Media(_))
            && let Some(src) = s.media.source_for(&project, *id, &services)
        {
            pool.insert(*id, src);
        }
    }
    Ok(project)
}

/// The generated files of one checkpoint.
struct Media {
    narration: PathBuf,
    sentences: Vec<(f64, f64)>,
    music: PathBuf,
    whoosh: PathBuf,
    pop: PathBuf,
    ding: PathBuf,
    overlay: PathBuf,
}

#[derive(Default)]
struct Items {
    video: ItemId,
    narration: ItemId,
    music: ItemId,
    whoosh: ItemId,
    pop: ItemId,
    ding: ItemId,
    overlay: ItemId,
}

#[derive(Default)]
struct Clips {
    overlay: Option<ClipId>,
    title: Option<ClipId>,
}

struct Builder<'a> {
    s: &'a mut Session,
    media: Media,
    items: Items,
    clips: Clips,
}

fn ticks(seconds: f64) -> i64 {
    Tick::from_seconds_f64(seconds).0
}

fn first_id(v: &Value, key: &str) -> Option<u64> {
    v[key].as_array().and_then(|a| a.first()).and_then(Value::as_u64)
}

impl Builder<'_> {
    fn run(&mut self, id: &str, params: Value) -> Result<Value, String> {
        self.s.execute(id, params).map_err(|e| format!("{id}: {e}"))
    }

    fn place(&mut self, params: Value) -> Result<ClipId, String> {
        let r = self.run("timeline.place", params)?;
        first_id(&r, "clips").map(ClipId).ok_or_else(|| format!("timeline.place placed nothing: {r}"))
    }

    fn sequence_end(&self) -> Tick {
        self.s.active_sequence().map(|q| q.all_tracks().flat_map(|t| &t.items).map(|i| i.start + i.duration).max().unwrap_or(Tick::ZERO)).unwrap_or(Tick::ZERO)
    }

    /// The demo sequence and the imported media; the timeline is empty.
    fn start(&mut self) -> Result<(), String> {
        self.run("file.newSequence", json!({"name": "Demo Edit", "width": OVERLAY.0, "height": OVERLAY.1, "fps": 24.0, "video": 3, "audio": 3}))?;
        let m = &self.media;
        let paths: Vec<String> = [&m.narration, &m.music, &m.whoosh, &m.pop, &m.ding, &m.overlay].iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let r = self.run("file.import", json!({ "paths": paths }))?;
        let ids: Vec<ItemId> = r["items"].as_array().map(|a| a.iter().filter_map(Value::as_u64).map(ItemId).collect()).unwrap_or_default();
        // each file's item, found by its name (the import may order or skip files)
        let by_name = |path: &Path| -> Result<ItemId, String> {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            ids.iter()
                .copied()
                .find(|id| {
                    self.s.project.item(*id).is_some_and(|i| i.name == stem || Path::new(&i.name).file_stem().is_some_and(|n| n.to_string_lossy() == stem))
                })
                .ok_or_else(|| format!("file.import did not import {}: {r}", path.display()))
        };
        let m = &self.media;
        let (narration, music, whoosh, pop, ding, overlay) =
            (by_name(&m.narration)?, by_name(&m.music)?, by_name(&m.whoosh)?, by_name(&m.pop)?, by_name(&m.ding)?, by_name(&m.overlay)?);
        // the speaking clip's picture: a procedural scene, added the way Import ▸ Demo Footage does
        let rate = self.s.sequence_rate();
        let pool = self.s.media.clone();
        let src = GeneratorSource::new(Generator::Demo(DemoScene::Forest), OVERLAY.0, OVERLAY.1, rate, Tick::from_seconds_f64(CLIP_SECONDS));
        let video = self
            .s
            .edit("Import Demo Footage", |p, _| Ok(crate::demo::add_generator(p, &pool, src, "Presenter.mp4", Label::Iris, None)))
            .map_err(|e| e.to_string())?;
        self.items = Items { video, narration, music, whoosh, pop, ding, overlay };
        Ok(())
    }

    /// The speaking clip on the timeline with its narration linked, and the quiet lead-in cut away.
    fn cut(&mut self) -> Result<(), String> {
        let v = self.place(json!({"item": self.items.video.0, "track": "V1", "time": 0, "audio": false}))?;
        let a = self.place(json!({"item": self.items.narration.0, "track": "A1", "time": 0}))?;
        self.run("clip.link", json!({"clips": [v.0, a.0]}))?;
        self.run("timeline.razor", json!({"clip": v.0, "seconds": LEAD_IN}))?;
        let heads: Vec<u64> = self
            .s
            .active_sequence()
            .map(|q| q.all_tracks().flat_map(|t| &t.items).filter(|i| i.start == Tick::ZERO).map(|i| i.id.0).collect())
            .unwrap_or_default();
        self.run("edit.rippleDelete", json!({ "clips": heads }))?;
        Ok(())
    }

    /// Music under the edit, turned down, and the three sound effects on their own track.
    fn audio(&mut self) -> Result<(), String> {
        let end = self.sequence_end();
        let m = self.place(json!({"item": self.items.music.0, "track": "A2", "time": 0, "duration": end.0}))?;
        self.run("effects.setParam", json!({"clip": m.0, "effect": "volume", "param": "level", "value": -14.0}))?;
        for (item, at) in [(self.items.whoosh, 0.5), (self.items.pop, 4.0), (self.items.ding, 9.0)] {
            self.place(json!({"item": item.0, "track": "A3", "time": ticks(at)}))?;
        }
        Ok(())
    }

    /// The PNG overlay on V2.
    fn overlay(&mut self) -> Result<(), String> {
        let c = self.place(json!({"item": self.items.overlay.0, "track": "V2", "time": ticks(1.0), "duration": ticks(5.0)}))?;
        self.clips.overlay = Some(c);
        Ok(())
    }

    /// One caption per spoken sentence, timed to the narration.
    fn captions(&mut self) -> Result<(), String> {
        self.run("captions.newTrack", json!({}))?;
        let sentences = self.media.sentences.clone();
        for (text, (at, len)) in SCRIPT.iter().zip(sentences) {
            // the cut removed the lead-in: the speech now starts at zero
            self.run("captions.add", json!({"seconds": (at - LEAD_IN).max(0.0), "durationSeconds": len, "text": text}))?;
        }
        Ok(())
    }

    /// A slow-motion shot after the talk.
    fn speed(&mut self) -> Result<(), String> {
        let end = self.sequence_end_on_video();
        let c =
            self.place(json!({"item": self.items.video.0, "track": "V1", "time": end.0, "audio": false, "sourceIn": ticks(10.0), "duration": ticks(3.0)}))?;
        self.run("clip.speedDuration", json!({"clips": [c.0], "speed": 50.0}))?;
        Ok(())
    }

    fn sequence_end_on_video(&self) -> Tick {
        self.s
            .active_sequence()
            // the track the talk was placed on ("V1"), found by its clip rather than by index
            .and_then(|q| q.video_tracks.iter().find(|t| t.items.iter().any(|i| i.item == self.items.video)))
            .map(|t| t.items.iter().map(|i| i.start + i.duration).max().unwrap_or(Tick::ZERO))
            .unwrap_or(Tick::ZERO)
    }

    /// A title, and the overlay fading in with opacity keyframes.
    fn keyframes(&mut self) -> Result<(), String> {
        let r = self.run("graphics.newText", json!({"text": "My First Edit", "time": 0, "seconds": 4.0, "track": 2}))?;
        self.clips.title = r["clip"].as_u64().map(ClipId);
        let ov = self.clips.overlay.ok_or("the overlay is not on the timeline")?;
        let start = self.s.active_sequence().and_then(|q| q.find_item(ov)).map(|(_, i)| i.start).unwrap_or(Tick::ZERO);
        for (dt, value) in [(0.0, 0.0), (1.0, 100.0)] {
            self.run("effects.setParam", json!({"clip": ov.0, "effect": "opacity", "param": "opacity", "value": value, "keyframe": true, "time": (start + Tick::from_seconds_f64(dt)).0}))?;
        }
        Ok(())
    }

    /// Everything: the title's look saved as a text style and applied to the captions.
    fn full(&mut self) -> Result<(), String> {
        let title = self.clips.title.ok_or("the title is not on the timeline")?;
        let r = self.run("textStyle.create", json!({"name": "Demo Title", "from": {"clip": title.0}}))?;
        let id = r["id"].as_u64().ok_or_else(|| format!("textStyle.create returned no id: {r}"))?;
        self.run("textStyle.apply", json!({"id": id, "captionTrack": "C1"}))?;
        Ok(())
    }
}

// ---------------------------------------------------------------- generated media

fn write_media(dir: &Path) -> Result<Media, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let write = |name: &str, bytes: &[u8]| -> Result<PathBuf, String> {
        let p = dir.join(name);
        // a file that already holds these bytes is left alone (it may be open in a running lesson)
        if std::fs::read(&p).ok().as_deref() != Some(bytes) {
            std::fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        Ok(p)
    };
    let Narration { samples: speech, sentences, .. } = narration();
    let wav = crate::voiceover::write_wav_f32;
    Ok(Media {
        narration: write("Narration.wav", &wav(speech, filmcraft_tts::SAMPLE_RATE))?,
        sentences: sentences.clone(),
        music: write("Music_Bed.wav", &wav(&music_bed(), AUDIO_RATE))?,
        whoosh: write("Whoosh.wav", &wav(&whoosh(), AUDIO_RATE))?,
        pop: write("Pop.wav", &wav(&pop(), AUDIO_RATE))?,
        ding: write("Ding.wav", &wav(&ding(), AUDIO_RATE))?,
        overlay: write("Overlay.png", &overlay_png()?)?,
    })
}

/// The narration: mono samples at [`filmcraft_tts::SAMPLE_RATE`], [`CLIP_SECONDS`] long.
struct Narration {
    samples: Vec<f32>,
    /// Each sentence's (start, length) in seconds.
    sentences: Vec<(f64, f64)>,
    /// Real speech, not the quiet fallback.
    spoke: bool,
}

/// The narration, synthesized once per process (it is the same every time).
fn narration() -> &'static Narration {
    static N: std::sync::OnceLock<Narration> = std::sync::OnceLock::new();
    N.get_or_init(synthesize_narration)
}

fn synthesize_narration() -> Narration {
    let rate = f64::from(filmcraft_tts::SAMPLE_RATE);
    let voice = filmcraft_tts::voice(filmcraft_tts::default_voice_id()).ok();
    let mut out = vec![0.0f32; (LEAD_IN * rate) as usize];
    let mut sentences = Vec::new();
    let mut spoke = voice.is_some();
    for line in SCRIPT {
        let said = voice.as_ref().and_then(|v| v.synthesize(line, &filmcraft_tts::Params::default()).ok());
        spoke &= said.is_some();
        // without a voice, a quiet stretch as long as the line would take to say
        let samples = said.map(|a| a.samples).unwrap_or_else(|| vec![0.0; (rate * (0.4 + 0.07 * line.len() as f64)) as usize]);
        sentences.push((out.len() as f64 / rate, samples.len() as f64 / rate));
        out.extend(samples);
        out.extend(std::iter::repeat_n(0.0, (GAP * rate) as usize));
    }
    out.resize((CLIP_SECONDS * rate) as usize, 0.0);
    Narration { samples: out, sentences, spoke }
}

/// A soft four-chord pad with a gentle pulse, [`MUSIC_SECONDS`] long.
fn music_bed() -> Vec<f32> {
    use std::f64::consts::TAU;
    const CHORDS: [[f64; 3]; 4] = [[220.0, 277.18, 329.63], [196.0, 246.94, 293.66], [174.61, 220.0, 261.63], [196.0, 246.94, 329.63]];
    let rate = f64::from(AUDIO_RATE);
    let n = (MUSIC_SECONDS * rate) as usize;
    (0..n)
        .map(|i| {
            let t = i as f64 / rate;
            let chord = CHORDS[(t / 4.0) as usize % CHORDS.len()];
            let pad: f64 = chord.iter().map(|f| (TAU * f * t).sin() + 0.3 * (TAU * 2.0 * f * t).sin()).sum::<f64>() / 6.0;
            let beat = t * 2.0 - (t * 2.0).floor();
            let pulse = 0.6 + 0.4 * (-beat * 6.0).exp();
            let fade = (t / 2.0).min(1.0) * ((MUSIC_SECONDS - t) / 2.0).clamp(0.0, 1.0);
            (0.35 * pad * pulse * fade) as f32
        })
        .collect()
}

/// Deterministic white noise in -1..1 (a fixed-seed linear congruential generator).
fn noise(n: usize) -> Vec<f32> {
    let mut x: u32 = 0x1234_5678;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
        })
        .collect()
}

/// Noise swept through a moving low-pass filter, rising then falling.
fn whoosh() -> Vec<f32> {
    let len = 0.8;
    let rate = AUDIO_RATE as f32;
    let mut y = 0.0f32;
    noise((len * rate) as usize)
        .into_iter()
        .enumerate()
        .map(|(i, x)| {
            let t = i as f32 / rate / len;
            let k = 0.02 + 0.25 * (std::f32::consts::PI * t).sin();
            y += k * (x - y);
            y * (std::f32::consts::PI * t).sin() * 0.9
        })
        .collect()
}

/// A short downward chirp.
fn pop() -> Vec<f32> {
    let rate = AUDIO_RATE as f32;
    let mut phase = 0.0f32;
    (0..(0.15 * rate) as usize)
        .map(|i| {
            let t = i as f32 / rate;
            phase += std::f32::consts::TAU * (900.0 - 4000.0 * t).max(150.0) / rate;
            phase.sin() * (-t * 30.0).exp() * 0.8
        })
        .collect()
}

/// A bell: a high partial and its overtones, ringing out.
fn ding() -> Vec<f32> {
    let rate = AUDIO_RATE as f32;
    (0..(1.2 * rate) as usize)
        .map(|i| {
            let t = i as f32 / rate;
            let w = std::f32::consts::TAU * 1760.0 * t;
            (w.sin() + 0.5 * (2.76 * w).sin() + 0.25 * (5.4 * w).sin()) * (-t * 4.0).exp() * 0.4
        })
        .collect()
}

/// A 1280×720 overlay: a translucent lower-third band with a round badge, transparent elsewhere.
fn overlay_png() -> Result<Vec<u8>, String> {
    use image::ImageEncoder;
    let (w, h) = OVERLAY;
    let mut px = vec![0u8; (w * h * 4) as usize];
    let (bx, by) = (120.0f32, 600.0f32);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let i = ((y * w + x) * 4) as usize;
            let in_band = (60.0..=760.0).contains(&fx) && (540.0..=660.0).contains(&fy);
            let badge = ((fx - bx).powi(2) + (fy - by).powi(2)).sqrt() <= 48.0;
            let rgba: [u8; 4] = if badge {
                [250, 190, 60, 255]
            } else if in_band {
                let a = (200.0 * (1.0 - (fx - 60.0) / 900.0)) as u8;
                [20, 30, 60, a]
            } else {
                [0, 0, 0, 0]
            };
            if let Some(dst) = px.get_mut(i..i + 4) {
                dst.copy_from_slice(&rgba);
            }
        }
    }
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out).write_image(&px, w, h, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())?;
    Ok(out)
}
