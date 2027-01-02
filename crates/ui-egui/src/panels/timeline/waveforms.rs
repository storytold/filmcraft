use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};
use craft::timeline::ui::ClipFace;
use craft::ui::primitives::ContentPainterCx;
use egui::{Align2, Color32, FontId, Rect, Shape, pos2, vec2};

use filmcraft_project::TrackItem;
use filmcraft_time::Tick;

use super::{FilmcraftApp, ItemId, PeakKey};

/// A job queue on the context host's job runner, built by the pump (`ready`) because the painter, which only submits
/// through `&self`, has no `&mut` to build it with. A job repaints through its own [`Repaint`], so no context is kept.
pub(super) struct Lane<K, R> {
    queue: OnceLock<JobQueue<K, R>>,
}

impl<K, R> Default for Lane<K, R> {
    fn default() -> Self {
        Lane { queue: OnceLock::new() }
    }
}

/// Repaints its context when a job drops it, which the job does as it ends.
pub(super) struct Repaint(egui::Context);

impl Repaint {
    /// A guard that repaints `ctx`.
    pub(super) fn of(ctx: &egui::Context) -> Self {
        Repaint(ctx.clone())
    }
}

impl Drop for Repaint {
    fn drop(&mut self) {
        self.0.request_repaint();
    }
}

impl<K: Clone + Eq + std::hash::Hash + Send + 'static, R: Send + 'static> Lane<K, R> {
    /// The queue, built now from the host of `ctx` if it was not; `None` while the context has no host.
    pub(super) fn ready(&self, ctx: &egui::Context) -> Option<&JobQueue<K, R>> {
        self.ready_with(ctx, QueueOptions::default().lanes)
    }

    /// [`ready`](Self::ready), with at most `lanes` jobs at once if the queue is built now.
    fn ready_with(&self, ctx: &egui::Context, lanes: usize) -> Option<&JobQueue<K, R>> {
        if let Some(queue) = self.queue.get() {
            return Some(queue);
        }
        let host = Host::try_of_ctx(ctx)?;
        // without threads no job runs by itself, whatever was asked for
        let options = QueueOptions { lanes: lanes.min(QueueOptions::default_lanes()), ..QueueOptions::default() };
        Some(self.queue.get_or_init(|| JobQueue::new(host.jobs_shared().clone(), Wake::new(|| {}), options)))
    }

    /// The queue, once a pump has built it.
    pub(super) fn existing(&self) -> Option<&JobQueue<K, R>> {
        self.queue.get()
    }

    /// Whether nothing waits, runs or has finished unread.
    #[cfg(test)]
    pub(super) fn idle(&self) -> bool {
        self.existing().is_none_or(|q| {
            let c = q.counts();
            c.queued + c.running + c.finished == 0
        })
    }
}

/// One cached peak list with the largest peak in it, found once when the list arrives: scanning the whole list per clip
/// per frame cost more than drawing. `identity` is the media source the list was scanned from (None for a nested
/// sequence's mix, whose `made_from` content key binds it instead).
pub(super) struct Peaks {
    list: Arc<Vec<(f32, f32)>>,
    max: f32,
    identity: Option<ScanIdentity>,
}

/// How many sounds asked for by a monitor are opened or read at once, beside those of the Timeline.
const ASKED_LANES: usize = 3;

/// How often a monitor looks at what a read has made so far.
const LOOK: std::time::Duration = std::time::Duration::from_millis(33);

/// What the job of one key has done so far, shared with it.
#[derive(Default)]
struct Progress {
    /// The job runs: it no longer waits for a free lane.
    begun: AtomicBool,
    /// The job has made its result, which waits to be taken or is about to.
    ended: AtomicBool,
    /// The job is to end where it is, keeping what it read ([`PeakJobResult::Retry`]).
    stop: AtomicBool,
    /// The source the job reads; `None` for one that opens the file.
    identity: Option<ScanIdentity>,
    /// The peaks from the start of the sound on that are known. The monitors share the list: it is copied only when
    /// peaks arrive while one of them still holds it.
    list: Mutex<Arc<Vec<(f32, f32)>>>,
}

impl Progress {
    /// Takes `peaks`, all of the sound read so far. Returns whether the job is to read on.
    fn made(&self, peaks: &[(f32, f32)]) -> bool {
        let mut list = self.list.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(new) = peaks.get(list.len()..).filter(|new| !new.is_empty()) {
            Arc::make_mut(&mut list).extend_from_slice(new);
        }
        !self.stop.load(Ordering::Relaxed)
    }
}

/// What a peak job made. `from` is the content key of a nested sequence's sound the list was mixed from.
struct Made {
    list: Vec<(f32, f32)>,
    from: Option<u64>,
    identity: Option<ScanIdentity>,
}

/// The effective source a waveform scan reads: the file supplying its audio (from the one lookup that opened the
/// source, so a proxy that opened late is never paired with the original's samples), the pool's picture key (its
/// generation and the clip's content, which move when the pool replaces a source or the item is relinked), and the
/// item's records of its file and proxy. A relink to another file changes it even at the same duration and size, so
/// a scan deferred on the old file never resumes into the new one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ScanIdentity {
    audio: String,
    picture: u64,
    root: ItemId,
    media: String,
    offline: bool,
    identity: Option<filmcraft_project::MediaIdentity>,
    last_read: Option<filmcraft_project::FileRecord>,
    proxy: Option<String>,
    proxy_made_from: Option<filmcraft_project::FileRecord>,
    duration: i64,
    file_size: Option<u64>,
}

impl ScanIdentity {
    #[cfg(test)]
    fn for_test(audio: &str) -> Self {
        ScanIdentity {
            audio: audio.into(),
            picture: 0,
            root: ItemId(0),
            media: format!("File {{ path: {audio:?} }}"),
            offline: false,
            identity: None,
            last_read: None,
            proxy: None,
            proxy_made_from: None,
            duration: 0,
            file_size: None,
        }
    }
}

/// [`ScanIdentity`] of `item`, whose audio the lookup that opened its source named `audio`.
fn scan_identity(app: &FilmcraftApp, item: ItemId, audio: String) -> ScanIdentity {
    let picture = app.session.media.picture_key(&app.session.project, item).unwrap_or(0);
    match app.session.project.resolve_media(item) {
        Some((root, m, _)) => ScanIdentity {
            audio,
            picture,
            root,
            media: format!("{:?}", m.media),
            offline: m.offline,
            identity: m.identity,
            last_read: m.last_read.clone(),
            proxy: m.proxy.as_ref().map(|p| format!("{p:?}")),
            proxy_made_from: m.proxy_made_from.clone(),
            duration: m.info.duration.0,
            file_size: m.info.file_size,
        },
        None => ScanIdentity {
            audio,
            picture,
            root: item,
            media: String::new(),
            offline: false,
            identity: None,
            last_read: None,
            proxy: None,
            proxy_made_from: None,
            duration: 0,
            file_size: None,
        },
    }
}

/// The cached waveform peaks of the Timeline's clips.
#[derive(Default)]
pub struct PeakCache {
    shown: HashMap<PeakKey, Peaks>,
    /// The content key each nested sequence's shown peaks were mixed from.
    made_from: HashMap<ItemId, u64>,
    /// The content key of each nested sequence's sound, with the session revision it was worked out for: working it
    /// out walks the whole sequence, so it is kept until the revision changes.
    seen: Mutex<HashMap<ItemId, (u64, u64)>>,
    /// Media keys whose scan failed (a missing stream, a corrupt packet) and the source it
    /// failed on: settled for that source until `forget` so a permanently failing source is
    /// not rescanned every pass, without settling the item for a source it was relinked to.
    failed: HashMap<PeakKey, Option<ScanIdentity>>,
    /// Media keys whose scan deferred because data is still loading: the source deferred on,
    /// the peaks made so far and the next unread sample, retained privately so the retry
    /// resumes there instead of restarting at sample zero (which, past the reader's cache,
    /// may never complete). Never shown; dropped on completion, failure, `forget`, or when
    /// the item's effective source changes (a relink must not splice the old prefix onto the
    /// new file).
    partial: HashMap<PeakKey, (ScanIdentity, usize, Vec<(f32, f32)>)>,
    lane: Lane<PeakKey, PeakJobResult>,
    /// The jobs of the sounds a monitor asked for. They have lanes of their own, or the clip opened there would wait
    /// until the Timeline has read its long recordings.
    asked: Lane<PeakKey, PeakJobResult>,
    /// How far the last job sent for each media key is, until its peaks are taken.
    progress: Mutex<HashMap<PeakKey, Arc<Progress>>>,
}

