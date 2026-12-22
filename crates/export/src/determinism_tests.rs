//! An export depends only on the project and the settings: the same file on every machine, however
//! many cores render it and however the work is cut into steps.

use super::*;
use crate::tests::project;

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("fc-export-det-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name).to_string_lossy().to_string()
}

/// Export on a machine with `threads` cores: `export` renders one frame per core of the pool it
/// runs in.
fn export_with_cores(threads: usize, settings: &ExportSettings) -> Vec<u8> {
    let (p, seq, m) = project();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
    pool.install(|| export(&p, seq, settings, &m, &Progress::default())).unwrap();
    std::fs::read(&settings.path).unwrap()
}

/// Export a step at a time with `batch` frames per step (the web app uses 1).
fn export_stepped(batch: i64, settings: &ExportSettings) -> Vec<u8> {
    let (p, seq, m) = project();
    let prog = Progress::default();
    let mut ex = Exporter::new(p, seq, settings, &prog).unwrap();
    ex.set_batch(batch);
    while !matches!(ex.step(&m, &prog).unwrap(), Step::Done(_)) {}
    std::fs::read(&settings.path).unwrap()
}

#[test]
fn same_file_whatever_the_core_count() {
    // 24 frames: one full interleave group and a partial one
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4"), (Format::Mjpeg, "mov"), (Format::Uncompressed, "mov")] {
        let settings = |name: &str| ExportSettings { format, path: tmp(&format!("{name}.{ext}")), ..Default::default() };
        let reference = export_with_cores(2, &settings(&format!("{}-2", format.id())));
        for threads in [3, 5, 16] {
            let other = export_with_cores(threads, &settings(&format!("{}-{threads}", format.id())));
            assert!(reference == other, "{}: {threads} cores give a different file than 2 cores", format.label());
        }
        for batch in [1, 7] {
            let other = export_stepped(batch, &settings(&format!("{}-b{batch}", format.id())));
            assert!(reference == other, "{}: {batch} frame(s) per step give a different file", format.label());
        }
    }
}

#[test]
fn an_export_adds_up_the_wall_time_of_its_stages() {
    let before: Vec<(Stage, u64)> = stage_times();
    let s = ExportSettings { format: Format::H264, path: tmp("stages.mp4"), ..Default::default() };
    let (p, seq, m) = project();
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let after = stage_times();
    let grew = |stage: Stage| {
        let at = |v: &[(Stage, u64)]| v.iter().find(|(s, _)| *s == stage).map_or(0, |(_, ns)| *ns);
        at(&after) > at(&before)
    };
    // other tests export in parallel, so the counters can only be checked for growth
    for stage in [Stage::Setup, Stage::Render, Stage::Encode, Stage::Convert, Stage::Audio, Stage::Mux, Stage::Finish] {
        assert!(grew(stage), "{} did not grow", stage.name());
    }
    assert_eq!(Stage::ALL.len(), after.len(), "one counter per stage");
}

/// Slice NAL units (types 1 and 5) in a length-prefixed (4-byte) H.264 sample.
fn slices_in(sample: &[u8]) -> usize {
    let (mut n, mut i) = (0, 0);
    while i + 4 <= sample.len() {
        let len = u32::from_be_bytes([sample[i], sample[i + 1], sample[i + 2], sample[i + 3]]) as usize;
        if let Some(&h) = sample.get(i + 4)
            && matches!(h & 0x1f, 1 | 5)
        {
            n += 1;
        }
        i += 4 + len;
    }
    n
}

/// `first_mb_in_slice` of a slice NAL unit: the first Exp-Golomb code after the one-byte header.
fn first_mb_of(nal: &[u8]) -> Option<u32> {
    let mut zeros = 0;
    let mut bits = nal.get(1..)?.iter().flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1));
    while bits.next()? == 0 {
        zeros += 1;
        if zeros > 31 {
            return None;
        }
    }
    let mut v = 1u32;
    for _ in 0..zeros {
        v = (v << 1) | u32::from(bits.next()?);
    }
    Some(v - 1)
}

