//! The waveform of a clip opened in a monitor, of sounds whose files are slow to open or long to read: the interface
//! does not wait for them, and the monitor shows what there is as soon as it is there.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use egui::Context;
use filmcraft_engine::Session;
use filmcraft_frame::AudioBuffer;
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaKind, MediaSource, SharedSource};
use filmcraft_project::{FileRecord, ItemId, ItemKind, Label, MediaRef};
use filmcraft_time::{TICKS_PER_SECOND, Tick};

use super::{ASKED_LANES, QueueOptions, pump_peaks, request_peaks};
use crate::FilmcraftApp;

/// How long a test waits for something to show, or a closed gate holds a job, before it gives up.
const PATIENCE: Duration = Duration::from_secs(60);

/// Seconds in a day.
const DAY: i64 = 24 * 3600;

/// Holds back who passes it while it is closed, as it is at first.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn set(&self, open: bool) {
        *self.open.lock().unwrap() = open;
        self.changed.notify_all();
    }

    fn pass(&self) {
        let open = self.open.lock().unwrap();
        drop(self.changed.wait_timeout_while(open, PATIENCE, |open| !*open).unwrap());
    }
}

/// A sound file: `opening` holds back its open, and `reading` its samples from `free` on.
struct File {
    name: String,
    info: MediaInfo,
    opening: Gate,
    reading: Gate,
    free: i64,
    /// How long each read takes: a day-long sound is not read to its end while a test runs.
    pace: Duration,
    reached: AtomicBool,
    /// How many reads began at its first sample.
    reads: AtomicUsize,
    /// The test is over: nothing more is read.
    over: AtomicBool,
    /// The threads that opened it.
    opened_on: Mutex<Vec<ThreadId>>,
}

struct Handle(Arc<File>);

impl MediaSource for Handle {
    fn info(&self) -> &MediaInfo {
        &self.0.info
    }
    fn video_frame(&self, _: FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
        Err(MediaError::NoStream("video"))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        let file = &self.0;
        if file.over.load(Ordering::SeqCst) {
            return Err(MediaError::Decode("the test is over".into()));
        }
        if start == 0 {
            file.reads.fetch_add(1, Ordering::SeqCst);
        }
        std::thread::sleep(file.pace);
        if start >= file.free {
            file.reached.store(true, Ordering::SeqCst);
            file.reading.pass();
        }
        Ok(AudioBuffer { sample_rate, channels: vec![vec![0.5; frames]] })
    }
    fn audio_stream(&self, _: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        self.audio(start, frames, sample_rate)
    }
}

/// The files of the tests that run now: an opener is a plain function, so it finds them here by name.
static FILES: Mutex<Vec<Arc<File>>> = Mutex::new(Vec::new());
static NAMES: AtomicUsize = AtomicUsize::new(0);

fn open_test_file(name: &str, _: Arc<[u8]>) -> Option<Result<SharedSource, MediaError>> {
    let file = FILES.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|f| f.name == name).cloned()?;
    file.opened_on.lock().unwrap().push(std::thread::current().id());
    file.opening.pass();
    Some(Ok(Arc::new(Handle(file))))
}

/// A project over files in a folder of its own.
struct Bench {
    dir: tempfile::TempDir,
    ctx: Context,
    app: FilmcraftApp,
    files: Vec<Arc<File>>,
}