impl PeakCache {
    /// The cached peak list of `key`.
    pub fn get(&self, key: PeakKey) -> Option<Arc<Vec<(f32, f32)>>> {
        self.shown.get(&key).map(|p| p.list.clone())
    }

    /// Whether a media scan for `key` failed and settled on this source: no further job is
    /// submitted for it until `forget` (the user's regeneration) clears the settlement, or
    /// the item's effective source changes.
    fn scan_settled(&self, key: PeakKey, identity: &ScanIdentity) -> bool {
        self.failed.get(&key).is_some_and(|bound| bound.as_ref() == Some(identity))
    }

    /// Drops one item's peaks, and the jobs still making them: those waiting or running, and those that finished but
    /// were not taken yet, which the next pump would otherwise put back on show.
    pub fn forget(&mut self, item: ItemId) {
        for queue in [&self.lane, &self.asked].into_iter().filter_map(Lane::existing) {
            queue.reprioritize(|key, priority| (key.0 != item).then_some(priority));
        }
        self.take_finished(|key| key.0 != item);
        let PeakCache { shown, made_from, seen, failed, partial, progress, .. } = self;
        shown.retain(|key, _| key.0 != item);
        // a read of the item still under way ends where it is: its result is dropped, and it holds a lane
        progress.get_mut().unwrap_or_else(|e| e.into_inner()).retain(|key, read| {
            read.stop.fetch_or(key.0 == item, Ordering::Relaxed);
            key.0 != item
        });
        made_from.remove(&item);
        seen.get_mut().unwrap_or_else(|e| e.into_inner()).remove(&item);
        // Jobs drained above may have recorded failures for other items; this item's own
        // failure settles are dropped so Generate Audio Waveform retries it.
        failed.retain(|key, _| key.0 != item);
        partial.retain(|key, _| key.0 != item);
    }

