//! Exports of clips with Warp Stabilizer: the analysis runs once, before the first frame, with its
//! progress on the job, reuses an analysis the editor already has (or is running), and stops at
//! once on Cancel.

use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{FrameRequest, Generator, MediaInfo, MediaSource};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef, SequenceSettings, TrackKind};
use filmcraft_render::SourceMap;

use super::*;

/// The analysis counter and cache are per process: these tests take turns.
static SERIAL: Mutex<()> = Mutex::new(());

/// What the job showed when a frame was read: (analysis fraction, frames done).
type Sample = (Option<f32>, u64);

/// A generator clip that counts its frame reads, can be slow, and notes the job's progress at each
/// read.
struct Slow {
    inner: GeneratorSource,
    reads: AtomicUsize,
    delay: Duration,
    watch: Mutex<Option<Arc<Progress>>>,
    samples: Mutex<Vec<Sample>>,
}

impl MediaSource for Slow {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(p) = self.watch.lock().unwrap().as_ref() {
            let s = (p.analysing().map(|a| a.fraction), p.done.load(Ordering::SeqCst));
            self.samples.lock().unwrap().push(s);
        }
        std::thread::sleep(self.delay);
        self.inner.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.inner.audio(start, frames, sample_rate)
    }
}

const RATE: FrameRate = FrameRate::FPS_30;

/// A sequence with one `frames`-frame clip on V1, Warp Stabilizer applied.
fn stabilized(frames: i64, delay: Duration) -> (Arc<Project>, ItemId, SourceMap, Arc<Slow>) {
    let (w, h) = (64, 36);
    let g = GeneratorSource::new(Generator::ColorMatte { color: [0.2, 0.4, 0.6, 1.0] }, w, h, RATE, RATE.tick_of(frames));
    let mut p = Project::new("x");
    let info = g.info().clone();
    let clip = MediaClip {
        media: MediaRef::Generator(g.generator.clone()),
        info,
        interpret: Default::default(),
        mark_in: None,
        mark_out: None,
        markers: vec![],
        offline: false,
        proxy: None,
        identity: None,
    };
    let item = p.add_item("clip", Label::Iris, ItemKind::Media(Box::new(clip)), None);
    let seq = p.new_sequence("s", SequenceSettings { width: w, height: h, frame_rate: RATE, ..Default::default() }, 1, 1, None);
    let mut v = p.make_track_item(item, TrackKind::Video, Tick::ZERO, TimeRange::new(Tick::ZERO, RATE.tick_of(frames)), RATE).unwrap();
    v.effects.push(filmcraft_project::find_effect("warp_stabilizer").unwrap().instance());
    p.sequence_mut(seq).unwrap().video_tracks[0].items.push(v);
    let src = Arc::new(Slow { inner: g, reads: AtomicUsize::new(0), delay, watch: Mutex::new(None), samples: Mutex::new(Vec::new()) });
    let mut m = SourceMap::default();
    m.0.insert(item, src.clone());
    (Arc::new(p), seq, m, src)
}