impl Bench {
    fn new() -> Self {
        let (dir, ctx) = (tempfile::tempdir().unwrap(), Context::default());
        // with threads for its jobs, as the app has
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::ThreadJobs))
            .install(&ctx);
        let mut session = Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        session.media.register_opener(open_test_file);
        let mut app = FilmcraftApp::new(session, &ctx);
        pump_peaks(&mut app, &ctx);
        Bench { dir, ctx, app, files: Vec::new() }
    }

    /// A sound of `seconds`, not opened yet: all of it can be read, or only what lies before `free` seconds until its
    /// `reading` gate opens. Its `opening` gate is open.
    fn sound(&mut self, seconds: i64, free: Option<i64>) -> (ItemId, Arc<File>) {
        let name = format!("{}.testsound", NAMES.fetch_add(1, Ordering::SeqCst));
        let path = self.dir.path().join(&name);
        std::fs::write(&path, &name).unwrap();
        let info = MediaInfo {
            name: name.clone(),
            kind: MediaKind::AudioOnly,
            duration: Tick(seconds * TICKS_PER_SECOND),
            video: None,
            audio_streams: vec![AudioStreamInfo { sample_rate: 48_000, channels: 1, codec: "PCM".into(), bits_per_sample: Some(16) }],
            container: "WAV".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        let file = Arc::new(File {
            name: name.clone(),
            info: info.clone(),
            opening: Gate::default(),
            reading: Gate::default(),
            free: free.map_or(i64::MAX, |s| s * 48_000),
            pace: Duration::from_millis(if seconds >= DAY { 20 } else { 0 }),
            reached: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
            over: AtomicBool::new(false),
            opened_on: Mutex::default(),
        });
        file.opening.set(true);
        FILES.lock().unwrap_or_else(PoisonError::into_inner).push(file.clone());
        self.files.push(file.clone());
        let project = Arc::make_mut(&mut self.app.session.project);
        let mut media = project
            .items
            .values()
            .find_map(|i| match &i.kind {
                ItemKind::Media(m) if m.info.has_audio() => Some(m.clone()),
                _ => None,
            })
            .expect("the demo has a sound");
        (media.media, media.info) = (MediaRef::File { path: path.to_string_lossy().into_owned() }, info);
        (media.identity, media.last_read) = (None, None);
        (project.add_item(&name, Label::Iris, ItemKind::Media(media), None), file)
    }

    /// What the Timeline's painter asks for.
    fn timeline(&self, item: ItemId) -> Option<usize> {
        self.app.tl.peaks.request(&self.app, Some(&self.ctx), item, 0).map(|p| p.len())
    }

    /// The peaks a monitor shows of `item` at this moment.
    fn monitor(&mut self, item: ItemId) -> Option<usize> {
        request_peaks(&mut self.app, &self.ctx, item, 0).map(|(list, _)| list.len())
    }

    /// Whether what a monitor shows of `item` at this moment is a part of a waveform that is still being made.
    fn partial(&mut self, item: ItemId) -> bool {
        request_peaks(&mut self.app, &self.ctx, item, 0).is_some_and(|(_, whole)| !whole)
    }

    /// Runs passes of the monitor showing `item` until `until` likes what it shows.
    fn monitor_until(&mut self, item: ItemId, what: &str, until: impl Fn(usize) -> bool) -> usize {
        let start = Instant::now();
        loop {
            if let Some(shown) = self.monitor(item).filter(|shown| until(*shown)) {
                return shown;
            }
            assert!(start.elapsed() < PATIENCE / 2, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Bench {
    /// Lets go of every job, also when the test failed.
    fn drop(&mut self) {
        for file in &self.files {
            file.over.store(true, Ordering::SeqCst);
            file.opening.set(true);
            file.reading.set(true);
        }
        FILES.lock().unwrap_or_else(PoisonError::into_inner).retain(|f| !self.files.iter().any(|mine| Arc::ptr_eq(f, mine)));
    }
}

/// The peaks of `seconds` of sound.
fn peaks_of(seconds: usize) -> usize {
    (seconds * 48_000).div_ceil(256)
}

/// Waits until `file` is read up to the gate that holds it.
fn wait_for_the_read(file: &File) {
    let start = Instant::now();
    while !file.reached.load(Ordering::SeqCst) {
        assert!(start.elapsed() < PATIENCE / 2, "the premise: the read is under way");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_monitor_opens_a_sound_file_away_from_the_interface() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(2, None);
    bench.monitor_until(item, "the monitor shows the sound", |shown| shown == peaks_of(2));
    let opened_on = file.opened_on.lock().unwrap();
    assert!(!opened_on.is_empty(), "the premise: the file was opened");
    assert!(!opened_on.contains(&std::thread::current().id()), "no pass of the interface opened the file");
}

/// The whole interface, with the clip opened in the Source monitor: no panel opens its file in a pass.
#[test]
fn the_interface_does_not_open_the_file_of_a_clip_opened_in_the_source_monitor() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(2, None);
    let session = std::mem::take(&mut bench.app.session);
    let mut harness = egui_kittest::Harness::builder().with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        FilmcraftApp::new(session, &cc.egui_ctx)
    });
    harness.step();
    harness.state_mut().session.execute("source.open", serde_json::json!({"item": item.0})).unwrap();
    let start = Instant::now();
    while harness.state().tl.peaks.get((item, 0)).is_none() {
        harness.step();
        assert!(start.elapsed() < PATIENCE / 2, "the Source monitor's waveform is made");
        std::thread::sleep(Duration::from_millis(1));
    }
    let opened_on = file.opened_on.lock().unwrap();
    assert!(!opened_on.is_empty(), "the premise: the file was opened");
    assert!(!opened_on.contains(&std::thread::current().id()), "no pass of the interface opened the file");
}

/// Whether `shape` draws `words`.
fn draws(shape: &egui::Shape, words: &str) -> bool {
    match shape {
        egui::Shape::Text(text) => text.galley.text() == words,
        egui::Shape::Vec(shapes) => shapes.iter().any(|shape| draws(shape, words)),
        _ => false,
    }
}

/// What is not read yet looks like silence: the Source monitor says that its waveform is still being made until all of
/// it is there.
#[test]
fn the_source_monitor_says_a_waveform_is_still_being_made_until_it_is_whole() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(40, Some(20));
    let session = std::mem::take(&mut bench.app.session);
    let mut harness = egui_kittest::Harness::builder().with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        FilmcraftApp::new(session, &cc.egui_ctx)
    });
    harness.step();
    harness.state_mut().session.execute("source.open", serde_json::json!({"item": item.0})).unwrap();
    let start = Instant::now();
    while !file.reached.load(Ordering::SeqCst) {
        harness.step();
        assert!(start.elapsed() < PATIENCE / 2, "the premise: the read is under way");
        std::thread::sleep(Duration::from_millis(1));
    }
    let says = |harness: &egui_kittest::Harness<'_, FilmcraftApp>| harness.output().shapes.iter().any(|s| draws(&s.shape, "Generating waveform…"));
    // the part that was read is on show now
    harness.step();
    harness.step();
    assert!(says(&harness), "the rest is not read yet");
    file.reading.set(true);
    while harness.state().tl.peaks.get((item, 0)).is_none() {
        harness.step();
        assert!(start.elapsed() < PATIENCE / 2, "the whole waveform is kept");
        std::thread::sleep(Duration::from_millis(1));
    }
    harness.step();
    assert!(!says(&harness), "the whole waveform is there");
}