    /// Stops the monitors' reads of every item but `shown`, the clip in the Source monitor: they end where they are,
    /// to go on from there when their clip is shown again. Once a pass, for a clip shown without a job of its own (its
    /// waveform is there, or the Timeline reads it) stops them too, and so does a Source monitor with no clip.
    pub(crate) fn stop_reads_but(&self, shown: Option<ItemId>) {
        let Some(monitors) = self.asked.existing() else { return };
        let progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        for (_, read) in progress.iter().filter(|(key, _)| Some(key.0) != shown && monitors.contains(key)) {
            read.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Drops every cached peak list. Jobs still running finish into the dropped queue and are discarded.
    pub fn clear(&mut self) {
        *self = PeakCache::default();
    }

    /// The peaks of audio stream `stream` of `item`, submitting the job that makes them when none shows or runs. `ctx`
    /// is what a finished job wakes.
    pub(super) fn request(&self, app: &FilmcraftApp, ctx: Option<&egui::Context>, item: ItemId, stream: usize) -> Option<Arc<Vec<(f32, f32)>>> {
        self.peaks_for(app, ctx, item, stream).map(|p| p.list.clone())
    }

    /// [`request`](Self::request) with the list's largest peak, for the painter.
    pub(super) fn peaks_for(&self, app: &FilmcraftApp, ctx: Option<&egui::Context>, item: ItemId, stream: usize) -> Option<&Peaks> {
        if app.session.project.sequence(item).is_some() {
            return self.request_sequence(app, ctx, item);
        }
        self.media_peaks(app, ctx, (item, stream), false)
    }

    /// [`peaks_for`](Self::peaks_for) of an item that is no sequence. `asked`: a monitor shows it, so its read does not
    /// wait for those of the Timeline, and no pass opens its file.
    fn media_peaks(&self, app: &FilmcraftApp, ctx: Option<&egui::Context>, key: PeakKey, asked: bool) -> Option<&Peaks> {
        let (item, stream) = key;
        // Opening a file can take seconds: a job does it, and the passes until then show what is known of the same file.
        // Without threads (wasm32) a job would run in the pass all the same.
        let is_open = || cfg!(target_arch = "wasm32") || app.session.media.is_open(&app.session.project, item);
        if asked && !is_open() {
            self.open(app, ctx, key);
            // a host that runs its jobs as they are sent has opened it by now
            if !is_open() {
                // The same file: all the item records of it is as it was for the list. Only the pool's picture key
                // may differ, which moves whenever the pool lets go of a source.
                return self.shown.get(&key).filter(|p| {
                    p.identity.as_ref().is_some_and(|made| ScanIdentity { picture: made.picture, ..scan_identity(app, item, made.audio.clone()) } == *made)
                });
            }
        }
        // The source and the identity of the file supplying its audio, from one lookup: shown
        // peaks, a settlement and a retained prefix bind to it, so relinking the item to
        // another file (same duration and size, say) shows none of the old file's peaks and
        // resumes no scan into the new file. A queued job's result is likewise bound when it
        // is taken, and validated here on the next pass if a relink raced it.
        // No source: show nothing, though the peaks cached for the old source stay cached (a
        // relink to an unavailable source must not leave the previous file's waveform on
        // screen), and try again on a later pass instead of leaving the item pending forever.
        let (src, audio) = app.session.source_and_audio_path(item)?;
        let identity = scan_identity(app, item, audio);
        if let Some(p) = self.shown.get(&key)
            && p.identity.as_ref() == Some(&identity)
        {
            return Some(p);
        }
        if self.scan_settled(key, &identity) {
            return None;
        }
        let (queue, progress) = self.job(key, asked, Some(identity.clone()))?;
        // the retained part is as long as what was read so far: copied only for a job that is sent
        let resume = retained_resume(&self.partial, key, &identity);
        if let Some((_, peaks)) = &resume {
            progress.made(peaks);
        }
        let dur = src.info().duration;
        let wake = ctx.map(Repaint::of);
        queue.submit(key, Priority::VISIBLE, move |_| {
            let _wake = wake;
            progress.begun.store(true, Ordering::Relaxed);
            let result = match source_peaks_outcome_from(&*src, stream, dur, resume, &|peaks| progress.made(peaks)) {
                ScanResult::Made(list) => PeakJobResult::Made(Made { list, from: None, identity: Some(identity) }),
                ScanResult::Retry { peaks, next } => PeakJobResult::Retry { identity, peaks, next },
                ScanResult::Failed => PeakJobResult::Failed { identity: Some(identity) },
            };
            progress.ended.store(true, Ordering::Relaxed);
            result
        });
        None
    }

    /// The queue for a new job of `key`, and what the job tells its progress to; `None` while one is on its way (or before
    /// the first pump). A clip a monitor asks for takes the place of the Timeline's job of it that still waits, and of
    /// the other clips' reads the monitors had asked for: those stop, to go on from there when they are asked for again.
    fn job(&self, key: PeakKey, asked: bool, identity: Option<ScanIdentity>) -> Option<(&JobQueue<PeakKey, PeakJobResult>, Arc<Progress>)> {
        let timeline = self.lane.existing()?;
        let monitors = self.asked.existing();
        let mut progress = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        // a job of another source than the one asked for now (the item was relinked) is of no use: it ends
        if let Some(last) = progress.get(&key).filter(|last| last.identity != identity) {
            last.stop.store(true, Ordering::Relaxed);
        }
        let begun = progress.get(&key).is_some_and(|last| last.begun.load(Ordering::Relaxed));
        if monitors.is_some_and(|queue| queue.contains(&key)) || (timeline.contains(&key) && (!asked || begun)) {
            return None;
        }
        // Looked at after the queues: a job can end after the pass's pump, and its result then waits for the next one.
        if progress.get(&key).is_some_and(|last| last.ended.load(Ordering::Relaxed)) {
            return None;
        }
        let queue = if asked {
            let monitors = monitors?;
            timeline.reprioritize(|waiting, priority| (*waiting != key).then_some(priority));
            for (_, other) in progress.iter().filter(|(other, _)| **other != key && monitors.contains(other)) {
                other.stop.store(true, Ordering::Relaxed);
            }
            monitors
        } else {
            timeline
        };
        let new = Arc::new(Progress { identity, ..Default::default() });
        // a job of the Timeline that began just as it was dropped above is not left to read on
        if let Some(last) = progress.insert(key, new.clone()) {
            last.stop.store(true, Ordering::Relaxed);
        }
        Some((queue, new))
    }

    /// Opens the file of `key`'s item in a job a monitor asked for, for a later pass to read its sound.
    fn open(&self, app: &FilmcraftApp, ctx: Option<&egui::Context>, key: PeakKey) {
        let Some((queue, progress)) = self.job(key, true, None) else { return };
        let (project, media, services) = (app.session.project.clone(), app.session.media.clone(), app.session.services.clone());
        let wake = ctx.map(Repaint::of);
        queue.submit(key, Priority::VISIBLE, move |_| {
            let _wake = wake;
            progress.begun.store(true, Ordering::Relaxed);
            media.source_for(&project, key.0, &*services);
            progress.ended.store(true, Ordering::Relaxed);
            PeakJobResult::Opened
        });
    }

    /// The peaks of `key` that are known while its waveform is made: from the start of the sound as far as it is read,
    /// and only of the source the item is read from now.
    fn so_far(&self, app: &FilmcraftApp, key: PeakKey) -> Option<Arc<Vec<(f32, f32)>>> {
        if !app.session.media.is_open(&app.session.project, key.0) {
            return None;
        }
        let progress = self.progress.lock().unwrap_or_else(|e| e.into_inner()).get(&key)?.clone();
        let (_, audio) = app.session.source_and_audio_path(key.0)?;
        if progress.identity.as_ref() != Some(&scan_identity(app, key.0, audio)) {
            return None;
        }
        let list = progress.list.lock().unwrap_or_else(|e| e.into_inner());
        (!list.is_empty()).then(|| list.clone())
    }

    /// Takes the finished jobs of the Timeline and of the monitors into the cache.
    fn take_finished(&mut self, keep: impl Fn(PeakKey) -> bool) {
        let PeakCache { shown, made_from, failed, partial, lane, asked, progress, .. } = self;
        let progress = progress.get_mut().unwrap_or_else(|e| e.into_inner());
        while let Some(done) = [&*lane, &*asked].into_iter().find_map(|lane| lane.existing()?.try_recv()) {
            // a job's progress is kept until its result is here: no other job of the key is sent before
            progress.remove(&done.key);
            if keep(done.key) {
                take(shown, made_from, failed, partial, done.key, done.result);
            }
        }
    }

    /// Peaks of a nested sequence's mix, in the same form as a media item's. They are mixed in the background, and again
    /// whenever the sequence's sound changes; until the new ones are ready the old ones stay on show.
    fn request_sequence(&self, app: &FilmcraftApp, ctx: Option<&egui::Context>, item: ItemId) -> Option<&Peaks> {
        let revision = app.session.revision;
        let content = {
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            match seen.get(&item) {
                Some(&(rev, key)) if rev == revision => key,
                _ => {
                    let key = sequence_audio_key(&app.session.project, item);
                    seen.insert(item, (revision, key));
                    key
                }
            }
        };
        let key = (item, 0);
        let have = self.shown.get(&key);
        if have.is_some() && self.made_from.get(&item) == Some(&content) {
            return have;
        }
        let Some(queue) = self.lane.existing() else { return have };
        if queue.contains(&key) {
            return have;
        }
        let project = app.session.project.clone();
        let provider = app.session.media.provider(project.clone(), app.session.services.clone());
        let wake = ctx.map(Repaint::of);
        queue.submit(key, Priority::VISIBLE, move |_| {
            let _wake = wake;
            let Some(seq) = project.sequence(item) else { return PeakJobResult::Failed { identity: None } };
            let sr = seq.settings.sample_rate.max(1);
            let samples = seq.duration().to_units_floor(i64::from(sr)).max(0);
            let list = grid_peaks(sr, samples, |start, n| {
                let buf = filmcraft_render::audio::mix_sequence(&project, seq, start, n, &provider);
                buf.channels.into_iter().next()
            });
            match list {
                Some(list) => PeakJobResult::Made(Made { list, from: Some(content), identity: None }),
                None => PeakJobResult::Failed { identity: None },
            }
        });
        have
    }
}

/// Takes the finished peak jobs into the cache; once per pass before the Timeline is shown (`clips::pump`).
pub(super) fn pump_peaks(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let peaks = &mut app.tl.peaks;
    let (Some(_queue), Some(_asked)) = (peaks.lane.ready(ctx), peaks.asked.ready_with(ctx, ASKED_LANES)) else { return };
    // without threads (wasm32) the queues run nothing by themselves: one job a pass, a monitor's first
    #[cfg(target_arch = "wasm32")]
    if _asked.run_inline(1) == 0 {
        _queue.run_inline(1);
    }
    peaks.take_finished(|_| true);
}

/// What a peak job ended with: an open file, whose sound a later pass sends another job to read; peaks to cache; a
/// retryable read that must not settle (media data still loading — retry when it has arrived — or a read stopped for
/// another clip's), carrying the source it deferred on, the peaks made so far and the next unread sample so the retry
/// resumes there; or a settled failure on the source it failed on. A nested sequence's job carries no source
/// identity (`None`): its content key binds it instead.
enum PeakJobResult {
    Opened,
    Made(Made),
    Retry { identity: ScanIdentity, peaks: Vec<(f32, f32)>, next: usize },
    Failed { identity: Option<ScanIdentity> },
}

/// The retained progress of `key` to resume a scan on `identity` from: only a prefix made
/// from that very source. A prefix from another (the item was relinked since) is not resumed.
fn retained_resume(
    partial: &HashMap<PeakKey, (ScanIdentity, usize, Vec<(f32, f32)>)>,
    key: PeakKey,
    identity: &ScanIdentity,
) -> Option<(usize, Vec<(f32, f32)>)> {
    partial.get(&key).filter(|(bound, _, _)| bound == identity).map(|(_, next, peaks)| (*next, peaks.clone()))
}

/// Puts a finished peak job's list on show. A retryable job leaves the key unsettled and
/// retains its progress privately in `partial` (never shown), bound to the source it deferred
/// on; a permanent failure settles its key for that source in `failed` so the media path
/// does not resubmit it every pass; a success clears both the settlement and any retained
/// progress. A result queued before a relink keeps its old identity here: the next request
/// for the item validates it against the current source and rescans rather than showing it.
fn take(
    shown: &mut HashMap<PeakKey, Peaks>,
    made_from: &mut HashMap<ItemId, u64>,
    failed: &mut HashMap<PeakKey, Option<ScanIdentity>>,
    partial: &mut HashMap<PeakKey, (ScanIdentity, usize, Vec<(f32, f32)>)>,
    key: PeakKey,
    made: PeakJobResult,
) {
    let made = match made {
        PeakJobResult::Opened => return,
        PeakJobResult::Retry { identity, peaks, next } => {
            partial.insert(key, (identity, next, peaks));
            return;
        }
        PeakJobResult::Failed { identity } => {
            partial.remove(&key);
            failed.insert(key, identity);
            return;
        }
        PeakJobResult::Made(made) => made,
    };
    failed.remove(&key);
    partial.remove(&key);
    let max = made.list.iter().fold(0f32, |m, (a, b)| m.max(a.abs()).max(b.abs()));
    shown.insert(key, Peaks { list: Arc::new(made.list), max, identity: made.identity });
    if let Some(from) = made.from {
        made_from.insert(key.0, from);
    }
}

/// One mesh per visible clip. The timeline pump evicts entries unused in the previous pass.
/// Weak identities distinguish edits, undo and regenerated peaks without retaining either source.
pub(super) type Meshes = HashMap<(Option<ItemId>, filmcraft_project::ClipId), CachedMesh>;

pub(super) struct CachedMesh {
    project: std::sync::Weak<filmcraft_project::Project>,
    peaks: std::sync::Weak<Vec<(f32, f32)>>,
    style: Waveform,
    shape: Shape,
    pub(super) used: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Waveform {
    body: Rect,
    shown: Rect,
    col: Color32,
    dynamic: bool,
    boost_quiet: bool,
}

/// Paints the waveform of `it` in the picture of `face`, inside `visible`: the lower part of the clip under the name
/// band, rectified, one column a point. As in Premiere it shows the clip's Volume. `dynamic` is View ▸ Dynamic Audio
/// Waveforms: a logarithmic scale (−48 dB to 0, 0 dB full) instead of the linear one. Quiet sources
/// keep their recorded level unless View ▸ Boost Quiet Audio Waveforms is enabled.
pub(super) fn paint(app: &FilmcraftApp, cx: &ContentPainterCx<'_>, face: &ClipFace, visible: Rect, it: &TrackItem, peaks: &Peaks, preview: bool) {
    let body = face.picture;
    let area = Rect::from_min_max(pos2(body.min.x + 1.0, body.min.y), pos2(body.max.x - 1.0, body.max.y - 1.0));
    let shown = visible.intersect(area);
    if shown.width() <= 0.0 || shown.height() <= 0.0 {
        return;
    }
    let fill = face.fill.0;
    let col = Color32::from_rgb(fill.r() / 2, fill.g() / 2, fill.b() / 2);
    let style = Waveform { body, shown, col, dynamic: app.ui.extras.dynamic_waveforms, boost_quiet: app.session.prefs.timeline.boost_quiet_waveforms };
    // A live edit can change source timing or volume without changing the project's snapshot.
    let shape = if preview {
        style.draw(it, peaks)
    } else {
        let mut meshes = app.tl.waveforms.borrow_mut();
        let key = (app.session.state.active_sequence, it.id);
        style.cached(&mut meshes, key, &app.session.project, peaks, || style.draw(it, peaks))
    };
    cx.data_shapes([shape]);
    // channel label box
    let cb = Rect::from_min_size(pos2(body.min.x + 3.0, body.max.y - 11.0), vec2(8.0, 9.0));
    if body.width() > 30.0 {
        cx.data_shapes([Shape::rect_filled(cb, 1.0, Color32::from_black_alpha(160))]);
        cx.painter.text(cb.center(), Align2::CENTER_CENTER, "1", FontId::proportional(7.5), cx.ink());
    }
}

impl Waveform {
    fn cached(
        self,
        meshes: &mut Meshes,
        key: (Option<ItemId>, filmcraft_project::ClipId),
        project: &Arc<filmcraft_project::Project>,
        peaks: &Peaks,
        draw: impl FnOnce() -> Shape,
    ) -> Shape {
        let project = Arc::downgrade(project);
        let peaks = Arc::downgrade(&peaks.list);
        if let Some(old) = meshes.get_mut(&key)
            && old.style == self
            && old.project.ptr_eq(&project)
            && old.peaks.ptr_eq(&peaks)
        {
            old.used = true;
            return old.shape.clone();
        }
        let shape = draw();
        meshes.insert(key, CachedMesh { project, peaks, style: self, shape: shape.clone(), used: true });
        shape
    }

    fn draw(self, it: &TrackItem, peaks: &Peaks) -> Shape {
        const SAMPLES_PER_PEAK: f64 = 256.0;
        const SAMPLE_RATE: f64 = 48_000.0;
        let Self { body, shown, col, dynamic, boost_quiet } = self;
        let bottom = body.max.y - 1.0;
        let height = bottom - body.min.y;
        let gain = waveform_display_gain(peaks.max, it.gain_db, boost_quiet);
        let volume = crate::panels::timeline_volume::waveform_gain(it);
        let mut mesh = egui::Mesh::default();
        let dur_px = body.width().max(1.0);
        for x in (shown.min.x.floor() as i32)..(shown.max.x.ceil() as i32) {
            let f0 = (x as f32 - body.min.x) / dur_px;
            let f1 = (x as f32 + 1.0 - body.min.x) / dur_px;
            let t0 = it.start + Tick((it.duration.0 as f64 * f0 as f64) as i64);
            let t1 = it.start + Tick((it.duration.0 as f64 * f1 as f64) as i64);
            let s0 = (it.source_time_at(t0).seconds() * SAMPLE_RATE / SAMPLES_PER_PEAK) as usize;
            let s1 = ((it.source_time_at(t1).seconds() * SAMPLE_RATE / SAMPLES_PER_PEAK) as usize).max(s0 + 1);
            let mut m = 0f32;
            for (a, b) in peaks.list.iter().skip(s0).take(s1 - s0) {
                m = m.max(a.abs()).max(b.abs());
            }
            m *= volume(t0);
            let h = waveform_height_fraction(m * gain, dynamic) * height;
            if h > 0.3 {
                mesh.add_colored_rect(Rect::from_min_max(pos2(x as f32, bottom - h), pos2(x as f32 + 1.0, bottom)), col);
            }
        }
        Shape::from(mesh)
    }
}

/// Display gain for a clip's waveform: clip gain and, if requested, up to +12 dB of source boost.
pub(super) fn waveform_display_gain(source_peak: f32, clip_gain_db: f64, boost_quiet: bool) -> f32 {
    const MAX_BOOST: f32 = 3.981_072; // +12 dB
    let boost = if boost_quiet { (1.0 / source_peak.max(1e-9)).clamp(1.0, MAX_BOOST) } else { 1.0 };
    filmcraft_render::audio::db_to_gain(clip_gain_db) * boost
}

fn waveform_height_fraction(level: f32, dynamic: bool) -> f32 {
    if dynamic {
        let db = 20.0 * level.max(1e-5).log10();
        ((db + 48.0) / 48.0).clamp(0.0, 1.0)
    } else {
        level.clamp(0.0, 1.0)
    }
}

/// A key that changes when the sound of sequence `item` does: its audio segments (clips,
/// transitions, mixer state; see `filmcraft_render::preview::audio_segments`) and its length.
fn sequence_audio_key(project: &filmcraft_project::Project, item: ItemId) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for seg in filmcraft_render::preview::audio_segments(project, item) {
        (seg.first_sample, seg.samples, seg.hash).hash(&mut h);
    }
    project.sequence(item).map(|q| (q.duration().0, q.settings.sample_rate)).hash(&mut h);
    h.finish()
}

/// Most peaks one waveform keeps (16 Mi pairs, 128 MiB: over 24 hours of audio), and how many it
/// reserves up front. The length comes from the project or the file's header, so it must not
/// size an allocation.
const MAX_PEAKS: usize = 1 << 24;
const INITIAL_PEAKS: usize = 1 << 16;

/// Min/max peaks of `samples` samples at `sr`, `read(start, n)` giving `n` of them from `start`, on the grid media peaks
/// use: one per 256 samples at 48 kHz, whatever the rate. Peak `k` holds the samples from `k·256·sr/48000` to the next
/// peak's, so a painter that reads 256/48000 s a peak finds a sound where it is at 44.1 kHz too, not later and later.
/// `None` when a read fails.
fn grid_peaks(sr: u32, samples: i64, mut read: impl FnMut(i64, usize) -> Option<Vec<f32>>) -> Option<Vec<(f32, f32)>> {
    let sr = u64::from(sr.max(1));
    let edge = |k: u64| k.saturating_mul(256).saturating_mul(sr) / 48_000;
    let total = u64::try_from(samples).unwrap_or(0).min(edge(MAX_PEAKS as u64));
    let chunk = edge(750).max(1);
    let mut out = Vec::with_capacity(usize::try_from(total / edge(1).max(1) + 1).unwrap_or(0).min(INITIAL_PEAKS));
    let (mut peak, mut next, mut at) = ((0f32, 0f32), edge(1).max(1), 0u64);
    while at < total {
        let n = usize::try_from(chunk.min(total - at)).ok()?;
        // a short read is silence where it falls short
        let block = read(i64::try_from(at).ok()?, n)?;
        for v in block.into_iter().chain(std::iter::repeat(0.0)).take(n) {
            while at >= next {
                out.push(peak);
                peak = (0.0, 0.0);
                next = edge(out.len() as u64 + 1).max(next + 1);
            }
            peak = (peak.0.min(v), peak.1.max(v));
            at += 1;
        }
    }
    if total > 0 {
        out.push(peak);
    }
    Some(out)
}

/// How a source-peak scan ended.
pub(super) enum ScanResult {
    Made(Vec<(f32, f32)>),
    /// A read deferred because media data is still loading (`pending`), or was stopped: retry
    /// once it has arrived, or is asked for again; do not settle the key. Carries the peaks made
    /// so far and the next unread sample so the retry resumes there instead of restarting at sample zero.
    Retry {
        peaks: Vec<(f32, f32)>,
        next: usize,
    },
    /// A read failed permanently: settle the key; do not cache the incomplete prefix.
    Failed,
}

/// [`source_peaks_outcome_from`] starting at sample zero.
#[cfg(test)]
pub(super) fn source_peaks_outcome(src: &dyn filmcraft_media::MediaSource, stream: usize, dur: Tick) -> ScanResult {
    source_peaks_outcome_from(src, stream, dur, None, &|_| true)
}

/// Min/max peaks (one per 256 samples at 48 kHz) of audio stream `stream` of `src`, `dur` long,
/// optionally resuming a deferred scan at `resume` (next unread sample and the peaks made for
/// the samples before it). `made` is given all the peaks made so far after each step, and says
/// whether to read on. The peaks made so far are an incomplete prefix either way: `Retry`
/// when a read deferred because data is still loading or `made` stopped the scan, `Failed` when
/// it failed for any other reason. Any `filmcraft_media::pending` mark left by an earlier scan on this (reused) worker
/// thread is consumed first, so only this scan's own reads can turn its failure into a retry;
/// a mark this scan sets is left for the caller to consume.
pub(super) fn source_peaks_outcome_from(
    src: &dyn filmcraft_media::MediaSource,
    stream: usize,
    dur: Tick,
    resume: Option<(usize, Vec<(f32, f32)>)>,
    made: &dyn Fn(&[(f32, f32)]) -> bool,
) -> ScanResult {
    let _ = filmcraft_media::pending::take();
    let sr = 48_000u32;
    // clamp in i64 before narrowing, and saturate so the limit itself fits a 32-bit usize
    let total = dur.to_units_floor(sr as i64).max(0).min(MAX_PEAKS.saturating_mul(256) as i64) as usize;
    let (mut s, mut out) = match resume {
        Some((next, peaks)) if next <= total => (next, peaks),
        _ => (0, Vec::with_capacity((total / 256 + 1).min(INITIAL_PEAKS))),
    };
    let chunk = 48_000 * 4;
    while s < total {
        let n = chunk.min(total - s);
        match src.audio_stream(stream, s as i64, n, sr) {
            Ok(buf) => {
                let ch = buf.channels.first().cloned().unwrap_or_default();
                for c in ch.chunks(256) {
                    let (lo, hi) = c.iter().fold((0f32, 0f32), |(l, h), v| (l.min(*v), h.max(*v)));
                    out.push((lo, hi));
                }
            }
            Err(_) => {
                return if filmcraft_media::pending::is_set() { ScanResult::Retry { peaks: out, next: s } } else { ScanResult::Failed };
            }
        }
        s += n;
        if !made(&out) && s < total {
            return ScanResult::Retry { peaks: out, next: s };
        }
    }
    ScanResult::Made(out)
}

/// Waveform peaks of audio stream `stream` of `item` (a clip's `audio_stream`), submitting the job that makes them when
/// none shows or runs, for a panel other than the Timeline (the monitors' waveforms). It pumps the peak queue first, as
/// the Timeline does before it draws: with the Timeline hidden nothing else builds the queue or takes its results.
///
/// The clip is what the user looks at now: its file is opened in a job, it does not wait for the Timeline's sounds, and
/// until its waveform is made this is the part of it that is, from the start on, with another pass soon for more. The
/// flag says whether the list is the whole waveform: what lies past a part is not read yet, which is not silence.
pub(crate) fn request_peaks(app: &mut FilmcraftApp, ctx: &egui::Context, item: ItemId, stream: usize) -> Option<(Arc<Vec<(f32, f32)>>, bool)> {
    pump_peaks(app, ctx);
    let peaks = &app.tl.peaks;
    if app.session.project.sequence(item).is_some() {
        return peaks.request(app, Some(ctx), item, stream).map(|list| (list, true));
    }
    let key = (item, stream);
    if let Some(peaks) = peaks.media_peaks(app, Some(ctx), key, true) {
        return Some((peaks.list.clone(), true));
    }
    // a result that came after this pass's pump is taken by the next one
    let coming = |queue: &JobQueue<PeakKey, PeakJobResult>| queue.contains(&key) || queue.counts().finished > 0;
    if [&peaks.lane, &peaks.asked].into_iter().any(|lane| lane.existing().is_some_and(coming)) {
        ctx.request_repaint_after(LOOK);
    }
    peaks.so_far(app, key).map(|list| (list, false))
}

#[cfg(test)]
#[path = "waveforms_open_tests.rs"]
mod open_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_media::Generator;
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND};

