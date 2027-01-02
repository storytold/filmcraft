//! The export rule for decoders registered with a tolerance (#6446), by its routing: such a
//! decoder is the decoder playback gets, and no picture of it reaches an export, a proxy, a
//! render preview or an exported frame. The pair of decoders is controlled and needs no GPU: our
//! ProRes decoder, and a stand-in registered as a hardware decoder with a tolerance, whose luma
//! is off by a known amount.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_codecs::{DecodedFrame, VideoDecoder};
use filmcraft_frame::PixelData;
use filmcraft_isobmff::{CodecConfig, SampleEntry};
use filmcraft_media::DemoScene;
use filmcraft_project::find_effect;
use serde_json::json;

use crate::media_test_util::{frame_rgba, make_movie, session_with, tmp_dir};

/// The registry of decoders is the process's, shared with every other test of this binary: the
/// stand-in takes only ProRes of this picture size, which no other test makes, and only while
/// this test has switched it on.
const SIZE: (u32, u32) = (208, 112);
static ON: AtomicBool = AtomicBool::new(false);

/// Code values the stand-in's luma is off by: the size of difference a rounding tolerance admits.
const OFF_BY: u16 = 2;

struct StandIn(Box<dyn VideoDecoder>);

impl VideoDecoder for StandIn {
    fn decode(&mut self, sample: &[u8], pts: i64) -> filmcraft_codecs::Result<Vec<DecodedFrame>> {
        self.0.decode(sample, pts).map(|out| out.into_iter().map(off).collect())
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.0.flush().into_iter().map(off).collect()
    }
    fn reset(&mut self) {
        self.0.reset();
    }
    fn name(&self) -> &str {
        "stand-in"
    }
    fn intra_only(&self) -> bool {
        self.0.intra_only()
    }
}

fn off(mut d: DecodedFrame) -> DecodedFrame {
    match &mut d.frame.data {
        PixelData::Yuv16 { planes, bits, .. } => {
            let max = ((1u32 << *bits) - 1) as u16;
            for v in Arc::make_mut(&mut planes[0]) {
                *v = v.saturating_add(OFF_BY).min(max);
            }
        }
        PixelData::Yuv8 { planes, .. } => {
            for v in Arc::make_mut(&mut planes[0]) {
                *v = v.saturating_add(OFF_BY as u8);
            }
        }
        other => panic!("the stand-in expects planar pictures from the ProRes decoder, got {other:?}"),
    }
    d
}

fn stand_in(e: &SampleEntry) -> Option<filmcraft_codecs::Result<Box<dyn VideoDecoder>>> {
    let ours = ON.load(Ordering::Relaxed)
        && matches!(e.codec, CodecConfig::ProRes { .. })
        && e.video.as_ref().is_some_and(|v| (u32::from(v.width), u32::from(v.height)) == SIZE);
    ours.then(|| filmcraft_codecs::software_video_decoder(e).map(|d| Box::new(StandIn(d)) as Box<dyn VideoDecoder>))
}

/// What one session plays and writes of `movie`.
struct Run {
    /// the Program monitor's picture of two frames, before anything is written
    played: [Vec<u8>; 2],
    /// and of two more after everything is: the source is still open, and still playing
    played_after: [Vec<u8>; 2],
    export: Vec<u8>,
    proxy: Vec<u8>,
    preview: Vec<Vec<u8>>,
    still: Vec<u8>,
}

fn files_of(dir: &Path) -> Vec<Vec<u8>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file()).collect();
    paths.sort();
    paths.iter().map(|p| std::fs::read(p).unwrap()).collect()
}

/// Sets the creation and the modification time in the movie, track and media headers of `boxes`
/// to 0, and nothing else.
fn clear_times(mut boxes: &mut [u8]) {
    while let Some(head) = boxes.first_chunk::<8>() {
        let kind: [u8; 4] = head[4..].try_into().unwrap();
        let (header, size) = match u32::from_be_bytes(head[..4].try_into().unwrap()) {
            1 => (16, u64::from_be_bytes(boxes[8..16].try_into().unwrap()) as usize),
            size => (8, size as usize),
        };
        let (this, rest) = std::mem::take(&mut boxes).split_at_mut(size);
        let payload = &mut this[header..];
        match &kind {
            b"moov" | b"trak" | b"mdia" => clear_times(payload),
            // the version, three bytes of flags, then the two times: 64 bits each in version 1, else 32
            b"mvhd" | b"tkhd" | b"mdhd" => {
                let times = if payload[0] == 1 { 16 } else { 8 };
                payload[4..4 + times].fill(0);
            }
            _ => {}
        }
        boxes = rest;
    }
}

/// `movie` without the time it was made, the one thing two exports of the same pictures differ in.
fn undated(movie: &[u8]) -> Vec<u8> {
    let mut movie = movie.to_vec();
    clear_times(&mut movie);
    movie
}