/// The `first_mb_in_slice` of every slice in a length-prefixed H.264 sample.
fn slice_starts(sample: &[u8]) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= sample.len() {
        let len = u32::from_be_bytes([sample[i], sample[i + 1], sample[i + 2], sample[i + 3]]) as usize;
        if let Some(nal) = sample.get(i + 4..(i + 4 + len).min(sample.len()))
            && nal.first().is_some_and(|h| matches!(h & 0x1f, 1 | 5))
        {
            out.extend(first_mb_of(nal));
        }
        i += 4 + len;
    }
    out
}

#[test]
fn h264_slices_never_exceed_what_hardware_decoders_keep() {
    // 1080p is under the cap and keeps one slice per four macroblock rows
    assert_eq!(encoders::h264_slices(1080), 17);
    for height in [1, 16, 1080, 2048, 2160, 4320, 8640, u32::MAX] {
        let n = encoders::h264_slices(height);
        assert!((1..=encoders::H264_MAX_SLICES).contains(&n), "{height} lines give {n} slices");
    }
    assert!(encoders::h264_slices(4320) >= encoders::h264_slices(2160), "a taller frame never gets fewer slices");
}

#[test]
fn a_2160_line_h264_export_has_at_most_32_slices_covering_the_picture() {
    // 2160 lines = 135 macroblock rows = 34 slices of four rows without the cap (#5668)
    let path = tmp("uhd-height.mp4");
    let s = ExportSettings { format: Format::H264, path: path.clone(), frame_size: Some((64, 2160)), include_audio: false, ..Default::default() };
    let (p, seq, m) = project();
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let file = filmcraft_isobmff::open(bytes.as_slice()).unwrap();
    let vt = file.track_of_kind(filmcraft_isobmff::TrackKind::Video).unwrap();
    assert_eq!(file.tracks[vt].samples.len(), 24);
    for i in 0..file.tracks[vt].samples.len() {
        let sample = file.read_sample(bytes.as_slice(), vt, i).unwrap();
        let starts = slice_starts(&sample);
        assert!(starts.len() <= encoders::H264_MAX_SLICES, "picture {i}: {} slices", starts.len());
        assert_eq!(starts.first(), Some(&0), "picture {i}: the first slice starts at the top");
        assert!(starts.windows(2).all(|w| w[0] < w[1]), "picture {i}: slices start further down one after the other: {starts:?}");
        assert_eq!(slices_in(&sample), starts.len(), "picture {i}: every slice header parsed");
    }
}

#[test]
fn h264_slices_follow_the_frame_size_not_the_cores() {
    // 1024 lines = 64 macroblock rows: one slice per four rows on every machine, also on machines
    // with fewer than 16 cores (the encoder's default caps the slices at the core count)
    let path = tmp("tall.mp4");
    let s = ExportSettings { format: Format::H264, path: path.clone(), frame_size: Some((64, 1024)), include_audio: false, ..Default::default() };
    let (p, seq, m) = project();
    export(&p, seq, &s, &m, &Progress::default()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let file = filmcraft_isobmff::open(bytes.as_slice()).unwrap();
    let vt = file.track_of_kind(filmcraft_isobmff::TrackKind::Video).unwrap();
    assert_eq!(file.tracks[vt].samples.len(), 24);
    for i in 0..file.tracks[vt].samples.len() {
        let sample = file.read_sample(bytes.as_slice(), vt, i).unwrap();
        assert_eq!(slices_in(&sample), 16, "picture {i}");
    }
}

// ---------------------------------------------------------------------------------------------
// rendering the next batch while the current one is encoded (job.rs, "Overlapping render and encode")
// ---------------------------------------------------------------------------------------------

use filmcraft_media::SharedSource;
use filmcraft_render::SourceMap;
use std::sync::atomic::AtomicUsize;

fn pool(threads: usize) -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap()
}

/// Step an export on a pool of `threads` cores with `batch` frames per step, rendering ahead or
/// not; returns the file and how many steps rendered ahead.
fn export_overlapped(threads: usize, batch: i64, overlap: bool, settings: &ExportSettings) -> (Vec<u8>, u64) {
    let (p, seq, m) = project();
    pool(threads).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, settings, &prog).unwrap();
        ex.set_batch(batch);
        ex.set_overlap(overlap);
        while !matches!(ex.step(&m, &prog).unwrap(), Step::Done(_)) {}
        assert_eq!(prog.done.load(Ordering::Relaxed), prog.total.load(Ordering::Relaxed), "every frame is counted once");
        assert_eq!(ex.frames_ahead(), 0, "nothing is left rendered at the end");
        (std::fs::read(&settings.path).unwrap(), ex.overlapped_steps())
    })
}