#[test]
fn a_waveform_stays_on_show_while_its_file_is_opened_again() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(2, None);
    bench.monitor_until(item, "the monitor shows the sound", |shown| shown == peaks_of(2));
    file.opening.set(false);
    bench.app.session.media.clear();
    assert_eq!(bench.monitor(item), Some(peaks_of(2)));
}

/// The file was written over and read anew while the clip is closed: the waveform of what was in it before is not shown
/// while the new contents are opened.
#[test]
fn a_waveform_of_a_file_read_anew_does_not_show_while_it_is_opened_again() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(2, None);
    bench.monitor_until(item, "the monitor shows the sound", |shown| shown == peaks_of(2));
    file.opening.set(false);
    // what a read anew does: the item records it and the pool lets go of its source
    let project = Arc::make_mut(&mut bench.app.session.project);
    let ItemKind::Media(media) = &mut project.item_mut(item).unwrap().kind else { panic!("a sound file") };
    let MediaRef::File { path } = &media.media else { panic!("a sound file") };
    media.last_read = Some(FileRecord { file: path.clone(), stamp: None, identity: None });
    bench.app.session.media.clear();
    assert_eq!(bench.monitor(item), None);
}

/// Going back to a clip whose waveform is there already: no job is sent for it, and the long read of the clip left
/// behind stops all the same.
#[test]
fn opening_a_clip_whose_waveform_is_there_stops_the_read_of_the_one_before() {
    let mut bench = Bench::new();
    // a day, read slowly
    let (long, file) = bench.sound(DAY, None);
    let (short, _) = bench.sound(2, None);
    let session = std::mem::take(&mut bench.app.session);
    let mut harness = egui_kittest::Harness::builder().with_size(egui::vec2(1280.0, 800.0)).build_eframe(move |cc| {
        crate::framework::install_headless(&cc.egui_ctx);
        FilmcraftApp::new(session, &cc.egui_ctx)
    });
    harness.step();
    let start = Instant::now();
    let mut open = |item: ItemId, what: &str, until: &dyn Fn(&FilmcraftApp) -> bool| {
        harness.state_mut().session.execute("source.open", serde_json::json!({"item": item.0})).unwrap();
        loop {
            harness.step();
            if until(harness.state()) {
                break;
            }
            assert!(start.elapsed() < PATIENCE / 2, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    open(short, "the short sound's waveform is made", &|app| app.tl.peaks.get((short, 0)).is_some());
    open(long, "the premise: the long sound is being read", &|_| file.reads.load(Ordering::SeqCst) > 0);
    open(short, "the long sound's read stops", &|app| app.tl.peaks.asked.idle());
    assert!(harness.state().tl.peaks.get((long, 0)).is_none(), "the premise: it was not read to its end");
}

#[test]
fn a_monitor_shows_a_long_sound_while_it_is_read() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(40, Some(20));
    let shown = bench.monitor_until(item, "what was read of the sound shows", |shown| shown > 0);
    assert!(shown < peaks_of(40), "the rest cannot be read yet");
    assert!(bench.app.tl.peaks.get((item, 0)).is_none(), "a part is not taken for the whole waveform");
    assert!(bench.partial(item), "and the monitor is told it is a part");
    file.reading.set(true);
    bench.monitor_until(item, "the whole sound shows", |shown| shown == peaks_of(40));
    let start = Instant::now();
    while bench.app.tl.peaks.get((item, 0)).is_none() {
        assert_eq!(bench.monitor(item), Some(peaks_of(40)), "the whole sound stays on show");
        assert!(start.elapsed() < PATIENCE / 2, "the whole waveform is kept");
    }
    assert!(!bench.partial(item), "the whole waveform is not called a part");
}

#[test]
fn a_clip_opened_in_a_monitor_does_not_wait_for_the_sounds_of_the_timeline() {
    let mut bench = Bench::new();
    let long: Vec<_> = (0..QueueOptions::default_lanes()).map(|_| bench.sound(40, Some(0))).collect();
    let (clip, _) = bench.sound(2, None);
    for (item, file) in &long {
        assert_eq!(bench.timeline(*item), None);
        wait_for_the_read(file);
    }
    // the Timeline shows the clip too: its own read of it waits
    assert_eq!(bench.timeline(clip), None);
    bench.monitor_until(clip, "the opened clip shows", |shown| shown == peaks_of(2));
    assert!(long.iter().all(|(item, _)| bench.app.tl.peaks.get((*item, 0)).is_none()), "the premise: the Timeline still reads");
}

/// Going through long recordings one after the other: each is left where it is for the next, and goes on from there.
#[test]
fn a_clip_opened_in_a_monitor_does_not_wait_for_those_opened_before_it() {
    let mut bench = Bench::new();
    // a day each, read slowly
    let clips: Vec<_> = (0..=ASKED_LANES).map(|_| bench.sound(DAY, None)).collect();
    for (item, _) in &clips {
        bench.monitor_until(*item, "each clip shows as it is opened", |shown| shown > 0);
    }
    let (first, file) = &clips[0];
    let left = bench.monitor(*first).expect("what was read of the first clip still shows");
    bench.monitor_until(*first, "its read goes on", |shown| shown > left);
    assert_eq!(file.reads.load(Ordering::SeqCst), 1, "from where it stopped");
}

/// A relink while a long old file is read: nothing of the old sound shows for the new file, and the old read ends for
/// the new one.
#[test]
fn what_was_read_of_a_file_does_not_show_for_the_file_it_was_relinked_to() {
    let mut bench = Bench::new();
    // a day, read slowly
    let (item, old) = bench.sound(DAY, Some(20));
    let (other, _) = bench.sound(40, None);
    bench.monitor_until(item, "what was read of the old file shows", |shown| shown > 0);
    wait_for_the_read(&old);
    let project = Arc::make_mut(&mut bench.app.session.project);
    let ItemKind::Media(relinked) = project.item(other).unwrap().kind.clone() else { panic!("a sound file") };
    project.item_mut(item).unwrap().kind = ItemKind::Media(relinked);
    assert!(bench.app.session.source(item).is_some(), "the premise: the new file is open");
    assert_eq!(bench.monitor(item), None, "the old file is still being read, and none of it is the new file's");
    old.reading.set(true);
    bench.monitor_until(item, "the new file's sound shows", |shown| shown == peaks_of(40));
}

/// Generate Audio Waveform while a monitor's read is under way: what that read makes is not taken.
#[test]
fn forgetting_a_waveform_drops_the_read_a_monitor_asked_for() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(40, Some(20));
    bench.monitor_until(item, "what was read of the sound shows", |shown| shown > 0);
    wait_for_the_read(&file);
    bench.app.tl.peaks.forget(item);
    file.reading.set(true);
    let start = Instant::now();
    while !bench.app.tl.peaks.asked.idle() {
        assert!(start.elapsed() < PATIENCE / 2, "the read ends");
        pump_peaks(&mut bench.app, &bench.ctx);
    }
    assert!(bench.app.tl.peaks.get((item, 0)).is_none());
    bench.monitor_until(item, "the sound is read again", |shown| shown == peaks_of(40));
    assert_eq!(file.reads.load(Ordering::SeqCst), 2, "from its start, not from where the dropped read ended");
}

#[test]
fn a_sound_the_timeline_and_a_monitor_show_is_read_once() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(40, Some(0));
    assert_eq!(bench.timeline(item), None);
    wait_for_the_read(&file);
    for _ in 0..3 {
        assert_eq!((bench.monitor(item), bench.timeline(item)), (None, None));
    }
    file.reading.set(true);
    bench.monitor_until(item, "the sound shows", |shown| shown == peaks_of(40));
    assert_eq!((file.reads.load(Ordering::SeqCst), file.opened_on.lock().unwrap().len()), (1, 1), "read once and opened once");
}