/// Waits until an export that starts now says another second than `movie` does.
fn wait_for_another_second(movie: &[u8]) {
    let made = filmcraft_isobmff::open(movie).unwrap().read_creation_time(movie).unwrap().expect("a dated movie");
    let now = || web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap().as_secs();
    while now() + filmcraft_isobmff::SECONDS_FROM_1904_TO_1970 == made {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn run(movie: &Path, out: &Path) -> Run {
    std::fs::create_dir_all(out).unwrap();
    let (mut s, items, seq) = session_with(&[movie]);
    s.previews.set_dir(Some(out.join("previews")));
    // an effect: the clip is rendered for the export, and its span wants a render preview
    let clip = {
        let mut p = (*s.project).clone();
        let it = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        it.effects.push(find_effect("tint").unwrap().instance());
        let id = it.id;
        s.project = Arc::new(p);
        id
    };
    let play = |s: &mut crate::Session, frames: [i64; 2]| frames.map(|f| frame_rgba(s, f, 1.0).2);
    // the source is open and playing before anything is written from it
    let played = play(&mut s, [2, 7]);

    let export = out.join("export.mov");
    let r = s.execute("file.exportMedia", json!({"sequence": seq.0, "path": export.to_string_lossy(), "format": "prores", "wait": true})).unwrap();
    assert!(r["result"].is_object(), "{r}");

    let r = s
        .execute(
            "media.createProxies",
            json!({"items": [items[0].0], "preset": "prores_proxy_half", "destination": out.join("proxies").to_string_lossy(), "wait": true}),
        )
        .unwrap();
    let proxy = PathBuf::from(r["outputs"][0]["path"].as_str().unwrap_or_else(|| panic!("{r}")));

    s.state.selection = vec![clip];
    let r = s.execute("sequence.renderSelection", json!({"wait": true})).unwrap();
    let job = s.jobs.iter().find(|j| Some(j.id) == r["job"].as_u64()).unwrap_or_else(|| panic!("{r}")).to_json();
    assert!(job["finished"].as_bool().unwrap() && job["result"].get("error").is_none(), "{job}");
    let preview = files_of(&out.join("previews"));
    assert!(!preview.is_empty(), "a render preview was written");
    // the monitor shows the file's own pictures again, not the preview written of them
    s.previews.delete(None);

    // Export Frame reads the monitors' own source, not a copy: show its frame first, so the
    // picture it wants is one the stand-in decoded and the source has cached
    let still = out.join("still.png");
    let shown = frame_rgba(&mut s, 7, 1.0).2;
    assert!(shown == played[1], "the monitor shows the same picture of the frame as before");
    s.execute("file.exportFrame", json!({"target": "program", "path": still.to_string_lossy()})).unwrap();

    Run {
        played,
        played_after: play(&mut s, [3, 9]),
        export: std::fs::read(export).unwrap(),
        proxy: std::fs::read(proxy).unwrap(),
        preview,
        still: std::fs::read(still).unwrap(),
    }
}

/// One test, in this order: the decoders a source gets are decided when it is opened, and the
/// stand-in is switched on for the rest of the process's time with this picture size.
#[test]
fn what_is_written_never_comes_from_a_decoder_with_a_tolerance() {
    let root = tmp_dir("export-routing");
    let movie = root.join("a.mov");
    make_movie(&movie, DemoScene::OceanSunset, SIZE.0, SIZE.1, 12);
    filmcraft_codecs::register_video_decoder_with_tolerance(stand_in);
    assert!(filmcraft_codecs::video_decoder_registered(stand_in), "the stand-in is available");

    let ours = run(&movie, &root.join("ours"));
    wait_for_another_second(&ours.export);
    ON.store(true, Ordering::Relaxed);
    let routed = run(&movie, &root.join("routed"));

    // the stand-in is the decoder playback gets, before and after the exports of the same file
    for k in 0..2 {
        assert!(routed.played[k] != ours.played[k], "playback decodes with the stand-in");
        assert!(routed.played_after[k] != ours.played_after[k], "playback decodes with the stand-in again after the exports");
    }
    // and what was written carries our decoder's samples
    let written = [
        ("the export", undated(&routed.export) != undated(&ours.export)),
        ("the proxy", routed.proxy != ours.proxy),
        ("the render preview", routed.preview != ours.preview),
        ("the exported frame", routed.still != ours.still),
    ];
    let reached: Vec<&str> = written.iter().filter(|(_, differs)| *differs).map(|(what, _)| *what).collect();
    assert!(reached.is_empty(), "a picture of the stand-in reached {reached:?}");
    assert!(routed.export != ours.export, "each export says the second it started in (#6194)");
    let _ = std::fs::remove_dir_all(&root);
}