#[test]
fn rendering_ahead_does_not_change_the_file() {
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4"), (Format::Mjpeg, "mov"), (Format::Uncompressed, "mov")] {
        let settings = |name: &str| ExportSettings { format, path: tmp(&format!("{name}.{ext}")), ..Default::default() };
        let (reference, ahead) = export_overlapped(3, 7, false, &settings(&format!("ov-{}-off", format.id())));
        assert_eq!(ahead, 0, "{}: overlap is off", format.label());
        for (threads, batch) in [(2, 1), (3, 3), (5, 7), (16, 24)] {
            let (other, ahead) = export_overlapped(threads, batch, true, &settings(&format!("ov-{}-{threads}-{batch}", format.id())));
            // 24 frames in one batch (the last case) has nothing to render ahead; the others do
            assert_eq!(ahead > 0, batch < 24, "{}: {ahead} overlapped steps at batch {batch}", format.label());
            assert!(reference == other, "{}: rendering ahead ({threads} cores, {batch} per step) gives a different file", format.label());
        }
    }
}

#[test]
fn rendering_ahead_in_a_two_pass_export() {
    let settings = |name: &str| ExportSettings {
        format: Format::H264,
        path: tmp(name),
        bitrate_mode: BitrateMode::Vbr2Pass,
        bitrate_kbps: 2000,
        include_audio: false,
        ..Default::default()
    };
    let (reference, _) = export_overlapped(3, 5, false, &settings("2pass-off.mp4"));
    let (other, ahead) = export_overlapped(3, 5, true, &settings("2pass-on.mp4"));
    assert!(ahead > 0);
    assert!(reference == other, "two-pass: rendering ahead gives a different file");
    // the whole export, with audio, through `export`: both passes counted once
    let prog = Progress::default();
    let (p, seq, m) = project();
    pool(4).install(|| export(&p, seq, &ExportSettings { include_audio: true, ..settings("2pass-all.mp4") }, &m, &prog)).unwrap();
    assert_eq!(prog.total.load(Ordering::Relaxed), 48);
    assert_eq!(prog.done.load(Ordering::Relaxed), 48);
}

#[test]
fn hdr_with_audio_is_the_same_file_when_the_memory_budget_caps_the_batch() {
    use filmcraft_color::{ColorPipeline, WorkingSpace};
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4")] {
        let run = |name: &str, batch: i64, overlap: bool, budget: Option<u64>| {
            let (p, seq, m) = project();
            let mut p = (*p).clone();
            p.sequence_mut(seq).unwrap().settings.color = ColorPipeline { working: WorkingSpace::Rec2100Pq, ..ColorPipeline::REC709 };
            let p = Arc::new(p);
            let s = ExportSettings { format, path: tmp(&format!("{name}.{ext}")), ..Default::default() };
            pool(3).install(|| {
                let prog = Progress::default();
                let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
                ex.set_batch(batch);
                ex.set_overlap(overlap);
                if let Some(b) = budget {
                    ex.set_budget(b);
                }
                let mut first_ahead = None;
                loop {
                    let step = ex.step(&m, &prog).unwrap();
                    first_ahead.get_or_insert(ex.frames_ahead());
                    if matches!(step, Step::Done(_)) {
                        break;
                    }
                }
                (std::fs::read(&s.path).unwrap(), first_ahead.unwrap_or(0))
            })
        };
        let (reference, _) = run(&format!("hdrcap-{}-ref", format.id()), 16, false, None);
        // 320 x 180 HDR frames are 691 200 bytes: a budget of six of them lets two batches of three be in
        // flight, so a batch of 16 is cut to 3 and the interleave cut at frame 16 falls in a prefetched batch
        let budget = 6 * frame_bytes_for_test();
        let (capped, ahead) = run(&format!("hdrcap-{}-3", format.id()), 16, true, Some(budget));
        assert_eq!(ahead, 3, "{}: the batch was not capped to 3", format.label());
        assert!(reference == capped, "{}: a capped HDR batch gives a different file", format.label());
        let (one, ahead) = run(&format!("hdrcap-{}-1", format.id()), 16, true, Some(1));
        assert_eq!(ahead, 1);
        assert!(reference == one, "{}: one-frame HDR batches give a different file", format.label());
        let (full, ahead) = run(&format!("hdrcap-{}-16", format.id()), 16, true, None);
        assert_eq!(ahead, 8, "{}: 24 frames in batches of 16 leave 8 ahead", format.label());
        assert!(reference == full, "{}: an uncapped HDR batch gives a different file", format.label());
    }
}

