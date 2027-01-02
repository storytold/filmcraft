//! A hardware decoder that fails too far from the last keyframe for the samples since then to be
//! replayed, in a real one-keyframe file read through the frame cache: every picture must still be
//! the software decoder's. Its own test binary: the decoder registry is process-wide.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use filmcraft_codecs::hw::{NalStreamInfo, StreamInfo};
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};
use filmcraft_export::{ExportSettings, Format, Progress, export};
use filmcraft_isobmff::SampleEntry;
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{DemoScene, FrameRequest, Generator, MediaSource};
use filmcraft_platform::HybridDecoder;
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, Project, SequenceSettings, TrackKind};
use filmcraft_time::{FrameRate, Tick, TimeRange};

/// Pictures in the file, and the sample the hardware fails at: past the hybrid's replay log (600).
const FRAMES: i64 = 700;
const FAILS_AT: usize = 650;
const RATE: FrameRate = FrameRate::FPS_30;

/// Hardware decoders made so far.
static MADE: AtomicUsize = AtomicUsize::new(0);

/// Decodes as our decoder does until its session is lost.
struct Lost {
    inner: Box<dyn VideoDecoder>,
    fed: usize,
}

impl VideoDecoder for Lost {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        self.fed += 1;
        if self.fed > FAILS_AT {
            return Err(CodecError::Decode("session lost (test)".into()));
        }
        self.inner.decode(sample, pts)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.inner.flush()
    }
    fn reset(&mut self) {
        self.inner.reset();
    }
    fn name(&self) -> &str {
        "stand-in hardware"
    }
}

fn factory(entry: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    let info = NalStreamInfo::from_entry(entry)?.ok()?;
    let inner = filmcraft_codecs::software_video_decoder(entry).ok()?;
    MADE.fetch_add(1, Ordering::Relaxed);
    Some(Ok(Box::new(HybridDecoder::new(Box::new(Lost { inner, fed: 0 }), entry.clone(), StreamInfo::Nal(info)))))
}

/// A moving picture of [`FRAMES`] frames with one keyframe, as MP4 bytes.
fn one_keyframe() -> Arc<[u8]> {
    let mut p = Project::new("x");
    let g = GeneratorSource::new(Generator::Demo(DemoScene::OceanSunset), 128, 72, RATE, RATE.tick_of(FRAMES));
    let info = g.info().clone();
    let media = MediaClip {
        media: MediaRef::Generator(g.generator.clone()),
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
    };
    let clip = p.add_item(&info.name, Label::Iris, ItemKind::Media(Box::new(media)), None);
    let seq = p.new_sequence("s", SequenceSettings { width: 128, height: 72, frame_rate: RATE, ..Default::default() }, 1, 1, None);
    let v = p.make_track_item(clip, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, RATE.tick_of(FRAMES)), RATE).unwrap();
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    let mut sources = filmcraft_render::SourceMap::default();
    sources.0.insert(clip, Arc::new(g));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("far.mp4").to_string_lossy().to_string();
    let settings = ExportSettings {
        format: Format::H264,
        path: path.clone(),
        include_audio: false,
        bitrate_kbps: 600,
        keyframe_distance: Some(100_000),
        ..Default::default()
    };
    export(&Arc::new(p), seq, &settings, &sources, &Progress::default()).unwrap();
    std::fs::read(path).unwrap().into()
}

/// The pictures of `file` in order, each asked for on its own as an export or playback does.
fn pictures(file: &Arc<[u8]>) -> Vec<std::result::Result<Vec<u8>, String>> {
    let src = filmcraft_codecs::open_bytes("far.mp4", file.clone()).unwrap();
    (0..FRAMES).map(|i| src.video_frame(FrameRequest::full(RATE.tick_of(i))).map(|f| f.to_rgba8()).map_err(|e| e.to_string())).collect()
}

/// The software decoder that takes over has none of the pictures the next samples refer to. It was
/// fed from there all the same: in H.264 every picture up to the next keyframe was an error, in
/// HEVC a wrong picture without one.
#[test]
fn hardware_that_fails_far_from_the_keyframe_goes_on_in_software_from_there() {
    let file = one_keyframe();
    let software = pictures(&file);
    filmcraft_codecs::register_video_decoder(factory);
    let before = filmcraft_codecs::gop_stats();
    let got = pictures(&file);
    let after = filmcraft_codecs::gop_stats();
    for (i, (got, right)) in got.iter().zip(&software).enumerate() {
        match got {
            Ok(p) => assert!(right.as_ref() == Ok(p), "picture {i} is not the software decoder's"),
            Err(e) => panic!("picture {i}: {e}"),
        }
    }
    assert_eq!(MADE.load(Ordering::Relaxed), 1, "the decoder that lost its hardware goes on");
    // from the keyframe at the start, and once more when the hardware fails: once, not per picture
    assert_eq!(after.seeks - before.seeks, 2);
    assert_eq!(after.decoded - before.decoded, FAILS_AT as u64 + FRAMES as u64);
}
