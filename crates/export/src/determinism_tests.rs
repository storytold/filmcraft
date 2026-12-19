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

/// A source that defers its first audio read (a web reader whose bytes are still loading),
/// then serves the real source.
struct DefersFirstAudio {
    inner: SharedSource,
    deferred: Arc<std::sync::atomic::AtomicBool>,
}

impl filmcraft_media::MediaSource for DefersFirstAudio {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.inner.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.audio_stream(0, start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        if !self.deferred.swap(true, Ordering::SeqCst) {
            filmcraft_media::pending::mark();
            return Err(filmcraft_media::MediaError::Decode("media data is still loading".into()));
        }
        self.inner.audio_stream(stream, start, frames, sample_rate)
    }
}

struct DefersFirstAudioProvider<'a> {
    inner: &'a SourceMap,
    deferred: Arc<std::sync::atomic::AtomicBool>,
}

impl SourceProvider for DefersFirstAudioProvider<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        let deferred = self.deferred.clone();
        self.inner.source(item).map(|s| Arc::new(DefersFirstAudio { inner: s, deferred }) as SharedSource)
    }
}

/// A deferred read in one measurement chunk must not be measured as silence just because the
/// next chunk's successful read clears the pending flag: the measurement is discarded and
/// retried, and the final file equals one measured without any deferral.
#[test]
fn a_deferred_measurement_chunk_is_retried_not_measured_as_silence() {
    let settings = |name: &str| ExportSettings {
        format: Format::H264,
        path: tmp(name),
        effects: ExportEffects { loudness: LoudnessNormalization { enabled: true, target_lufs: -14.0, ..Default::default() }, ..Default::default() },
        ..Default::default()
    };
    // two seconds of audio: the measurement reads two one-second chunks
    let (p, seq, m) = project();
    let mut p = Arc::unwrap_or_clone(p);
    for it in p.sequence_mut(seq).unwrap().audio_tracks[0].items.iter_mut() {
        it.duration = Tick(2 * filmcraft_time::TICKS_PER_SECOND);
    }
    let p = Arc::new(p);
    let run = |provider: &dyn SourceProvider, s: &ExportSettings| -> (Vec<u8>, usize) {
        pool(3).install(|| {
            let prog = Progress::default();
            let mut ex = Exporter::new(p.clone(), seq, s, &prog).unwrap();
            let mut pendings = 0;
            for _ in 0..1000 {
                match ex.step(provider, &prog).unwrap() {
                    Step::Done(_) => return (std::fs::read(&s.path).unwrap(), pendings),
                    Step::Pending => pendings += 1,
                    Step::Progress => {}
                }
            }
            panic!("the export did not finish");
        })
    };
    let (reference, _) = run(&m, &settings("measure-ref.mp4"));
    let deferred = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let provider = DefersFirstAudioProvider { inner: &m, deferred };
    let (other, pendings) = run(&provider, &settings("measure-pending.mp4"));
    assert!(pendings > 0, "the deferred measurement was never noticed");
    assert!(other == reference, "a chunk deferred during measurement was accepted as silence");
}

/// A source that defers one audio read: the `at`-th read (0-based) of the export
/// (a web reader whose bytes arrive late), then serves the real source.
struct DefersAtSample {
    inner: SharedSource,
    at: usize,
    reads: Arc<AtomicUsize>,
    deferred: Arc<std::sync::atomic::AtomicBool>,
}

impl filmcraft_media::MediaSource for DefersAtSample {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        self.inner.video_frame(req)
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        self.audio_stream(0, start, frames, sample_rate)
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        let n = self.reads.fetch_add(1, Ordering::SeqCst);
        if n == self.at && !self.deferred.swap(true, Ordering::SeqCst) {
            filmcraft_media::pending::mark();
            return Err(filmcraft_media::MediaError::Decode("media data is still loading".into()));
        }
        self.inner.audio_stream(stream, start, frames, sample_rate)
    }
}

struct DefersAtSampleProvider<'a> {
    inner: &'a SourceMap,
    at: usize,
    reads: Arc<AtomicUsize>,
    deferred: Arc<std::sync::atomic::AtomicBool>,
    wrapped: std::sync::Mutex<std::collections::HashMap<ItemId, SharedSource>>,
}