/// Bytes of one HDR frame of the test project (320 x 180, three f32 per pixel).
fn frame_bytes_for_test() -> u64 {
    320 * 180 * 12
}

/// A provider that answers like an asynchronous (web) reader whose bytes have not arrived yet for
/// the calls numbered in `loading` (marks pending, offers no source), and can be told to panic.
struct Flaky<'a> {
    inner: &'a SourceMap,
    calls: AtomicUsize,
    loading: std::ops::Range<usize>,
    panic_from: AtomicUsize,
}

impl<'a> Flaky<'a> {
    fn new(inner: &'a SourceMap, loading: std::ops::Range<usize>) -> Self {
        Self { inner, calls: AtomicUsize::new(0), loading, panic_from: AtomicUsize::new(usize::MAX) }
    }
}

impl SourceProvider for Flaky<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n >= self.panic_from.load(Ordering::SeqCst) {
            panic!("a source blew up (test)");
        }
        if self.loading.contains(&n) {
            filmcraft_media::pending::mark();
            return None;
        }
        self.inner.source(item)
    }
}

#[test]
fn a_batch_rendered_ahead_with_missing_media_is_never_encoded() {
    let settings = |name: &str| ExportSettings { format: Format::Mjpeg, path: tmp(name), include_audio: false, ..Default::default() };
    let (reference, _) = export_overlapped(3, 3, false, &settings("pending-ref.mov"));
    let (p, seq, m) = project();
    let flaky = Flaky::new(&m, 5..70);
    let s = settings("pending.mov");
    let pendings = pool(3).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
        ex.set_batch(3);
        let mut pendings = 0;
        for _ in 0..1000 {
            match ex.step(&flaky, &prog).unwrap() {
                Step::Done(_) => {
                    assert_eq!(prog.done.load(Ordering::Relaxed), 24);
                    return pendings;
                }
                Step::Pending => {
                    pendings += 1;
                    // the batch that was not complete is not kept for the next step
                    assert_eq!(ex.frames_ahead(), 0);
                }
                Step::Progress => {}
            }
        }
        panic!("the export did not finish");
    });
    assert!(pendings > 0, "the missing media was never noticed");
    // a frame drawn without its media would be black, not the red of the matte
    assert!(std::fs::read(&s.path).unwrap() == reference, "frames rendered without their media were encoded");
}

#[test]
fn cancelling_drops_the_batch_rendered_ahead() {
    let s = ExportSettings { format: Format::Mjpeg, path: tmp("cancel.mov"), ..Default::default() };
    let (p, seq, m) = project();
    pool(3).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
        ex.set_batch(4);
        assert!(matches!(ex.step(&m, &prog).unwrap(), Step::Progress));
        assert_eq!(ex.frames_ahead(), 4, "the second batch was rendered while the first was encoded");
        assert_eq!(prog.done.load(Ordering::Relaxed), 4);
        prog.cancel.store(true, Ordering::Relaxed);
        assert!(matches!(ex.step(&m, &prog), Err(ExportError::Cancelled)));
        assert_eq!(ex.frames_ahead(), 0);
        assert_eq!(prog.done.load(Ordering::Relaxed), 4, "nothing more was encoded");
    });
}

#[test]
fn a_panic_while_rendering_ahead_is_an_error() {
    let s = ExportSettings { format: Format::Mjpeg, path: tmp("panic.mov"), include_audio: false, ..Default::default() };
    let (p, seq, m) = project();
    let flaky = Flaky::new(&m, 0..0);
    pool(3).install(|| {
        let prog = Progress::default();
        let mut ex = Exporter::new(p, seq, &s, &prog).unwrap();
        ex.set_batch(4);
        assert!(matches!(ex.step(&flaky, &prog).unwrap(), Step::Progress));
        // the batch rendered ahead during the next step is the one that panics
        flaky.panic_from.store(flaky.calls.load(Ordering::SeqCst), Ordering::SeqCst);
        let r = ex.step(&flaky, &prog);
        assert!(matches!(r, Err(ExportError::Encode(_))), "{:?}", r.map(|_| ()));
    });
}

