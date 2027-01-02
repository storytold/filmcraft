//! Test media made with our own encoders (no ffmpeg needed): short movies of the procedural demo
//! scenes, written to temporary folders; and sessions holding test media.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, Generator, MediaSource};
use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde_json::json;

use crate::{Services, Session};

pub fn tmp_dir(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let d = std::env::temp_dir().join(format!("filmcraft-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Write `seconds` of silent mono sound at 48 kHz to `path`, a WAV file. Returns the path.
pub fn write_wav(path: &Path, seconds: f32) -> String {
    std::fs::write(path, crate::voiceover::write_wav_f32(&vec![0.0; (48_000.0 * seconds) as usize], 48_000)).unwrap();
    path.to_string_lossy().into_owned()
}

/// Write a `frames`-frame `w`×`h` 24 fps movie of a demo scene (with its audio) to `path`.
/// `.mov` = ProRes 422 HQ + PCM, `.mp4` = H.264 + AAC.
pub fn make_movie(path: &Path, scene: DemoScene, w: u32, h: u32, frames: i64) {
    make_movie_at(path, scene, w, h, FrameRate::FPS_24, frames, 0);
}

/// [`make_movie`] at `rate`, whose first frame is at timecode `start_tc` (frames at `rate`). Only
/// `.mxf` (OP1a, ProRes + PCM) records it: MOV and MP4 exports write no timecode track.
pub fn make_movie_at(path: &Path, scene: DemoScene, w: u32, h: u32, rate: FrameRate, frames: i64, start_tc: i64) {
    let dur = rate.tick_of(frames);
    let src = GeneratorSource::new(Generator::Demo(scene), w, h, rate, dur);
    let info = src.info().clone();
    let mut p = Project::new("fixture");
    let clip = MediaClip {
        media: MediaRef::Generator(Generator::Demo(scene)),
        info,
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        proxy_made_from: None,
        identity: None,
        last_read: None,
    };
    let item = p.add_item("scene", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let r = TimeRange::new(Tick::ZERO, dur);
    let mut v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, r, rate).unwrap();
    for e in &mut v.effects {
        filmcraft_project::resolve_auto_points(e, (w, h), (w, h));
    }
    let a = p.make_track_item(item, TrackKind::Audio, Tick::ZERO, r, rate).unwrap();
    let q = p.sequence_mut(seq).unwrap();
    q.video_tracks[0].items.push(v);
    q.audio_tracks[0].items.push(a);
    q.start_timecode = start_tc;
    let fmt = match path.extension().and_then(|e| e.to_str()) {
        Some("mp4") => filmcraft_export::Format::H264,
        Some("mxf") => filmcraft_export::Format::MxfOp1a,
        _ => filmcraft_export::Format::ProRes,
    };
    let settings = filmcraft_export::ExportSettings {
        format: fmt,
        path: path.to_string_lossy().into_owned(),
        bitrate_kbps: 4000,
        mxf_video_codec: filmcraft_export::MxfVideoCodec::ProRes,
        ..Default::default()
    };
    let shared: filmcraft_media::SharedSource = Arc::new(src);
    let provider = move |id: ItemId| (id == item).then(|| shared.clone());
    filmcraft_export::export(&Arc::new(p), seq, &settings, &provider, &Default::default()).unwrap();
}

/// A host that fetches files as the browser's `BlobReader` does: a read of one that is not there yet
/// is marked pending.
#[derive(Default)]
pub struct Fetching {
    /// Files come only with [`Self::arrive`]. Otherwise the first read of one fetches it for the next.
    held_back: bool,
    there: Mutex<HashSet<String>>,
    /// The files asked for, in order.
    pub asked: Mutex<Vec<String>>,
}

impl Fetching {
    /// One whose files come only with [`Self::arrive`].
    pub fn held_back() -> Self {
        Self { held_back: true, ..Self::default() }
    }

    pub fn arrive(&self, file: &Path) {
        self.there.lock().unwrap().insert(file.to_string_lossy().into_owned());
    }
}

impl Services for Fetching {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other(format!("{path}: read whole")))
    }
    fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        self.asked.lock().unwrap().push(path.into());
        if self.there.lock().unwrap().contains(path) {
            return Some(std::fs::read(path).map(|file| Arc::new(filmcraft_media::reader::MemReader(file.into())) as _));
        }
        if !self.held_back {
            self.arrive(Path::new(path));
        }
        filmcraft_media::pending::mark();
        Some(Err(filmcraft_media::pending::would_block()))
    }
}