impl SourceProvider for DefersAtSampleProvider<'_> {
    fn source(&self, item: ItemId) -> Option<SharedSource> {
        // the same wrapper Arc every time, like a real pool: the mixer's chain and stretch
        // caches key on source identity, and a fresh wrapper per call would rebuild them
        // every pull regardless of any deferral
        let mut wrapped = self.wrapped.lock().unwrap();
        if let Some(s) = wrapped.get(&item) {
            return Some(s.clone());
        }
        let s = self
            .inner
            .source(item)
            .map(|inner| Arc::new(DefersAtSample { inner, at: self.at, reads: self.reads.clone(), deferred: self.deferred.clone() }) as SharedSource)?;
        wrapped.insert(item, s.clone());
        Some(s)
    }
}

/// A pull that defers part-way through a batch must not rewind the pulls before it: their
/// audio is encoded and the mixer graph state they advanced stays advanced. Rewinding the
/// whole batch would discard that state, and the retry would rebuild the graph from a
/// pre-roll of at most 3 s — audible here, where the reverb's decay asks for 8 s.
#[test]
fn a_deferred_pull_mid_batch_keeps_the_mixer_state_from_earlier_pulls() {
    let (p, seq, mut m) = project();
    let mut p = Arc::unwrap_or_clone(p);
    // a six-second tone to feed the reverb (the test project's tone source lasts only 2 s,
    // and reads past a clip's media stop instead of returning silence)
    let tone_item = p.sequence(seq).unwrap().audio_tracks[0].items[0].item;
    if let Some(filmcraft_project::ItemKind::Media(mclip)) = p.item_mut(tone_item).map(|it| &mut it.kind) {
        mclip.info.duration = Tick(6 * filmcraft_time::TICKS_PER_SECOND);
    }
    m.0.insert(
        tone_item,
        Arc::new(filmcraft_media::generators::GeneratorSource::new(
            filmcraft_media::Generator::Tone { hz: 440.0, db: -6.0 },
            320,
            180,
            FrameRate::FPS_24,
            Tick(6 * filmcraft_time::TICKS_PER_SECOND),
        )) as SharedSource,
    );
    for t in &mut p.sequence_mut(seq).unwrap().video_tracks {
        for it in &mut t.items {
            it.duration = Tick(6 * filmcraft_time::TICKS_PER_SECOND);
        }
    }
    let mut reverb = filmcraft_project::find_effect("studio_reverb").unwrap().instance();
    reverb.param_mut("decay").unwrap().value = filmcraft_project::ParamValue::Float(100.0);
    for t in &mut p.sequence_mut(seq).unwrap().audio_tracks {
        for it in &mut t.items {
            it.duration = Tick(6 * filmcraft_time::TICKS_PER_SECOND);
            it.effects.push(reverb.clone());
        }
    }
    let p = Arc::new(p);
    let settings = |name: &str| ExportSettings {
        format: Format::Mjpeg,
        path: tmp(name),
        range: Some(TimeRange::new(Tick::ZERO, Tick(6 * filmcraft_time::TICKS_PER_SECOND))),
        ..Default::default()
    };
    let run = |provider: &dyn SourceProvider, s: &ExportSettings| -> Vec<u8> {
        pool(2).install(|| {
            let prog = Progress::default();
            let mut ex = Exporter::new(p.clone(), seq, s, &prog).unwrap();
            ex.set_batch(48);
            ex.set_overlap(false);
            for _ in 0..1000 {
                match ex.step(provider, &prog).unwrap() {
                    Step::Done(_) => return std::fs::read(&s.path).unwrap(),
                    Step::Pending | Step::Progress => {}
                }
            }
            panic!("the export did not finish");
        })
    };
    let reference = run(&m, &settings("midbatch-ref.mov"));
    // the eighth leaf read (index 7) is the second pull of the third 48-frame batch: one
    // 32 000-sample read per pull, cuts at 4.67 s and 5.33 s, so the batch's first pull has
    // already advanced the graph (past the 3 s pre-roll cap) when the defer lands
    let deferred = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let provider = DefersAtSampleProvider {
        inner: &m,
        at: 7,
        reads: Arc::new(AtomicUsize::new(0)),
        deferred: deferred.clone(),
        wrapped: std::sync::Mutex::new(Default::default()),
    };
    let other = run(&provider, &settings("midbatch-deferred.mov"));
    assert!(deferred.load(Ordering::SeqCst), "the deferred read never happened");
    assert!(other == reference, "the retry after a mid-batch deferral rebuilt the effect state");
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