// ------------------------------------------------------------------ max_threads

/// A provider that notes how many threads the pool it is asked on has, and which threads ask.
struct Noting<'a> {
    inner: &'a SourceMap,
    most: AtomicUsize,
    threads: std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>,
}

impl<'a> Noting<'a> {
    fn new(inner: &'a SourceMap) -> Self {
        Self { inner, most: AtomicUsize::new(0), threads: Default::default() }
    }
}

impl SourceProvider for Noting<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        self.most.fetch_max(rayon::current_num_threads(), Ordering::SeqCst);
        self.threads.lock().unwrap().insert(std::thread::current().id());
        self.inner.source(item)
    }
}

/// Export the test project from a pool of `outer` threads with `max_threads` set, and report the
/// biggest pool a frame was asked on and how many different threads asked.
fn threads_used(outer: usize, max_threads: u32, name: &str) -> (usize, usize) {
    let (p, seq, m) = project();
    let noting = Noting::new(&m);
    let settings = ExportSettings { format: Format::Mjpeg, path: tmp(name), include_audio: false, max_threads, ..Default::default() };
    pool(outer).install(|| export(&p, seq, &settings, &noting, &Progress::default())).unwrap();
    (noting.most.load(Ordering::SeqCst), noting.threads.lock().unwrap().len())
}

#[test]
fn max_threads_caps_the_threads_an_export_runs_on() {
    // uncapped, it renders on the pool it is called in
    let (most, threads) = threads_used(8, 0, "cap-0.mov");
    assert_eq!(most, 8);
    assert!(threads > 3, "{threads} threads asked for frames: the uncapped export should have used several");
    // capped, on a pool of that size
    for cap in [1u32, 3] {
        let (most, threads) = threads_used(8, cap, &format!("cap-{cap}.mov"));
        assert_eq!(most, cap as usize, "cap {cap}");
        assert!(threads <= cap as usize, "cap {cap}: {threads} threads asked for frames");
    }
}

#[test]
fn max_threads_never_adds_threads() {
    // a cap at or above the pool the export is called in changes nothing
    assert_eq!(threads_used(4, 4, "cap-same.mov").0, 4);
    assert_eq!(threads_used(4, 100, "cap-large.mov").0, 4);
}

#[test]
fn max_threads_does_not_change_the_file() {
    for (format, ext) in [(Format::ProRes, "mov"), (Format::H264, "mp4"), (Format::Mjpeg, "mov")] {
        let settings = |name: &str, max_threads: u32| ExportSettings { format, path: tmp(&format!("{name}.{ext}")), max_threads, ..Default::default() };
        let reference = export_with_cores(5, &settings(&format!("{}-uncapped", format.id()), 0));
        for cap in [1u32, 3] {
            let capped = export_with_cores(5, &settings(&format!("{}-cap{cap}", format.id()), cap));
            assert!(reference == capped, "{}: a cap of {cap} thread(s) gives a different file", format.label());
        }
    }
}

#[test]
fn own_threads_are_a_pool_of_their_own() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let (n, name) = on_own_threads(0, || (rayon::current_num_threads(), std::thread::current().name().map(str::to_owned)));
    assert_eq!(n, cores, "one thread per core unless asked");
    assert!(name.as_deref().is_some_and(|n| n.starts_with("filmcraft-export-")), "{name:?}");
    assert_eq!(on_own_threads(2, rayon::current_num_threads), 2.min(cores));
    assert_eq!(on_own_threads(u32::MAX, rayon::current_num_threads), cores, "never more threads than cores");
}

/// Two background jobs at once (an export and Render Previews) split the cores: each made a pool of
/// one thread per core, so together they ran twice as many threads as there are cores.
#[test]
fn background_jobs_share_one_pool() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    // a pool per job would run every job on a thread never seen before
    let threads: std::collections::HashSet<_> = (0..=cores).map(|_| on_own_threads(0, || std::thread::current().id())).collect();
    assert!(threads.len() <= cores, "{} threads for {} jobs on {cores} cores", threads.len(), cores + 1);
    let together = std::thread::scope(|s| {
        let jobs: Vec<_> = (0..2).map(|_| s.spawn(|| on_own_threads(0, rayon::current_num_threads))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect::<Vec<_>>()
    });
    assert_eq!(together, vec![cores, cores], "both jobs on the same pool of one thread per core");
}