    #[test]
    fn waveform_mesh_reuses_only_matching_snapshots_peaks_and_display_settings() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let clip = &session.active_sequence().unwrap().audio_tracks[0].items[0];
        let key = (session.state.active_sequence, clip.id);
        let mut meshes = Meshes::default();
        let body = Rect::from_min_size(pos2(10.0, 20.0), vec2(200.0, 48.0));
        let style = Waveform { body, shown: body.shrink(1.0), col: Color32::WHITE, dynamic: false, boost_quiet: false };
        let source = || Peaks { list: Arc::new(vec![(-0.1, 0.2); 6000]), max: 0.2, identity: None };
        let peaks = source();
        let project = &session.project;
        let first = style.cached(&mut meshes, key, project, &peaks, || style.draw(clip, &peaks));
        assert!(matches!(&first, Shape::Mesh(mesh) if !mesh.vertices.is_empty()));
        meshes.get_mut(&key).unwrap().used = false;
        let again = style.cached(&mut meshes, key, project, &peaks, || panic!("unchanged waveform rebuilt"));
        assert_eq!(first, again);
        assert!(meshes[&key].used);
        for changed in [
            Waveform { shown: body.shrink(5.0), ..style },
            Waveform { body: body.expand(3.0), ..style },
            Waveform { dynamic: true, ..style },
            Waveform { boost_quiet: true, ..style },
            Waveform { col: Color32::BLACK, ..style },
        ] {
            let fresh = changed.draw(clip, &peaks);
            assert_ne!(first, fresh);
            assert_eq!(changed.cached(&mut meshes, key, project, &peaks, || changed.draw(clip, &peaks)), fresh);
            assert_eq!(style.cached(&mut meshes, key, project, &peaks, || style.draw(clip, &peaks)), first);
        }
        let regenerated = source();
        assert_eq!(style.cached(&mut meshes, key, project, &regenerated, || Shape::Noop), Shape::Noop);
        let reopened = Arc::new(filmcraft_project::Project::default());
        assert_eq!(style.cached(&mut meshes, key, &reopened, &regenerated, || first.clone()), first);
        assert_eq!(meshes.len(), 1);
    }

    #[test]
    fn quiet_waveform_height_uses_source_level_unless_boosted() {
        let quiet = 10.0_f32.powf(-18.0 / 20.0);
        let height = |source_peak: f32, column_peak: f32, clip_gain_db: f64, dynamic: bool, boost_quiet: bool| {
            waveform_height_fraction(column_peak * waveform_display_gain(source_peak, clip_gain_db, boost_quiet), dynamic)
        };
        let near = |actual: f32, expected: f32| assert!((actual - expected).abs() < 1e-5, "got {actual}, expected {expected}");

        near(height(quiet, quiet, 0.0, false, false), quiet);
        near(height(1.0, 1.0, 0.0, false, false), 1.0);
        near(height(quiet, quiet, 0.0, true, false), 30.0 / 48.0);
        near(height(1.0, 1.0, 0.0, true, false), 1.0);
        near(height(quiet, quiet, 0.0, false, true), 10.0_f32.powf(-6.0 / 20.0));
        near(height(quiet, quiet, 0.0, true, true), 42.0 / 48.0);
        near(height(1.0, 1.0, 0.0, true, true), 1.0);

        near(height(quiet, quiet, -6.0, true, false), 24.0 / 48.0);
        near(height(quiet, quiet, -6.0, true, true), 36.0 / 48.0);
        near(height(quiet, quiet * 0.5, 0.0, false, false), quiet * 0.5);
        near(height(0.0, 0.0, 0.0, true, true), 0.0);
        near(height(0.0, 0.0, 0.0, false, true), 0.0);

        // A sub-full-scale column exposes attenuation that a saturated column would hide.
        let half_db = 20.0 * 0.5_f32.log10();
        let attenuated_half = 0.5 * 10.0_f32.powf(-6.0 / 20.0);
        for (dynamic, half, attenuated) in [(false, 0.5, attenuated_half), (true, (48.0 + half_db) / 48.0, (42.0 + half_db) / 48.0)] {
            for source_peak in [1.0, 2.0] {
                near(height(source_peak, 0.5, 0.0, dynamic, false), half);
                near(height(source_peak, 0.5, 0.0, dynamic, true), half);
                near(height(source_peak, 0.5, -6.0, dynamic, false), attenuated);
                near(height(source_peak, 0.5, -6.0, dynamic, true), attenuated);
            }
        }
    }

    #[test]
    fn a_source_claiming_an_absurd_duration_does_not_size_the_peak_buffer() {
        // a color matte has no audio, so the read stops at once; the duration is what must not allocate
        let src = GeneratorSource::new(Generator::ColorMatte { color: [0.0; 4] }, 16, 16, FrameRate::FPS_24, Tick(i64::MAX / 8));
        let len = match source_peaks_outcome(&src, 0, Tick(i64::MAX / 8)) {
            ScanResult::Made(list) => list.len(),
            _ => 0,
        };
        assert!(len <= MAX_PEAKS);
    }

    /// A source whose audio streams are different constants (0.1 for stream 0, 0.5 for stream 1).
    struct TwoStreams(filmcraft_media::MediaInfo);

    impl filmcraft_media::MediaSource for TwoStreams {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.0
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.1; frames]] })
        }
        fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            match stream {
                0 => self.audio(start, frames, sample_rate),
                1 => Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.5; frames]] }),
                _ => Err(filmcraft_media::MediaError::NoStream("audio")),
            }
        }
    }

    #[test]
    fn each_audio_stream_gets_its_own_waveform_peaks() {
        let info = filmcraft_media::MediaInfo {
            name: "two.mkv".into(),
            kind: filmcraft_media::MediaKind::Movie,
            duration: Tick(TICKS_PER_SECOND),
            video: None,
            audio_streams: Vec::new(),
            container: "mkv".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        let src = TwoStreams(info);
        let first = match source_peaks_outcome(&src, 0, Tick(TICKS_PER_SECOND)) {
            ScanResult::Made(list) => list,
            _ => panic!("stream 0 reads"),
        };
        let second = match source_peaks_outcome(&src, 1, Tick(TICKS_PER_SECOND)) {
            ScanResult::Made(list) => list,
            _ => panic!("stream 1 reads"),
        };
        assert!(!first.is_empty() && first.len() == second.len());
        assert!(first.iter().all(|&(_, hi)| (hi - 0.1).abs() < 1e-6), "stream 0 is the quiet one");
        assert!(second.iter().all(|&(_, hi)| (hi - 0.5).abs() < 1e-6), "stream 1 is its own audio, not stream 0 again");
        assert!(matches!(source_peaks_outcome(&src, 2, Tick(TICKS_PER_SECOND)), ScanResult::Failed), "a missing stream has no peaks");
    }

    /// A source that fails part-way (a bad packet after the first 4-second chunk): the peaks
    /// made so far are a prefix, not the waveform, so the scan reports failure instead of
    /// handing back a list the cache would install as complete.
    struct FailsAfterFirstChunk;

    impl filmcraft_media::MediaSource for FailsAfterFirstChunk {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            static INFO: std::sync::OnceLock<filmcraft_media::MediaInfo> = std::sync::OnceLock::new();
            INFO.get_or_init(|| filmcraft_media::MediaInfo {
                name: "bad.mkv".into(),
                kind: filmcraft_media::MediaKind::Movie,
                duration: Tick(8 * TICKS_PER_SECOND),
                video: None,
                audio_streams: Vec::new(),
                container: "mkv".into(),
                start_timecode: None,
                drop_frame_timecode: false,
                file_size: None,
            })
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            if start > 0 {
                Err(filmcraft_media::MediaError::Decode("bad packet".into()))
            } else {
                Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.25; frames]] })
            }
        }
        fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            let _ = stream;
            self.audio(start, frames, sample_rate)
        }
    }

    #[test]
    fn a_read_failure_part_way_is_not_a_complete_waveform() {
        let src = FailsAfterFirstChunk;
        assert!(matches!(source_peaks_outcome(&src, 0, Tick(8 * TICKS_PER_SECOND)), ScanResult::Failed), "the prefix must not pass as the whole waveform");
        assert!(matches!(source_peaks_outcome(&src, 0, Tick(TICKS_PER_SECOND)), ScanResult::Made(_)), "a fully covered span still reads");
    }

    /// A source counting its chunk reads and failing after the first: repeated requests
    /// through the real queue decode the first chunk once, settle, and only rescan
    /// after `forget` (the user's regeneration).
    struct CountingFail {
        info: filmcraft_media::MediaInfo,
        chunks: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl filmcraft_media::MediaSource for CountingFail {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.chunks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if start > 0 {
                Err(filmcraft_media::MediaError::Decode("bad packet".into()))
            } else {
                Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.25; frames]] })
            }
        }
        fn audio_stream(&self, _stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.audio(start, frames, sample_rate)
        }
    }

    #[test]
    fn a_failing_scan_is_not_resubmitted_until_forgotten() {
        let ctx = egui::Context::default();
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let chunks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let src = Arc::new(CountingFail {
            info: filmcraft_media::MediaInfo {
                name: "bad.mkv".into(),
                kind: filmcraft_media::MediaKind::Movie,
                duration: Tick(8 * TICKS_PER_SECOND),
                video: None,
                audio_streams: Vec::new(),
                container: "mkv".into(),
                start_timecode: None,
                drop_frame_timecode: false,
                file_size: None,
            },
            chunks: chunks.clone(),
        });
        let mut cache = PeakCache::default();
        let key = (ItemId(9), 0);
        let identity = ScanIdentity::for_test("bad.mkv");
        let dur = Tick(8 * TICKS_PER_SECOND);
        // three requests, as three repaints would make: only the first scans
        for _ in 0..3 {
            if cache.scan_settled(key, &identity) {
                continue;
            }
            let job_src = src.clone();
            let job_identity = identity.clone();
            cache.lane.ready(&ctx).unwrap().submit(key, Priority::VISIBLE, move |_| match source_peaks_outcome(&*job_src, 0, dur) {
                ScanResult::Made(list) => PeakJobResult::Made(Made { list, from: None, identity: Some(job_identity.clone()) }),
                ScanResult::Retry { peaks, next } => PeakJobResult::Retry { identity: job_identity, peaks, next },
                ScanResult::Failed => PeakJobResult::Failed { identity: Some(job_identity) },
            });
            let PeakCache { shown, made_from, failed, partial, lane, .. } = &mut cache;
            let queue = lane.existing().unwrap();
            while let Some(done) = queue.try_recv() {
                take(shown, made_from, failed, partial, done.key, done.result);
            }
        }
        assert_eq!(chunks.load(std::sync::atomic::Ordering::SeqCst), 2, "one scan (two chunks), then settled: no rescan loop, no partial waveform cached");
        assert!(cache.get(key).is_none());
        cache.forget(ItemId(9));
        assert!(!cache.scan_settled(key, &identity), "regeneration clears the settlement");
    }

    /// A source that defers its first read once because the bytes are still arriving
    /// (`pending::would_block`) and succeeds afterwards: the scan must retry without
    /// anything being settled, and once data has arrived produce a complete waveform.
    struct PendingOnceDirect {
        info: filmcraft_media::MediaInfo,
        pending_first: std::sync::atomic::AtomicBool,
    }

    impl filmcraft_media::MediaSource for PendingOnceDirect {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![0.25; frames]] })
        }
        fn audio_stream(&self, _stream: usize, _start: i64, _frames: usize, _sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            if self.pending_first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                // mark + WouldBlock + error, as `filmcraft_media::pending::would_block` produces
                let _err = filmcraft_media::pending::would_block();
                return Err(filmcraft_media::MediaError::Io("media data is still loading".into()));
            }
            self.audio(0, _frames, _sample_rate)
        }
    }

    #[test]
    fn a_pending_once_read_retries_and_completes_without_settling() {
        let info = filmcraft_media::MediaInfo {
            name: "web.wav".into(),
            kind: filmcraft_media::MediaKind::AudioOnly,
            duration: Tick(TICKS_PER_SECOND),
            video: None,
            audio_streams: Vec::new(),
            container: "wav".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        let src = PendingOnceDirect { info, pending_first: std::sync::atomic::AtomicBool::new(true) };
        let dur = Tick(TICKS_PER_SECOND);
        // first attempt: pending on the first read -> Retry, nothing settled, nothing made
        let (peaks, next) = match source_peaks_outcome(&src, 0, dur) {
            ScanResult::Retry { peaks, next } => (peaks, next),
            _ => panic!("first attempt defers"),
        };
        let (mut shown, mut made_from, mut failed, mut partial) = (HashMap::new(), HashMap::new(), HashMap::new(), HashMap::new());
        let key = (ItemId(11), 0);
        let identity = ScanIdentity::for_test("web.wav");
        take(&mut shown, &mut made_from, &mut failed, &mut partial, key, PeakJobResult::Retry { identity: identity.clone(), peaks, next });
        assert!(!failed.contains_key(&key), "a pending read must not settle");
        assert!(!shown.contains_key(&key), "no partial waveform");
        assert!(partial.contains_key(&key), "the (empty) progress is retained privately");
        // next attempt, after the data arrived: complete waveform, no manual retry
        match source_peaks_outcome(&src, 0, dur) {
            ScanResult::Made(list) => {
                assert!(!list.is_empty());
                take(&mut shown, &mut made_from, &mut failed, &mut partial, key, PeakJobResult::Made(Made { list, from: None, identity: Some(identity) }));
                assert!(shown.contains_key(&key), "a pending-then-served read produces a complete waveform");
                assert!(!failed.contains_key(&key));
                assert!(!partial.contains_key(&key), "completion drops the retained progress");
            }
            _ => panic!("second attempt completes"),
        }
    }

    /// A permanently failed scan settles its key (no resubmission churn) until a success clears it.
    #[test]
    fn a_failed_scan_settles_until_a_success_clears_it() {
        let (mut shown, mut made_from, mut failed, mut partial) = (HashMap::new(), HashMap::new(), HashMap::new(), HashMap::new());
        let key = (ItemId(9), 0);
        let identity = ScanIdentity::for_test("bad.mkv");
        take(&mut shown, &mut made_from, &mut failed, &mut partial, key, PeakJobResult::Failed { identity: Some(identity.clone()) });
        assert!(failed.contains_key(&key), "the failure is recorded");
        assert!(!shown.contains_key(&key), "nothing is put on show");
        take(&mut shown, &mut made_from, &mut failed, &mut partial, key, PeakJobResult::Retry { identity: identity.clone(), peaks: vec![], next: 0 });
        assert!(failed.contains_key(&key), "a retryable read leaves an existing settlement as it was");
        take(
            &mut shown,
            &mut made_from,
            &mut failed,
            &mut partial,
            key,
            PeakJobResult::Made(Made { list: vec![(-0.5, 0.5)], from: None, identity: Some(identity) }),
        );
        assert!(!failed.contains_key(&key), "a success clears the settlement");
        assert!(shown.contains_key(&key), "the made peaks are on show");
    }

    /// Forgetting an item's peaks (Generate Audio Waveform) also drops a result that finished but was not taken yet,
    /// so the next pump does not put the old peaks back; other items' results still arrive.
    #[test]
    fn forget_drops_a_finished_result_not_yet_taken() {
        let ctx = egui::Context::default();
        // jobs run as they are submitted, so both have finished before the forget
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let mut cache = PeakCache::default();
        let (old, other) = ((ItemId(7), 0), (ItemId(8), 0));
        {
            let queue = cache.lane.ready(&ctx).expect("a queue on the context's host");
            for key in [old, other] {
                queue.submit(key, Priority::VISIBLE, |_| PeakJobResult::Made(Made { list: vec![(-0.5, 0.5)], from: None, identity: None }));
            }
        }
        cache.forget(old.0);
        let PeakCache { shown, made_from, failed, partial, lane, .. } = &mut cache;
        if let Some(queue) = lane.existing() {
            while let Some(done) = queue.try_recv() {
                take(shown, made_from, failed, partial, done.key, done.result);
            }
        }
        assert!(cache.get(old).is_none(), "the forgotten item's finished result is gone");
        assert!(cache.get(other).is_some(), "another item's result is kept");
    }

    /// A deferral mark left by an earlier scan on this (reused) worker thread must not
    /// turn a later permanent failure into a retry: each scan consumes the stale mark
    /// on entry, so only its own reads count.
    #[test]
    fn a_stale_pending_mark_does_not_turn_a_permanent_failure_into_a_retry() {
        let info = filmcraft_media::MediaInfo {
            name: "web.wav".into(),
            kind: filmcraft_media::MediaKind::AudioOnly,
            duration: Tick(TICKS_PER_SECOND),
            video: None,
            audio_streams: Vec::new(),
            container: "wav".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        let pending = PendingOnceDirect { info, pending_first: std::sync::atomic::AtomicBool::new(true) };
        assert!(matches!(source_peaks_outcome(&pending, 0, Tick(TICKS_PER_SECOND)), ScanResult::Retry { .. }));
        assert!(filmcraft_media::pending::is_set(), "the deferral left its mark set");
        let failing = FailsAfterFirstChunk;
        assert!(
            matches!(source_peaks_outcome(&failing, 0, Tick(8 * TICKS_PER_SECOND)), ScanResult::Failed),
            "a permanent failure after a stale mark still fails, not retries"
        );
    }

    /// A source counting its chunk reads and deferring once at the second chunk
    /// (bytes still arriving): the retry resumes from the retained prefix instead of
    /// restarting at sample zero, and completes without manual regeneration.
    struct PendingAtSecondChunk {
        info: filmcraft_media::MediaInfo,
        chunks: Arc<std::sync::atomic::AtomicUsize>,
        deferred: std::sync::atomic::AtomicBool,
        level: f32,
    }

    impl filmcraft_media::MediaSource for PendingAtSecondChunk {
        fn info(&self) -> &filmcraft_media::MediaInfo {
            &self.info
        }
        fn video_frame(&self, _req: filmcraft_media::FrameRequest) -> filmcraft_media::Result<Arc<filmcraft_frame::VideoFrame>> {
            Err(filmcraft_media::MediaError::NoStream("video"))
        }
        fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.chunks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if start > 0 && self.deferred.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let _err = filmcraft_media::pending::would_block();
                return Err(filmcraft_media::MediaError::Io("media data is still loading".into()));
            }
            Ok(filmcraft_frame::AudioBuffer { sample_rate, channels: vec![vec![self.level; frames]] })
        }
        fn audio_stream(&self, _stream: usize, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
            self.audio(start, frames, sample_rate)
        }
    }

    #[test]
    fn a_deferred_scan_resumes_from_retained_progress() {
        let ctx = egui::Context::default();
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let chunks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let src = Arc::new(PendingAtSecondChunk {
            info: filmcraft_media::MediaInfo {
                name: "web.wav".into(),
                kind: filmcraft_media::MediaKind::AudioOnly,
                duration: Tick(8 * TICKS_PER_SECOND),
                video: None,
                audio_streams: Vec::new(),
                container: "wav".into(),
                start_timecode: None,
                drop_frame_timecode: false,
                file_size: None,
            },
            chunks: chunks.clone(),
            deferred: std::sync::atomic::AtomicBool::new(true),
            level: 0.25,
        });
        let mut cache = PeakCache::default();
        let key = (ItemId(10), 0);
        let identity = ScanIdentity::for_test("web.wav");
        let dur = Tick(8 * TICKS_PER_SECOND);
        // requests as repaints would make them: the first defers at chunk 2, the next resumes and completes
        for _ in 0..3 {
            if cache.scan_settled(key, &identity) || cache.get(key).is_some() {
                continue;
            }
            let resume = retained_resume(&cache.partial, key, &identity);
            let job_src = src.clone();
            let job_identity = identity.clone();
            cache.lane.ready(&ctx).unwrap().submit(key, Priority::VISIBLE, move |_| match source_peaks_outcome_from(&*job_src, 0, dur, resume, &|_| true) {
                ScanResult::Made(list) => PeakJobResult::Made(Made { list, from: None, identity: Some(job_identity.clone()) }),
                ScanResult::Retry { peaks, next } => PeakJobResult::Retry { identity: job_identity, peaks, next },
                ScanResult::Failed => PeakJobResult::Failed { identity: Some(job_identity) },
            });
            let PeakCache { shown, made_from, failed, partial, lane, .. } = &mut cache;
            let queue = lane.existing().unwrap();
            while let Some(done) = queue.try_recv() {
                take(shown, made_from, failed, partial, done.key, done.result);
            }
        }
        // chunk reads: first chunk once, second chunk deferred once then served = 3, not 4 (no restart from zero)
        assert_eq!(chunks.load(std::sync::atomic::Ordering::SeqCst), 3, "the retry resumes at chunk 2 instead of rescanning from sample zero");
        let peaks = cache.get(key).expect("a complete waveform after the deferral resolves");
        assert_eq!(peaks.len(), 8 * 48_000 / 256, "the whole span, nothing lost");
        assert!(!cache.scan_settled(key, &identity));
        assert!(!cache.partial.contains_key(&key), "completion drops the retained progress");
    }

    /// A scan deferred on one file, then the same item relinked to another file (same duration
    /// and size): the retry must not resume the old file's retained prefix into the new file.
    /// The finished peaks come only from the new source, read from sample zero.
    #[test]
    fn a_deferred_scan_relinked_to_another_source_restarts_on_the_new_source() {
        let ctx = egui::Context::default();
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let info = |name: &str| filmcraft_media::MediaInfo {
            name: name.into(),
            kind: filmcraft_media::MediaKind::AudioOnly,
            duration: Tick(8 * TICKS_PER_SECOND),
            video: None,
            audio_streams: Vec::new(),
            container: "wav".into(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        let old_chunks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let old_src = Arc::new(PendingAtSecondChunk {
            info: info("old.wav"),
            chunks: old_chunks.clone(),
            deferred: std::sync::atomic::AtomicBool::new(true),
            level: 0.25,
        });
        let new_chunks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let new_src = Arc::new(PendingAtSecondChunk {
            info: info("new.wav"),
            chunks: new_chunks.clone(),
            deferred: std::sync::atomic::AtomicBool::new(false),
            level: 0.75,
        });
        let old_identity = ScanIdentity::for_test("old.wav");
        let new_identity = ScanIdentity::for_test("new.wav");
        let mut cache = PeakCache::default();
        let key = (ItemId(12), 0);
        let dur = Tick(8 * TICKS_PER_SECOND);
        // the item as successive passes see it: first on the old file, then relinked to the new one
        for (job_src, identity) in [(old_src.clone(), old_identity.clone()), (new_src.clone(), new_identity.clone())] {
            let resume = retained_resume(&cache.partial, key, &identity);
            let job_identity = identity.clone();
            cache.lane.ready(&ctx).unwrap().submit(key, Priority::VISIBLE, move |_| match source_peaks_outcome_from(&*job_src, 0, dur, resume, &|_| true) {
                ScanResult::Made(list) => PeakJobResult::Made(Made { list, from: None, identity: Some(job_identity.clone()) }),
                ScanResult::Retry { peaks, next } => PeakJobResult::Retry { identity: job_identity, peaks, next },
                ScanResult::Failed => PeakJobResult::Failed { identity: Some(job_identity) },
            });
            let PeakCache { shown, made_from, failed, partial, lane, .. } = &mut cache;
            let queue = lane.existing().unwrap();
            while let Some(done) = queue.try_recv() {
                take(shown, made_from, failed, partial, done.key, done.result);
            }
        }
        assert_eq!(old_chunks.load(std::sync::atomic::Ordering::SeqCst), 2, "the old file was read up to its deferral, then left");
        assert_eq!(new_chunks.load(std::sync::atomic::Ordering::SeqCst), 2, "the new file was read from sample zero, both chunks");
        let peaks = cache.get(key).expect("a complete waveform from the relinked source");
        assert_eq!(peaks.len(), 8 * 48_000 / 256, "the whole span");
        assert!(peaks.iter().all(|&(_, hi)| hi == 0.75), "every peak is the new source's, none of the old file's retained prefix (0.25)");
        assert_eq!(cache.shown.get(&key).and_then(|p| p.identity.as_ref()), Some(&new_identity), "the shown peaks bind to the new source");
        assert!(!cache.partial.contains_key(&key), "completion drops the retained progress");
    }

    /// A nested sequence's peaks sit on the 48 kHz grid the painter reads at any rate: a click a minute in lands in
    /// the peak a minute in at 44.1 kHz as at 48 kHz.
    #[test]
    fn nested_peaks_keep_a_sound_in_place_at_44_1_khz() {
        for sr in [44_100u32, 48_000] {
            let click = i64::from(sr) * 60;
            let peaks =
                grid_peaks(sr, i64::from(sr) * 61, |start, n| Some((start..start + n as i64).map(|i| if i == click { 1.0 } else { 0.0 }).collect())).unwrap();
            let at = peaks.iter().position(|(_, hi)| *hi > 0.5).expect("the click has a peak");
            assert_eq!(at, 60 * 48_000 / 256, "at {sr} Hz the click is a minute in");
            assert_eq!(peaks.len(), (61 * 48_000_usize).div_ceil(256), "61 s of peaks at {sr} Hz");
        }
    }

    #[test]
    fn a_nested_sequences_peak_key_changes_with_its_sound_and_not_without() {
        let mut s = filmcraft_engine::Session::default();
        s.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let seq_id = s.state.active_sequence.expect("the demo has an active sequence");
        let before = sequence_audio_key(&s.project, seq_id);
        assert_eq!(sequence_audio_key(&s.project, seq_id), before, "the same sequence keeps its key");
        let mut project = (*s.project).clone();
        let clip = project.sequence_mut(seq_id).and_then(|q| q.audio_tracks.iter_mut().flat_map(|t| &mut t.items).next()).expect("the demo has an audio clip");
        clip.start += Tick(TICKS_PER_SECOND);
        assert_ne!(sequence_audio_key(&project, seq_id), before, "moving a sound is a new sound");
    }

    /// An item relinked to an unavailable source (a subclip whose parent is gone) hides the
    /// waveform cached for its old source instead of showing it again; relinking it to another
    /// source scans afresh, and only the new waveform appears.
    #[test]
    fn relinking_to_an_unavailable_source_hides_the_cached_waveform() {
        use filmcraft_project::{ItemKind, Label};
        use filmcraft_time::TimeRange;
        let ctx = egui::Context::default();
        // jobs run as they are submitted, so a pass's scan has finished before the next pump
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", serde_json::json!({})).unwrap();
        let media = |s: &filmcraft_engine::Session, name: &str| s.project.items.values().find(|i| i.name == name).map(|i| i.id);
        let (first, second) =
            (media(&session, "Bars and Tone").expect("the demo's tone"), media(&session, "Universal Counting Leader").expect("the demo's leader"));
        let sub = Arc::make_mut(&mut session.project).add_item(
            "relinked",
            Label::Lavender,
            ItemKind::Subclip { parent: first, range: TimeRange::new(Tick::ZERO, Tick(TICKS_PER_SECOND)), restrict_trims: false },
            None,
        );
        let mut app = FilmcraftApp::new(session, &ctx);
        let key = (sub, 0);

        // one pass as the Timeline runs it: the pump builds the queue, the painter asks, the next pump takes the result
        pump_peaks(&mut app, &ctx);
        assert!(app.tl.peaks.request(&app, Some(&ctx), sub, 0).is_none(), "the first ask submits the scan");
        pump_peaks(&mut app, &ctx);
        let before = app.tl.peaks.get(key).expect("the subclip's waveform is cached");

        // Relink it to an unavailable source: its parent is gone, so the source lookup gives None.
        // The old waveform must be hidden, though it stays cached for the source it was made from.
        {
            let project = Arc::make_mut(&mut app.session.project);
            let ItemKind::Subclip { parent, .. } = &mut project.item_mut(sub).unwrap().kind else { panic!("still a subclip") };
            *parent = ItemId(999_999);
        }
        assert!(app.session.source_and_audio_path(sub).is_none(), "a subclip of a missing source resolves to nothing");
        assert!(app.tl.peaks.request(&app, Some(&ctx), sub, 0).is_none(), "an unavailable source shows no waveform");
        assert_eq!(app.tl.peaks.get(key).as_deref(), Some(before.as_ref()), "the old peaks stay cached, only hidden");

        // Relink it to another source: the next ask scans that one, and only its waveform appears.
        {
            let project = Arc::make_mut(&mut app.session.project);
            let ItemKind::Subclip { parent, .. } = &mut project.item_mut(sub).unwrap().kind else { panic!("still a subclip") };
            *parent = second;
        }
        assert!(app.tl.peaks.request(&app, Some(&ctx), sub, 0).is_none(), "the new source is scanned, not the old shown");
        pump_peaks(&mut app, &ctx);
        let after = app.tl.peaks.request(&app, Some(&ctx), sub, 0).expect("the new source's waveform shows");
        assert_ne!(after.as_ref(), before.as_ref(), "the waveform on show is the new source's");
    }
}