/// A session with `files` imported and a sequence (sized like the first file) holding each file
/// in turn on V1/A1. Returns (session, item ids, sequence id).
pub fn session_with(files: &[&Path]) -> (Session, Vec<ItemId>, ItemId) {
    let mut s = Session::default();
    let paths: Vec<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let r = s.execute("file.import", json!({"paths": paths})).unwrap();
    let items: Vec<ItemId> = r["items"].as_array().unwrap().iter().map(|v| ItemId(v.as_u64().unwrap())).collect();
    assert_eq!(items.len(), files.len(), "{r}");
    let info = s.project.item(items[0]).unwrap().as_media().unwrap().info.clone();
    let v = info.video.clone().unwrap();
    let rate = v.frame_rate;
    let mut p = (*s.project).clone();
    let seq = p.new_sequence("Seq", SequenceSettings { width: v.width, height: v.height, frame_rate: rate, ..Default::default() }, 1, 1, None);
    let mut at = Tick::ZERO;
    for &it in &items {
        let d = p.item(it).unwrap().duration();
        let range = TimeRange::new(Tick::ZERO, d);
        let mut vi = p.make_track_item(it, TrackKind::Video, at, range, rate).unwrap();
        for e in &mut vi.effects {
            filmcraft_project::resolve_auto_points(e, (v.width, v.height), (v.width, v.height));
        }
        let ai = p.make_track_item(it, TrackKind::Audio, at, range, rate).unwrap();
        let q = p.sequence_mut(seq).unwrap();
        q.video_tracks[0].items.push(vi);
        q.audio_tracks[0].items.push(ai);
        at += d;
    }
    s.project = Arc::new(p);
    s.state.active_sequence = Some(seq);
    s.state.open_sequences = vec![seq];
    (s, items, seq)
}

/// A session holding 25 fps Bars and Tone, a subclip of it that Make Subclip made over media
/// frames `start_frame` to `end_frame`, and a subclip of that subclip over the same range:
/// (session, media, subclip, subclip of the subclip). Make Subclip always parents the media
/// itself, so the second subclip is added as a loaded project holds one. 25 fps is not the default
/// rate a subclip item reports for itself, so a value read at the wrong rate shows.
pub fn subclip_chain(start_frame: i64, end_frame: i64) -> (Session, ItemId, ItemId, ItemId) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"fps": 25})).unwrap();
    let media = ItemId(s.execute("file.newBarsAndTone", json!({"seconds": 4})).unwrap()["item"].as_u64().unwrap());
    let r = s.execute("clip.makeSubclip", json!({"item": media.0, "startFrame": start_frame, "endFrame": end_frame})).unwrap();
    let subclip = ItemId(r["item"].as_u64().unwrap());
    let it = s.project.item(subclip).unwrap();
    let label = it.label;
    let ItemKind::Subclip { range, restrict_trims, .. } = it.kind.clone() else { panic!("Make Subclip makes a subclip") };
    let nested = Arc::make_mut(&mut s.project).add_item("Nested", label, ItemKind::Subclip { parent: subclip, range, restrict_trims }, None);
    (s, media, subclip, nested)
}

/// Render the active sequence at `frame` (scale 1) as straight RGBA8 over black.
pub fn frame_rgba(s: &mut Session, frame: i64, scale: f32) -> (usize, usize, Vec<u8>) {
    let t = s.sequence_rate().tick_of(frame);
    s.set_playhead(t);
    let img = s.render_program(scale).unwrap();
    (img.w, img.h, img.over_black_rgba8())
}

/// A host whose first reader is still fetching the file (the browser's `BlobReader`): it marks
/// the read pending, then reads the file.
pub struct FetchingFirst(pub Arc<[u8]>, pub std::sync::atomic::AtomicBool);
impl crate::Services for FetchingFirst {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other(format!("{path}: read whole")))
    }
    fn write_file(&self, _path: &str, _data: &[u8]) -> std::io::Result<()> {
        Ok(())
    }
    fn reader(&self, _path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        if !self.1.swap(true, std::sync::atomic::Ordering::Relaxed) {
            filmcraft_media::pending::mark();
            return Some(Err(filmcraft_media::pending::would_block()));
        }
        Some(Ok(Arc::new(filmcraft_media::reader::MemReader(self.0.clone()))))
    }
}

pub fn psnr(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mut se = 0.0;
    let mut n = 0.0;
    for (x, y) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
        for c in 0..3 {
            let d = x[c] as f64 - y[c] as f64;
            se += d * d;
            n += 1.0;
        }
    }
    if se == 0.0 { f64::INFINITY } else { 10.0 * (255.0f64 * 255.0 / (se / n)).log10() }
}