/// A shared pool that could not be made (no threads to be had) was remembered as none for good, so
/// every later background job rendered on the global pool beside the monitors.
#[test]
fn a_shared_pool_that_could_not_be_made_is_tried_again() {
    let slot = std::sync::Mutex::new(None);
    assert_eq!(crate::run::made_once(&slot, || None::<u32>), None);
    assert_eq!(crate::run::made_once(&slot, || Some(7)).as_deref(), Some(&7), "tried again");
    assert_eq!(crate::run::made_once(&slot, || Some(8)).as_deref(), Some(&7), "made once it worked");
}

/// How long a test waits for something that always happens when jobs share the pool as they should:
/// only a failure runs into it.
const STUCK: std::time::Duration = std::time::Duration::from_secs(30);

/// Two threads, as a background job's pool.
fn two_threads() -> crate::run::Threads {
    crate::run::Threads::Pool(Arc::new(pool(2)))
}

/// The red matte of [`project`]. Its first frame waits until another thread draws the second, and
/// the second waits until `newer_started`: one thread of the export then waits for the other inside
/// the export, when the newer job arrives.
struct Held {
    red: filmcraft_media::SharedSource,
    second_drawn: (std::sync::Mutex<bool>, std::sync::Condvar),
    newer_started: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

fn raise((flag, cv): &(std::sync::Mutex<bool>, std::sync::Condvar)) {
    *flag.lock().unwrap() = true;
    cv.notify_all();
}

/// Whether the flag was raised before [`STUCK`].
fn raised((flag, cv): &(std::sync::Mutex<bool>, std::sync::Condvar)) -> bool {
    *cv.wait_timeout_while(flag.lock().unwrap(), STUCK, |up| !*up).unwrap().0
}

impl filmcraft_media::MediaSource for Held {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.red.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        match FrameRate::FPS_24.frame_at(req.time) {
            0 => assert!(raised(&self.second_drawn), "no other thread drew the second frame"),
            1 => {
                raise(&self.second_drawn);
                assert!(raised(&self.newer_started), "the newer job did not start");
            }
            _ => {}
        }
        self.red.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.red.audio(start, frames, sample_rate)
    }
}