fn settings(name: &str, frames: i64) -> ExportSettings {
    let d = std::env::temp_dir().join(format!("fc-export-analysis-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    ExportSettings {
        format: Format::Mjpeg,
        path: d.join(name).to_string_lossy().into_owned(),
        range: Some(TimeRange::new(Tick::ZERO, RATE.tick_of(frames))),
        ..Default::default()
    }
}

#[test]
fn the_analysis_runs_once_before_the_first_frame_and_its_progress_moves() {
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    filmcraft_render::vfx::clear_stabilizer_cache();
    let n = 150;
    let (p, seq, m, src) = stabilized(n, Duration::from_millis(1));
    let progress = Arc::new(Progress::default());
    *src.watch.lock().unwrap() = Some(progress.clone());
    let started = filmcraft_render::vfx::stabilizer_analyses_started();
    // 16 frames: every frame of the first batches needs the analysis
    let r = export(&p, seq, &settings("once.mov", 16), &m, &progress).unwrap();
    assert_eq!(r.frames, 16);
    assert_eq!(filmcraft_render::vfx::stabilizer_analyses_started() - started, 1, "one analysis for the whole export");
    let reads = src.reads.load(Ordering::SeqCst);
    assert!(reads <= n as usize + 16 + 2, "{reads} frames read: the clip was analysed more than once");
    // the job showed the analysis, moving forward, before any frame was done, and then let it go
    let samples = src.samples.lock().unwrap().clone();
    let analysing: Vec<(f32, u64)> = samples.iter().filter_map(|&(a, d)| a.map(|a| (a, d))).collect();
    assert!(analysing.len() >= n as usize / 2, "progress seen on {} of {} reads", analysing.len(), samples.len());
    assert!(analysing.iter().all(|&(_, done)| done == 0), "the analysis is reported before the first frame");
    assert!(analysing.windows(2).all(|w| w[1].0 >= w[0].0), "the analysis progress never goes back");
    let last = analysing.last().map_or(0.0, |a| a.0);
    assert!(analysing[0].0 < 0.1 && last > 0.8, "from {} to {last}", analysing[0].0);
    assert!(progress.analysing().is_none(), "no analysis shown once the frames are exported");
}

#[test]
fn an_export_reuses_the_analysis_the_editor_made_or_is_making() {
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    // finished in the editor: the monitor drew a frame of the clip
    filmcraft_render::vfx::clear_stabilizer_cache();
    let n = 120;
    let (p, seq, m, src) = stabilized(n, Duration::ZERO);
    let _ = filmcraft_render::render_sequence(&p, seq, RATE.tick_of(10), Default::default(), &m);
    let reads = src.reads.load(Ordering::SeqCst);
    assert!(reads >= n as usize, "the monitor analysed the clip");
    let started = filmcraft_render::vfx::stabilizer_analyses_started();
    export(&p, seq, &settings("reuse.mov", 8), &m, &Progress::default()).unwrap();
    assert_eq!(filmcraft_render::vfx::stabilizer_analyses_started(), started, "the export analysed the clip again");
    let again = src.reads.load(Ordering::SeqCst) - reads;
    assert!(again <= 8 + 2, "{again} frames read for an 8-frame export");

    // still running in the editor, then cancelled there (the playhead moved on): the export joins
    // it, then carries on from where it stopped instead of starting again
    filmcraft_render::vfx::clear_stabilizer_cache();
    let n = 400;
    let (p, seq, m, src) = stabilized(n, Duration::from_millis(4));
    let monitor_cancel = Arc::new(AtomicBool::new(false));
    std::thread::scope(|s| {
        let (pr, mr, flag) = (&p, &m, monitor_cancel.clone());
        s.spawn(move || filmcraft_media::cancel::with_cancel(&flag, || filmcraft_render::render_sequence(pr, seq, RATE.tick_of(5), Default::default(), mr)));
        let t0 = Instant::now();
        while src.reads.load(Ordering::SeqCst) < 100 && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let progress = Arc::new(Progress::default());
        s.spawn({
            let flag = monitor_cancel.clone();
            move || {
                std::thread::sleep(Duration::from_millis(50));
                flag.store(true, Ordering::SeqCst);
            }
        });
        export(&p, seq, &settings("join.mov", 8), &m, &progress).unwrap();
    });
    let reads = src.reads.load(Ordering::SeqCst);
    // one pass over the clip, plus the block in flight when the monitor stopped and the frames
    assert!(reads <= n as usize + 2 * 64 + 8 + 4, "{reads} frames read for a {n}-frame clip: analysed twice");
}

#[test]
fn cancel_stops_an_export_in_the_middle_of_the_analysis() {
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    filmcraft_render::vfx::clear_stabilizer_cache();
    // 20 s at 30 ms a frame: seconds of analysis however many cores read it
    let n = 600;
    let (p, seq, m, src) = stabilized(n, Duration::from_millis(30));
    let progress = Arc::new(Progress::default());
    let (latency, result) = std::thread::scope(|s| {
        let job = s.spawn(|| {
            let r = export(&p, seq, &settings("cancel.mov", 30), &m, &progress);
            (Instant::now(), r)
        });
        let t0 = Instant::now();
        while progress.analysing().is_none_or(|a| a.fraction < 0.05) && t0.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(progress.analysing().is_some(), "the export is analysing");
        let cancelled_at = Instant::now();
        progress.cancel.store(true, Ordering::SeqCst);
        let (ended, r) = job.join().unwrap();
        (ended - cancelled_at, r)
    });
    assert!(matches!(result, Err(ExportError::Cancelled)), "{result:?}");
    eprintln!("cancel latency mid-analysis: {latency:?}");
    assert!(latency < Duration::from_millis(500), "the export took {latency:?} to stop");
    assert!(src.reads.load(Ordering::SeqCst) < n as usize, "the analysis did not run to the end");
}