/// Each look at a sound that is still being read shares the list made so far: a copy of it for every look grows with the
/// length of the recording, and is made on the interface's thread.
#[test]
fn looks_with_no_new_peaks_between_them_share_one_list() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(40, Some(20));
    bench.monitor_until(item, "what was read of the sound shows", |shown| shown > 0);
    // the read is held at its gate: nothing new arrives
    wait_for_the_read(&file);
    let look = || bench.app.tl.peaks.so_far(&bench.app, (item, 0)).expect("a part shows");
    let (first, second) = (look(), look());
    assert!(Arc::ptr_eq(&first, &second));
}

/// A read that ends after the pump of a pass: its result waits to be taken, and no second read is sent meanwhile.
#[test]
fn a_read_that_has_ended_is_not_sent_again_before_it_is_taken() {
    let mut bench = Bench::new();
    let (item, file) = bench.sound(40, Some(20));
    bench.monitor_until(item, "what was read of the sound shows", |shown| shown > 0);
    wait_for_the_read(&file);
    file.reading.set(true);
    let start = Instant::now();
    while bench.app.tl.peaks.asked.existing().is_none_or(|queue| queue.counts().finished == 0) {
        assert!(start.elapsed() < PATIENCE / 2, "the read ends");
        std::thread::sleep(Duration::from_millis(1));
    }
    // a second read would stop short of the end here
    file.reading.set(false);
    // the rest of a pass that pumped before the read ended
    bench.app.tl.peaks.media_peaks(&bench.app, Some(&bench.ctx), (item, 0), true);
    let shown = bench.app.tl.peaks.so_far(&bench.app, (item, 0)).map(|list| list.len());
    assert_eq!(shown, Some(peaks_of(40)), "what was read stays on show");
    file.reading.set(true);
    let start = Instant::now();
    while !bench.app.tl.peaks.asked.idle() {
        assert!(start.elapsed() < PATIENCE / 2, "the monitor's reads end");
        pump_peaks(&mut bench.app, &bench.ctx);
    }
    assert!(bench.app.tl.peaks.get((item, 0)).is_some(), "the whole waveform is kept");
    assert_eq!(file.reads.load(Ordering::SeqCst), 1, "read once");
}