/// With two background jobs, the older export stood still until the newer one had finished: the
/// newer job was queued on the shared pool as a whole, and a thread waiting inside the older export
/// took it and ran it to its end. Here the newer job is hours long and ends only when the test ends
/// it, so the older one finishes only when it advances beside the newer.
#[test]
fn an_older_export_finishes_while_a_newer_one_runs() {
    let loudness = |settings: ExportSettings| {
        let mut settings = settings;
        settings.effects.loudness.enabled = true;
        settings
    };
    let video = |format| ExportSettings { format, ..Default::default() };
    let newer_jobs = [
        ("video", video(Format::Mjpeg)),
        ("loudness", loudness(video(Format::Mjpeg))),
        ("stills", video(Format::JpegSequence)),
        ("wav", video(Format::Wav)),
        ("aac", video(Format::Aac)),
        ("mp3", video(Format::Mp3)),
    ];
    for (name, newer) in newer_jobs {
        let threads = two_threads();
        let (p, seq, m) = project();
        let started = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let red = p.sequence(seq).unwrap().video_tracks[0].items[0].item;
        let held = Arc::new(Held { red: m.source(red).unwrap(), second_drawn: Default::default(), newer_started: started.clone() });
        let older_sources = |id: ItemId| if id == red { Some(held.clone() as filmcraft_media::SharedSource) } else { m.source(id) };
        let newer_sources = |id: ItemId| {
            raise(&started);
            m.source(id)
        };
        let dir = std::path::PathBuf::from(tmp(&format!("newer-{name}")));
        std::fs::create_dir_all(&dir).unwrap();
        let older = ExportSettings { format: Format::Mjpeg, path: tmp(&format!("older-{name}.mov")), ..Default::default() };
        let hours = TimeRange::new(Tick::ZERO, Tick(10 * 3600 * filmcraft_time::TICKS_PER_SECOND));
        let newer = ExportSettings { path: dir.join("newer").to_string_lossy().to_string(), range: Some(hours), ..newer };
        let (older_progress, newer_progress) = (Progress::default(), Progress::default());
        let (done, finished) = std::sync::mpsc::channel();
        let (in_time, older_result, newer_result) = std::thread::scope(|s| {
            let a = s.spawn(|| {
                let r = crate::run::export_on(&threads, &p, seq, &older, &older_sources, &older_progress);
                let _ = done.send(());
                r
            });
            assert!(raised(&held.second_drawn), "{name}: the older export did not start");
            let b = s.spawn(|| crate::run::export_on(&threads, &p, seq, &newer, &newer_sources, &newer_progress));
            let in_time = finished.recv_timeout(STUCK).is_ok();
            newer_progress.cancel.store(true, Ordering::SeqCst);
            (in_time, a.join().unwrap(), b.join().unwrap())
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(in_time, "{name}: the older export waited for the newer one to end");
        assert_eq!(older_result.unwrap().frames, 24, "{name}");
        assert!(matches!(newer_result, Err(ExportError::Cancelled)), "{name}: {newer_result:?}");
    }
}

/// Work handed to a pool piece by piece gives the file of an export that runs on it whole, on one
/// thread too.
#[test]
fn an_export_in_the_background_writes_the_same_file() {
    let (p, seq, m) = project();
    for (format, ext) in
        [(Format::H264, "mp4"), (Format::Mjpeg, "mov"), (Format::Gif, "gif"), (Format::Flac, "flac"), (Format::Aac, "m4a"), (Format::Mp3, "mp3")]
    {
        for loudness in [false, true] {
            let mut settings = ExportSettings { format, path: tmp(&format!("whole-{loudness}.{ext}")), ..Default::default() };
            settings.effects.loudness.enabled = loudness;
            let whole = export_with_cores(3, &settings);
            for max_threads in [0, 1, 2] {
                let settings = ExportSettings { path: tmp(&format!("pieces-{loudness}-{max_threads}.{ext}")), max_threads, ..settings.clone() };
                crate::export_in_background(&p, seq, &settings, &m, &Progress::default()).unwrap();
                assert!(std::fs::read(&settings.path).unwrap() == whole, "{} on {max_threads} thread(s), loudness {loudness}", format.label());
            }
        }
    }
}

#[test]
fn a_panic_in_a_background_piece_reaches_the_job_and_leaves_the_pool_working() {
    let threads = two_threads();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| threads.run(|| panic!("a piece panics (expected)"))));
    assert!(caught.is_err());
    assert_eq!(threads.run(rayon::current_num_threads), 2);
}

#[test]
fn a_background_piece_hands_its_pending_flag_to_the_job() {
    let threads = two_threads();
    threads.run(filmcraft_media::pending::mark);
    assert!(filmcraft_media::pending::take(), "the piece read media that was still loading");
    threads.run(|| ());
    assert!(!filmcraft_media::pending::take());
}

#[test]
fn own_threads_run_the_background_hook_as_they_start() {
    static STARTED: std::sync::Mutex<Vec<std::thread::ThreadId>> = std::sync::Mutex::new(Vec::new());
    fn note() {
        STARTED.lock().unwrap().push(std::thread::current().id());
    }
    // a capped job makes its pool now, after the hook is in; the shared pool may have been made by
    // another test before it
    if std::thread::available_parallelism().map_or(1, |n| n.get()) < 2 {
        return;
    }
    crate::register_background_thread_start(note);
    let workers: std::collections::HashSet<_> = on_own_threads(1, || (0..64).into_par_iter().map(|_| std::thread::current().id()).collect());
    let started = STARTED.lock().unwrap();
    assert!(!workers.is_empty() && workers.iter().all(|w| started.contains(w)), "every thread of the pool ran the hook");
    assert!(!started.contains(&std::thread::current().id()), "the calling thread keeps its priority");
}

#[test]
fn max_threads_is_a_setting_of_the_json_interface() {
    let s: ExportSettings = serde_json::from_str(r#"{"format":"mjpeg","maxThreads":2}"#).unwrap();
    assert_eq!(s.max_threads, 2);
    assert_eq!(ExportSettings::default().max_threads, 0, "all cores unless asked");
    assert_eq!(serde_json::to_value(&s).unwrap()["maxThreads"], serde_json::json!(2));
}
