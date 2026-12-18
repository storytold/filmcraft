//! Linked Program monitor. Preview never waits for a new renderer after export.
//! One or two independently budgeted slots share a single ordered renderer.
//! While a result waits for presentation the renderer can start the next job.
use crate::{
    FilmcraftApp, FrameKey,
    frames::{GpuPlan, Lookback, PlaybackWindow},
};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant, SystemTime};

mod resume;
mod worker;

use crate::link::{self, Client};

// An older revision, a different scale or a direction change must never
// trigger a prediction for the wrong frame.
fn lag(done: FrameKey, due: FrameKey, next: FrameKey) -> u64 {
    if (FrameKey { frame: due.frame, ..done }) != due || (FrameKey { frame: due.frame, ..next }) != due {
        return 0;
    }
    lag_steps(done.frame, due.frame, next.frame)
}

fn lag_steps(done: i64, due: i64, next: i64) -> u64 {
    match next.checked_sub(due) {
        Some(1) if done < due => due.abs_diff(done),
        Some(-1) if done > due => due.abs_diff(done),
        _ => 0,
    }
}

// Only a frame between the last displayed picture and the playhead can
// advance playback. A jump past the displayed picture starts a new window.
fn advances(candidate: i64, due: i64, shown: Option<i64>, back: Lookback) -> bool {
    let behind = |frame| if back.dir < 0 { frame > due } else { frame < due };
    behind(candidate)
        && candidate.abs_diff(due) <= back.frames.max(0) as u64
        && shown.is_none_or(|old| !behind(old) && old != due || candidate.abs_diff(due) < old.abs_diff(due))
}

fn useful(candidate: FrameKey, due: FrameKey, shown: Option<FrameKey>, playback: Option<Lookback>) -> bool {
    if candidate == due {
        return true;
    }
    let same_view = |k| (FrameKey { frame: due.frame, ..k }) == due;
    same_view(candidate) && playback.is_some_and(|back| advances(candidate.frame, due.frame, shown.filter(|&k| same_view(k)).map(|k| k.frame), back))
}

// A slow older frame may finish normally while a free lane takes the
// exact frame. Never fill both lanes with speculative lookbacks.
fn can_start(candidate: FrameKey, due: FrameKey, busy: bool, shown: Option<FrameKey>, playback: Option<Lookback>) -> bool {
    candidate == due || (!busy && useful(candidate, due, shown, playback))
}

// Bounded, opt-in. Time until consumption includes intentional waits for
// the playback clock. A successful poll includes display command encoding.
// These are wall times, not GPU timestamps. Sort only on a stats request.
#[derive(Default)]
struct PlaybackTimings {
    samples: std::collections::VecDeque<[u64; 6]>,
    count: u64,
}
impl PlaybackTimings {
    fn record(&mut self, times: [u64; 6]) {
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*TRACE.get_or_init(|| std::env::var_os("CRAFT_GPU_TRACE_MS").is_some()) {
            return;
        }
        if self.samples.len() >= 256 {
            self.samples.pop_front();
        }
        self.samples.push_back(times);
        self.count += 1;
    }

    fn stats(&self) -> Value {
        if self.samples.is_empty() {
            return Value::Null;
        }
        let distribution = |index: usize| {
            let mut values: Vec<_> = self.samples.iter().map(|r| r[index]).collect();
            values.sort_unstable();
            let pct = |percent: usize| values[(percent * values.len()).div_ceil(100) - 1];
            json!({"median":pct(50),"p95":pct(95)})
        };
        json!({"count":self.count,"window":self.samples.len(),"publishNs":distribution(0),
            "untilConsumedNs":distribution(1),"displayPollNs":distribution(2),
            "pipeReplyNs":distribution(3),"gpuSubmitNs":distribution(4),"readyToPollNs":distribution(5)})
    }
}
struct Pending {
    key: FrameKey,
    revision: u64,
    run: u64,
    size: (u32, u32),
    started: Instant,
    publish_ns: u64,
    direction: Option<i64>,
    predicted: bool,
    output: Option<worker::Output>,
    cancelled: bool,
    cpu: bool,
}
impl Pending {
    fn hold<const N: usize>(&self, revision: u64, run: u64, direction: Option<i64>, ahead: [Option<FrameKey>; N]) -> bool {
        !self.cancelled && self.predicted && self.run == run && self.direction == direction && self.revision == revision && ahead.contains(&Some(self.key))
    }

    fn can_show(&self, revision: u64, run: u64, due: FrameKey, shown: Option<FrameKey>, playback: Option<Lookback>) -> bool {
        !self.cancelled
            && self.revision == revision
            && (self.key == due || (self.run == run && self.direction == playback.map(|back| back.dir) && useful(self.key, due, shown, playback)))
    }
}
// The worker queues its reply before it wakes us. A paint may already have
// consumed that reply and submitted another request by the time the wake
// arrives. Count the ordered notifications instead of reusing a ready flag.
#[derive(Default)]
struct Replies {
    submitted: u64,
    delivered: Arc<AtomicU64>,
}

impl Replies {
    // Install one callback for this single-lane client. A failed submission
    // retires the entire session, including these counters.
    fn submit(&mut self) -> Option<impl Fn() + Send + Sync + 'static + use<>> {
        self.submitted = self.submitted.wrapping_add(1);
        (self.submitted == 1).then(|| {
            let delivered = self.delivered.clone();
            move || {
                delivered.fetch_add(1, Ordering::Release);
            }
        })
    }

    fn ready(&self) -> bool {
        self.delivered.load(Ordering::Acquire) == self.submitted
    }
}

// A submitted display view owns its texture independently of the link
// buffer. Only worker output has that guarantee. Foreground submissions
// must continue to hold their lane until the monitor consumes the result.
#[derive(Default)]
struct Ready {
    pictures: Vec<Pending>,
}

impl Ready {
    fn take_due(
        &mut self,
        revision: u64,
        run: u64,
        key: FrameKey,
        shown: Option<FrameKey>,
        completion: Option<Lookback>,
        ahead: [Option<FrameKey>; 4],
    ) -> Option<Pending> {
        let mut best: Option<Pending> = None;
        let mut i = 0;
        while i < self.pictures.len() {
            if self.pictures[i].hold(revision, run, completion.map(|back| back.dir), ahead) {
                i += 1;
                continue;
            }
            let p = self.pictures.swap_remove(i);
            if p.can_show(revision, run, key, best.as_ref().map(|p| p.key).or(shown), completion) {
                best = Some(p);
            }
        }
        best
    }
}

// Never let a recovery request and a second prediction occupy both slots
// while an exact plan is available. If still decoding, keep a slot free
// after sending the first prediction. A single slot retains catch-up.
fn prediction_index(covered: bool, recover: bool, two: bool, exact_plan: bool, queued: [bool; 4]) -> Option<usize> {
    if !covered && ((!recover && !queued[0]) || (two && (exact_plan || queued[0]))) {
        return None;
    }
    queued.iter().position(|v| !*v)
}

struct Lane {
    client: Client,
    replies: Replies,
    pending: Option<Pending>,
}
struct Session {
    lanes: Vec<Lane>,
    worker: Option<worker::Renderer>,
    offload: bool,
    buffer_views: bool,
    ready: Ready,
    path: PathBuf,
    modified: SystemTime,
    checked: Instant,
}
type Connection = Result<(Vec<Client>, PathBuf), String>;
impl Session {
    fn open((clients, path): (Vec<Client>, PathBuf)) -> Result<Self, String> {
        if !(1..=2).contains(&clients.len()) {
            return Err("invalid linked preview slot count".into());
        }
        let modified = path.metadata().and_then(|m| m.modified()).map_err(|e| e.to_string())?;
        let lanes: Vec<_> = clients.into_iter().map(|client| Lane { client, replies: Replies::default(), pending: None }).collect();
        let offload = lanes.len() == 2 && std::env::var("FILMCRAFT_LINK_UI_SUBMIT").as_deref() != Ok("1");
        let buffer_views = offload && std::env::var("FILMCRAFT_LINK_READY_QUEUE").as_deref() != Ok("0");
        Ok(Self { lanes, path, modified, checked: Instant::now(), worker: None, offload, buffer_views, ready: Ready::default() })
    }

    fn receives_frames(&self) -> bool {
        self.lanes.iter().all(|l| l.client.receives_frames())
    }

    fn transfers(&self) -> link::Transfers {
        let mut total = link::Transfers::default();
        for lane in &self.lanes {
            total.add(lane.client.transfers());
        }
        total
    }

    fn pending(&self) -> impl Iterator<Item = &Pending> {
        self.lanes.iter().filter_map(|l| l.pending.as_ref()).chain(&self.ready.pictures)
    }
}
type OpenJob = Box<dyn FnOnce(&AtomicBool) -> Result<(Vec<Client>, PathBuf), link::OpenError> + Send>;
type Reopen = fn() -> Option<OpenJob>;
#[derive(Default)]
pub(crate) struct Preview {
    reopen: Option<Reopen>,
    opening: Option<resume::Opening<Session>>,
    suspended: bool,
    retry_after: Option<Instant>,
    pauses: u64,
    resumes: u64,
    session: Option<Session>,
    worker_totals: Arc<worker::Totals>,
    run: u64,
    // Start and latest snapped playhead written by the transport, not the
    // smoothed timeline cursor. A seek can occur between any two paints.
    clock: Option<(Tick, Tick)>,
    scheduled: Option<(FrameKey, PlaybackWindow)>,
    coalesced_schedules: u64,
    submitted: u64,
    prefetched: u64,
    overlapping: u64,
    paired_ready: u64,
    buffered: u64,
    buffered_used: u64,
    peak_buffered: usize,
    exact_retries: u64,
    cancelled: u64,
    late: u64,
    missed_steps: u64,
    audio_jumps: u64,
    retained_predictions: u64,
    unfinished_predictions: u64,
    max_boundary_overrun: Tick,
    replies_without_plan: u64,
    no_plan: u64,
    no_exact_plan: u64,
    max_paint_gap_ns: u64,
    last_paint: Option<Instant>,
    playback: PlaybackTimings,
    discarded: PlaybackTimings,
    recoveries: u64,
    completed: u64,
    shown: u64,
    skipped: u64,
    failures: u64,
    revision: u64,
    shown_revision: u64,
    validation_hash: Option<u64>,
    validation_reads: u64,
    bytes: u64,
    elapsed_ns: u64,
    max_ns: u64,
    frame: Option<i64>,
    size: (u32, u32),
}
impl Preview {
    pub(crate) fn reset_clock(&mut self, start: Option<Tick>) {
        self.run = self.run.wrapping_add(1);
        self.clock = start.map(|tick| (tick, tick));
        self.scheduled = None;
    }

    /// The device reports whole audio buffers. A refresh just before a video
    /// boundary followed by one just after the next can skip a waiting picture.
    /// Allow a single intervening prediction a short grace period. Always use
    /// absolute device time for the limit so corrections cannot accumulate.
    pub(crate) fn picture_time(&mut self, before: Tick, audio: Tick, rate: FrameRate) -> Tick {
        let Some(s) = &self.session else { return audio };
        let desired = rate.frame_at(before).saturating_add(1);
        let Some((p, ready)) = s
            .lanes
            .iter()
            .filter_map(|l| l.pending.as_ref().map(|p| (p, l.replies.ready())))
            .chain(s.ready.pictures.iter().map(|p| (p, true)))
            .filter(|(p, _)| !p.cancelled)
            .min_by_key(|(p, _)| p.key.frame.abs_diff(desired))
        else {
            return audio;
        };
        let current = p.predicted && p.run == self.run && p.revision == self.revision && p.direction == Some(1);
        self.retime_prediction(before, audio, rate, current, p.key.frame, ready)
    }

    fn retime_prediction(&mut self, before: Tick, audio: Tick, rate: FrameRate, current: bool, prediction: i64, ready: bool) -> Tick {
        if self.clock.map(|(_, expected)| expected) != Some(before) || rate.frames_between(before, audio) != 2 {
            return audio;
        }
        self.audio_jumps += 1;
        let overrun = audio - rate.snap(audio);
        let grace = crate::program_worker::boundary_grace(rate);
        if !current || prediction != rate.frame_at(before).saturating_add(1) || overrun > grace {
            return audio;
        }
        // Grace is for a picture we can present now. A slow composition
        // should finish normally while the playhead follows the device.
        if !ready {
            self.unfinished_predictions += 1;
            return audio;
        }
        self.retained_predictions += 1;
        self.max_boundary_overrun = self.max_boundary_overrun.max(overrun);
        rate.tick_of(prediction)
    }

    pub(crate) fn advance_clock(&mut self, before: Tick, after: Tick, speed: f64) {
        if let Some((start, expected)) = self.clock
            && before == expected
            && (if speed < 0.0 { after <= before } else { after >= before })
        {
            self.clock = Some((start, after));
        } else {
            self.reset_clock(Some(after));
        }
    }

    // A linked result may take much longer than a FilmCraft source fetch.
    // Only completed work gets this wider window. Without a verified clock,
    // keep the normal source lookback. Never cross the start of this run.
    fn completion_window(&mut self, playhead: Option<Tick>, rate: FrameRate, due: i64, playback: Option<Lookback>) -> Option<Lookback> {
        let Some((start, expected)) = self.clock else { return playback };
        if playhead != Some(expected) || rate.frame_at(expected) != due {
            self.reset_clock(None);
            // A direct seek after the clock advanced: only ask for the new
            // position on this paint. The next clock tick starts another run.
            return playback.map(|back| Lookback { frames: 0, ..back });
        }
        let first = rate.frame_at(start);
        playback.map(|back| Lookback { frames: if back.dir < 0 { first.saturating_sub(due) } else { due.saturating_sub(first) }, dir: back.dir })
    }

    pub(crate) fn suspended(&self) -> bool {
        self.suspended
    }
    pub fn active(&self) -> bool {
        self.session.is_some()
    }
    // A reply or a completed prefetch wakes the monitor again at the same
    // playhead. Poll every time, but avoid walking the whole prefetch queue
    // again when the exact plan is cached. A miss always retries the queue.
    pub(crate) fn needs_schedule(&mut self, demand: Option<(FrameKey, PlaybackWindow)>, exact: bool) -> bool {
        let repeated = exact && demand.is_some() && self.scheduled == demand;
        self.scheduled = demand;
        self.coalesced_schedules += u64::from(repeated);
        demand.is_some() && !repeated
    }
    pub(crate) fn report(&self, gpu: &mut Value) {
        gpu["linkedPreview"] = self.stats();
        self.worker_totals.report(gpu);
    }
    pub fn stats(&self) -> Value {
        let mut stats = json!({"previewSlots":self.session.as_ref().map_or(0, |s| s.lanes.len()),"overlapSubmissions":self.overlapping,
               "pairedReady":self.paired_ready,"cancelledRequests":self.cancelled,"audioTwoFrameSteps":self.audio_jumps,"retainedPredictions":self.retained_predictions,"unfinishedPredictions":self.unfinished_predictions,"maxBoundaryOverrunMs":self.max_boundary_overrun.seconds()*1000.0,
               "discardedTiming":self.discarded.stats(),"coalescedSchedules":self.coalesced_schedules,"noPlanPolls":self.no_plan,"inexactPlanPolls":self.no_exact_plan,
               "repliesWithoutPlan":self.replies_without_plan,"maxPaintGapNs":self.max_paint_gap_ns,"suspended":self.suspended,"reopening":self.opening.is_some(),"pauses":self.pauses,"resumes":self.resumes,"late":self.late,"missedSteps":self.missed_steps,"playbackTiming":self.playback.stats(),"recoveryRequests":self.recoveries,"active":self.active(),"prefetched":self.prefetched,"submitted":self.submitted,"completed":self.completed,"shown":self.shown,
               "skipped":self.skipped,"failures":self.failures,"revision":self.revision,"shownRevision":self.shown_revision,
               "bytesPerDirection":self.bytes,"transport":self.session.as_ref().map(|s| if s.receives_frames() {"shared-device"}else{"local-wgpu"}),
               "ipcPayload":self.session.as_ref().map(|s| if s.receives_frames() {"none"}else{"parameters"}),
               "transfers":self.session.as_ref().map(Session::transfers),"responseNs":self.elapsed_ns,"maxResponseNs":self.max_ns,
               "frame":self.frame,"size":self.size,"validationHash":self.validation_hash,"validationReads":self.validation_reads});
        stats["readyQueue"] = json!({"buffered":self.buffered,"presented":self.buffered_used,"peak":self.peak_buffered,"exactRetries":self.exact_retries});
        stats
    }
}
impl FilmcraftApp {
    /// Release the link buffers while a foreground export owns
    /// the device. Retain the last display texture, not the live worker.
    pub(crate) fn prioritize_export(&mut self, exporting: bool, ctx: &egui::Context) {
        let Some(g) = self.gpu.as_mut() else { return };
        let Some(reopen) = g.link.reopen else { return };
        if exporting {
            g.link.retry_after = None;
        }
        if exporting && !g.link.suspended {
            g.link.suspended = true;
            self.frames.stop_prefetch();
            g.link.last_paint = None;
            g.link.scheduled = None;
            g.link.pauses += 1;
            if let Some(s) = g.link.session.take() {
                g.link.skipped += s.pending().count() as u64;
                drop(s);
            }
            ctx.request_repaint();
        }
        if !g.link.suspended {
            return;
        }

        // Retain the last texture until the new session is ready. If another
        // export starts during setup, drain that job before starting a fresh
        // one. Never install a session opened for an earlier export.
        let result = if let Some(opening) = &g.link.opening {
            match opening.poll(exporting) {
                resume::Progress::Pending => {
                    ctx.request_repaint_after(Duration::from_millis(200));
                    return;
                }
                resume::Progress::Superseded => {
                    g.link.opening = None;
                    ctx.request_repaint();
                    return;
                }
                resume::Progress::Complete(result) => {
                    g.link.opening = None;
                    result
                }
            }
        } else {
            if exporting {
                return;
            }
            if let Some(deadline) = g.link.retry_after.take()
                && let Some(delay) = deadline.checked_duration_since(Instant::now())
            {
                g.link.retry_after = Some(deadline);
                ctx.request_repaint_after(delay);
                return;
            }
            let Some(work) = reopen() else {
                // A background export still holds the session lock.
                ctx.request_repaint_after(Duration::from_millis(50));
                return;
            };
            let wake = ctx.clone();
            match resume::Opening::start(
                move |cancelled| work(cancelled).and_then(|connection| Session::open(connection).map_err(Into::into)),
                move || wake.request_repaint(),
            ) {
                Ok(opening) => {
                    g.link.opening = Some(opening);
                    ctx.request_repaint_after(Duration::from_millis(200));
                    return;
                }
                Err(error) => Err(link::OpenError::Failed(error.to_string())),
            }
        };
        if matches!(result, Err(link::OpenError::Busy(_))) {
            // Keep the last complete texture. At most one background opener
            // exists, with a pause between bounded admission attempts.
            let delay = Duration::from_millis(500);
            g.link.retry_after = Instant::now().checked_add(delay);
            ctx.request_repaint_after(delay);
            return;
        }
        let result = result.map_err(link::OpenError::message);
        g.link.suspended = false;
        g.last_key = None;
        g.link.shown_revision = 0;
        g.link.validation_hash = None;
        if result.is_ok() {
            g.link.resumes += 1;
        }
        self.install_session(result, Some(reopen));
        ctx.request_repaint();
    }
    pub fn install_preview(&mut self, link: Connection, reopen: Option<Reopen>) {
        self.install_session(link.and_then(Session::open), reopen);
    }
    fn install_session(&mut self, session: Result<Session, String>, reopen: Option<Reopen>) {
        match (self.gpu.as_mut(), session) {
            (Some(g), Ok(s)) => {
                g.link.session = Some(s);
                g.link.scheduled = None;
                g.link.reopen = reopen;
                g.link.revision = g.link.revision.saturating_add(1);
                if reopen.is_none() {
                    self.status(tl!("Linked effects are active in GPU preview only. Exports exclude them."));
                }
            }
            (g, other) => {
                if let Err(e) = other {
                    log::warn!("Linked preview unavailable: {e}");
                }
                if let Some(g) = g {
                    g.link.reopen = reopen;
                    g.link.failures += 1;
                }
                self.status(tl!("Linked preview unavailable. Showing the original sequence."));
            }
        }
    }

    pub(crate) fn linked_picture(
        &mut self,
        ctx: &egui::Context,
        key: FrameKey,
        rate: filmcraft_time::FrameRate,
        found: Option<(FrameKey, &Arc<GpuPlan>)>,
        playback: Option<Lookback>,
        ahead: [Option<FrameKey>; 4],
    ) -> (Option<egui::TextureId>, Option<FrameKey>) {
        let Some(g) = self.gpu.as_mut() else { return (None, None) };
        let started = Instant::now();
        let link = &mut g.link;
        let next = ahead[0];
        let playing = playback.is_some();
        let direction = playback.map(|back| back.dir);
        let completion = link.completion_window(playing.then(|| self.session.playhead()), rate, key.frame, playback);
        let request_window = playback.zip(completion).map(|(back, run)| Lookback { frames: back.frames.min(run.frames), ..back });
        if playing {
            if let Some(last) = link.last_paint.replace(started) {
                link.max_paint_gap_ns = link.max_paint_gap_ns.max(started.duration_since(last).as_nanos() as u64);
            }
            link.no_plan += u64::from(found.is_none());
            link.no_exact_plan += u64::from(found.is_some_and(|(k, _)| k != key));
        } else {
            link.last_paint = None;
        }
        let mut finished = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> link::Result<()> {
            if g.broken.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("GPU unavailable".into());
            }
            let s = link.session.as_mut().ok_or("linked preview closed")?;
            if s.checked.elapsed() >= Duration::from_millis(200) {
                s.checked = Instant::now();
                let modified = s.path.metadata()?.modified()?;
                if modified != s.modified {
                    link.revision += 1;
                    s.modified = modified;
                }
            }
            let shown = g.last_key.filter(|_| link.shown_revision == link.revision);
            let held = s.ready.pictures.len();
            let buffered = s.ready.take_due(link.revision, link.run, key, shown, completion, ahead);
            link.skipped += (held - s.ready.pictures.len() - usize::from(buffered.is_some())) as u64;
            // Consume the closest useful result first. A late older reply must
            // never overwrite it. Hold future outputs until the clock is due.
            s.lanes.sort_unstable_by_key(|l| l.pending.as_ref().map_or(u64::MAX, |p| p.key.frame.abs_diff(key.frame)));
            let mut ready = s.lanes.iter().filter(|l| l.pending.as_ref().is_some_and(|p| !p.cancelled) && l.replies.ready()).count();
            for lane in &mut s.lanes {
                let Some(p) = &mut lane.pending else { continue };
                let park = p.hold(link.revision, link.run, direction, ahead);
                if park && !(s.buffer_views && s.ready.pictures.len() < 2 && p.output.is_some() && lane.replies.ready()) {
                    continue;
                }
                let visible = buffered.as_ref().map(|p| p.key).or(shown);
                let current = !park && finished.is_none() && p.can_show(link.revision, link.run, key, visible, completion);
                if !park && !current && !p.cancelled && !lane.replies.ready() {
                    lane.client.cancel_preview();
                    p.cancelled = true;
                    link.cancelled += 1;
                }
                let mut display = None;
                let poll_started = Instant::now();
                let mut phases = None;
                if !lane.client.poll_timed(
                    &mut |buffer| {
                        if current {
                            display = match &p.output {
                                Some(output) => output.get().cloned(),
                                None => g.compositor.display_linear_buffer(p.size.0, p.size.1, buffer),
                            };
                        }
                    },
                    &mut |times| phases = Some(times),
                )? {
                    continue;
                }
                if (current || park) && ready == 2 {
                    link.paired_ready += 1;
                }
                ready = ready.saturating_sub(1);
                let display_ns = poll_started.elapsed().as_nanos() as u64;
                let latency = p.started.elapsed().as_nanos() as u64;
                if (!current || p.direction.is_some())
                    && let Some((sent, received, ready)) = phases
                {
                    let timings = if current || park { &mut link.playback } else { &mut link.discarded };
                    timings.record([
                        p.publish_ns,
                        latency,
                        display_ns,
                        received.duration_since(sent).as_nanos() as u64,
                        ready.duration_since(received).as_nanos() as u64,
                        poll_started.saturating_duration_since(ready).as_nanos() as u64,
                    ]);
                }
                link.elapsed_ns += latency;
                link.max_ns = link.max_ns.max(latency);
                link.completed += 1;
                link.replies_without_plan += u64::from(found.is_none());
                // Only a published reply represents a complete handoff.
                // A cancelled job can have skipped rendering altogether.
                if phases.is_some() {
                    link.bytes += u64::from(p.size.0) * u64::from(p.size.1) * 16;
                }
                if park {
                    s.ready.pictures.push(lane.pending.take().ok_or("missing buffered picture")?);
                    link.buffered += 1;
                    link.peak_buffered = link.peak_buffered.max(s.ready.pictures.len());
                    continue;
                }
                if current {
                    let view = display.ok_or("invalid returned image")?;
                    // Optional parity check, once per saved edit while paused. The
                    // compositor counts these reads separately from the GPU exchange.
                    if !playing && link.shown_revision != p.revision && std::env::var_os("FILMCRAFT_LINK_VERIFY").as_deref() == Some(std::ffi::OsStr::new("1"))
                    {
                        use std::hash::{DefaultHasher, Hasher};
                        let (_, _, pixels) = g.compositor.read_output().ok_or("linked preview validation failed")?;
                        let mut hash = DefaultHasher::new();
                        hash.write(&pixels);
                        link.validation_hash = Some(hash.finish());
                        link.validation_reads += 1;
                    }
                    finished = Some((p.key, view, p.size, p.cpu));
                } else {
                    link.skipped += 1;
                }
                lane.pending = None;
            }
            if let Some(p) = buffered {
                if finished.is_some() {
                    link.skipped += 1;
                } else {
                    let view = p.output.and_then(|out| out.get().cloned()).ok_or("missing buffered display view")?;
                    finished = Some((p.key, view, p.size, p.cpu));
                    link.buffered_used += 1;
                }
            }
            if let Some((done, _, size, _)) = &finished {
                if playing && *done != key {
                    let behind = done.frame.abs_diff(key.frame);
                    link.late += u64::from(behind == 1);
                    link.missed_steps = link.missed_steps.saturating_add(behind);
                }
                link.shown += 1;
                link.shown_revision = link.revision;
                link.size = *size;
                link.frame = Some(done.frame);
            }
            let shown = finished.as_ref().map(|(k, _, _, _)| *k).or(g.last_key);
            // The frame server already prepares the next plan. Use it as soon
            // as the current image has been consumed, without a second decode.
            let exact = shown == Some(key) && link.shown_revision == link.revision;
            // If a picture arrived late, submitting the already due frame
            // can keep the monitor a whole refresh behind indefinitely. Only
            // predict a cached plan in the current playback direction.
            let recover = playing
                && link.shown_revision == link.revision
                && finished.as_ref().zip(next).is_some_and(|((done, ..), n)| lag(*done, key, n) > 0)
                && std::env::var("FILMCRAFT_LINK_CATCHUP").as_deref() != Ok("0");
            // Fill contiguous predictions even when the previous image has
            // not been polled. Only the current plan may be a lookback.
            let queued = |target| s.pending().any(|p| !p.cancelled && p.key == target);
            let mut covered = exact || queued(key);
            let mut predicted = ahead.map(|target| target.is_some_and(queued));
            let exact_plan = found.is_some_and(|(k, _)| k == key);
            let two = s.lanes.len() == 2;
            let mut busy = s.pending().any(|p| !p.cancelled);
            for lane in &mut s.lanes {
                if lane.pending.is_some() {
                    continue;
                }
                let cached;
                let index = prediction_index(covered, recover, two, exact_plan, predicted);
                let (request, source) = if let Some(i) = index
                    && let Some(target) = ahead[i]
                    && let Some(plan) = self.frames.get_plan(&target)
                {
                    cached = plan;
                    link.prefetched += 1;
                    if recover && i == 0 {
                        link.recoveries += 1;
                    }
                    predicted[i] = true;
                    (target, &cached)
                } else if !covered
                    && let Some((candidate, plan)) = found
                    && can_start(candidate, key, busy, shown.filter(|_| link.shown_revision == link.revision), request_window)
                {
                    covered = candidate == key;
                    link.exact_retries += u64::from(covered && (recover || predicted[0]));
                    (candidate, plan)
                } else {
                    break;
                };
                let tick = rate.tick_of(request.frame).0;
                if let Some(delivered) = lane.replies.submit() {
                    let repaint = ctx.clone();
                    lane.client.on_preview_ready(Box::new(move || {
                        delivered();
                        repaint.request_repaint();
                    }));
                }
                let publish = Instant::now();
                let (size, output) = if playing
                    && s.offload
                    && lane.client.receives_frames()
                    && link.shown_revision == link.revision
                    && let Some(size) = worker::size(&source.plan, || self.frames.playback_budget())
                {
                    let worker = s.worker.get_or_insert_with(|| worker::Renderer::new(&g.compositor, link.worker_totals.clone()));
                    let output = worker.submit(&mut lane.client, tick, link.revision, size, source.clone())?;
                    (size, Some(output))
                } else {
                    let size = lane
                        .client
                        .begin(tick, link.revision, &mut |buffer| g.compositor.render_linear_prepared(&source.plan, Some(&source.prepared), buffer))?;
                    (size, None)
                };
                lane.pending = Some(Pending {
                    key: request,
                    output,
                    size,
                    revision: link.revision,
                    run: link.run,
                    publish_ns: publish.elapsed().as_nanos() as u64,
                    started: Instant::now(),
                    direction,
                    predicted: ahead.contains(&Some(request)),
                    cancelled: false,
                    cpu: matches!(source.plan, filmcraft_render::plan::FramePlan::Image(_)),
                });
                link.submitted += 1;
                link.overlapping += u64::from(busy);
                busy = true;
            }
            Ok(())
        }));
        if !matches!(result, Ok(Ok(()))) {
            if let Ok(Err(e)) = result {
                log::warn!("Linked preview disconnected: {e}");
            }
            link.session = None;
            link.failures += 1;
            g.last_key = None;
            self.status(tl!("Linked preview disconnected. Showing the original sequence."));
            return found
                .and_then(|(candidate, plan)| self.gpu_present(candidate, plan).map(|(id, _)| (id, candidate)))
                .map_or((None, None), |(id, candidate)| (Some(id), Some(candidate)));
        }
        // The reply thread wakes us on release. Keep a bounded watchdog
        // for disconnects, timeouts and edits to a paused composition.
        ctx.request_repaint_after(Duration::from_millis(200));
        if let Some((shown, view, size, cpu)) = finished {
            return self.bind_gpu_frame(shown, view, size, started.elapsed(), cpu).map_or((None, None), |(id, _)| (Some(id), Some(shown)));
        }
        // The texture can stay visible while the saved edit renders, but
        // its old revision cannot satisfy the new playback interval.
        (g.texture, g.last_key.filter(|_| link.shown_revision == link.revision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pending(frame: i64, run: u64, dir: i64) -> Pending {
        Pending {
            key: FrameKey { target: crate::frames::Target::Sequence(filmcraft_project::ItemId(1)), frame, size: 1000, revision: 1, draft: false },
            revision: 2,
            run,
            size: (1920, 1080),
            started: Instant::now(),
            publish_ns: 0,
            direction: Some(dir),
            predicted: true,
            output: None,
            cancelled: false,
            cpu: false,
        }
    }

    #[test]
    fn recovery_reserves_the_due_picture_before_filling_both_slots() {
        let none = [false; 4];
        let first = [true, false, false, false];
        assert_eq!(prediction_index(false, true, true, true, none), None);
        assert_eq!(prediction_index(false, true, true, false, none), Some(0));
        assert_eq!(prediction_index(false, true, true, false, first), None);
        assert_eq!(prediction_index(false, false, true, true, first), None);
        assert_eq!(prediction_index(true, false, true, true, first), Some(1));
        assert_eq!(prediction_index(false, true, false, true, none), Some(0));
    }

    #[test]
    fn detached_views_follow_the_clock_and_never_cross_edits() {
        for dir in [1, -1] {
            let frame = |n| pending(20 + n * dir, 7, dir);
            let back = Some(Lookback { frames: 10, dir });
            let ahead = [2, 3, 4, 5].map(|n| Some(frame(n).key));
            let mut queue = Ready { pictures: vec![frame(2), frame(1)] };
            let first = queue.take_due(2, 7, frame(1).key, None, back, ahead).unwrap();
            assert_eq!(first.key, frame(1).key);
            assert_eq!(queue.pictures.len(), 1);
            let due = frame(5).key;
            queue.pictures.push(frame(3));
            let last = queue.take_due(2, 7, due, Some(first.key), back, [None; 4]).unwrap();
            assert_eq!(last.key, frame(3).key);
            assert!(queue.pictures.is_empty());
            queue.pictures.push(frame(5));
            assert!(queue.take_due(3, 7, due, None, back, [None; 4]).is_none());
            queue.pictures.push(frame(4));
            assert!(queue.take_due(2, 8, due, None, back, [None; 4]).is_none());
        }
    }

    #[test]
    fn exact_plan_can_pass_a_late_predecessor_but_a_second_lookback_cannot() {
        for dir in [1, -1] {
            let late = pending(10, 1, dir);
            let due = FrameKey { frame: 10 + dir, ..late.key };
            let window = Some(Lookback { frames: 2, dir });
            assert!(can_start(late.key, due, false, None, window));
            assert!(!can_start(late.key, due, true, None, window));
            assert!(can_start(due, due, true, None, window));
            assert!(!late.can_show(2, 1, due, Some(due), window));
        }
    }

    #[test]
    fn second_prediction_tracks_clock_and_cannot_reappear_after_cancellation() {
        for dir in [1, -1] {
            let mut p = pending(20 + 2 * dir, 3, dir);
            let first = FrameKey { frame: 20 + dir, ..p.key };
            let ahead = [Some(first), Some(p.key)];
            assert!(p.hold(2, 3, Some(dir), ahead));
            assert!(p.hold(2, 3, Some(dir), [Some(p.key), None]));
            assert!(!p.hold(2, 3, Some(dir), [Some(first), None]));
            assert!(!p.hold(2, 3, Some(-dir), ahead));
            assert!(!p.hold(3, 3, Some(dir), ahead));
            assert!(!p.hold(2, 4, Some(dir), ahead));
            assert!(!p.hold(2, 3, None, [None, None]));
            assert!(p.can_show(2, 3, p.key, Some(first), None));
            p.cancelled = true;
            assert!(!p.hold(2, 3, Some(dir), ahead));
            assert!(!p.can_show(2, 3, p.key, Some(first), None));
        }
    }

    #[test]
    fn slow_prediction_and_late_wake_from_previous_frame_cannot_hold_clock() {
        let rate = FrameRate::FPS_30;
        let mut link = Preview::default();
        let start = rate.tick_of(22);
        link.reset_clock(Some(start));
        let audio = rate.tick_of(24) + Tick::from_seconds_f64(0.004);
        let mut replies = Replies::default();
        let notify = replies.submit().unwrap();
        // Another paint consumed 22 and asked for 23 before the callback
        // for 22 ran. The first notification must not grant grace for 23.
        assert!(replies.submit().is_none());
        notify();
        assert_eq!(link.retime_prediction(start, audio, rate, true, 23, replies.ready()), audio);
        notify();
        assert_eq!(link.retime_prediction(start, audio, rate, true, 23, replies.ready()), rate.tick_of(23));
        assert!(link.unfinished_predictions > 0);
    }

    #[test]
    fn buffered_audio_keeps_the_intervening_picture_without_accumulating_delay() {
        let rate = FrameRate::FPS_30;
        let mut link = Preview::default();
        let start = rate.tick_of(22);
        link.reset_clock(Some(start));
        let audio = rate.tick_of(24) + Tick::from_seconds_f64(0.004);
        let picture = link.retime_prediction(start, audio, rate, true, 23, true);
        assert_eq!(picture, rate.tick_of(23));
        link.advance_clock(start, picture, 1.0);
        // The next refresh is still within frame 24. Return to the unmodified clock.
        let next = rate.tick_of(24) + Tick::from_seconds_f64(0.028);
        assert_eq!(link.retime_prediction(picture, next, rate, true, 24, true), next);
        for (clock, current, frame) in [
            (rate.tick_of(25) + Tick::from_seconds_f64(0.020), true, 24),
            (rate.tick_of(26), true, 24),
            (rate.tick_of(25), false, 24),
            (rate.tick_of(25), true, 22),
        ] {
            assert_eq!(link.retime_prediction(picture, clock, rate, current, frame, true), clock);
        }
        link.reset_clock(None);
        assert_eq!(link.retime_prediction(start, audio, rate, true, 23, true), audio);
    }

    #[test]
    fn slow_completed_pictures_can_advance_but_never_rewind_playback() {
        let rate = FrameRate::FPS_24;
        for dir in [1, -1] {
            let mut link = Preview::default();
            let start = rate.tick_of(100);
            let due = 100 + 50 * dir;
            link.reset_clock(Some(start));
            let p = pending(100 + dir, link.run, dir);
            link.advance_clock(start, rate.tick_of(due), dir as f64);
            let back = Some(Lookback { frames: 2, dir });
            let done = link.completion_window(Some(rate.tick_of(due)), rate, due, back);
            let key = |frame| FrameKey { frame, ..p.key };
            assert!(!useful(p.key, key(due), Some(key(100)), back), "do not start this old a plan");
            assert!(p.can_show(2, link.run, key(due), Some(key(100)), done), "two seconds of continuous playback");
            for shown in [p.key.frame, 100 + 2 * dir, due] {
                assert!(!p.can_show(2, link.run, key(due), Some(key(shown)), done));
            }
            assert!(!p.can_show(3, link.run, key(due), None, done));
            assert!(!p.can_show(2, link.run, FrameKey { revision: 2, ..key(due) }, None, done));
            assert!(!p.can_show(2, link.run, FrameKey { size: 500, ..key(due) }, None, done));
            assert!(!p.can_show(2, link.run, key(due), None, None));
            assert!(!p.can_show(2, link.run, FrameKey { size: 500, ..p.key }, None, None));
            assert!(p.can_show(2, link.run, p.key, None, None));
        }
    }

    #[test]
    fn seeks_restarts_and_loops_retire_in_flight_predictions() {
        let rate = FrameRate::FPS_24;
        let back = Some(Lookback::backward(2));
        let mut link = Preview::default();
        let start = rate.tick_of(10);
        let now = rate.tick_of(12);
        for change in 0..4 {
            link.reset_clock(Some(start));
            let p = pending(11, link.run, 1);
            match change {
                0 => link.advance_clock(rate.tick_of(3), now, 1.0),    // seek before clock advance
                1 => link.advance_clock(start, rate.tick_of(11), 1.0), // seek detected at paint
                2 => {
                    link.reset_clock(None);
                    link.reset_clock(Some(start));
                    link.advance_clock(start, now, 1.0);
                }
                _ => {
                    link.reset_clock(Some(start)); // loop to the same In
                    link.advance_clock(start, now, 1.0);
                }
            }
            let done = link.completion_window(Some(now), rate, 12, back);
            let due = FrameKey { frame: 12, ..p.key };
            assert!(!p.can_show(2, link.run, due, None, done), "change {change} must retire even a one-frame-old result");
        }
    }

    #[test]
    fn only_a_repeat_paint_with_an_exact_plan_can_skip_the_queue() {
        let mut link = Preview::default();
        let key = FrameKey { target: crate::frames::Target::Sequence(filmcraft_project::ItemId(1)), frame: 9, size: 500, revision: 1, draft: true };
        let window = PlaybackWindow { speed: 1.0, preroll: false, last: 40 };
        let playing = Some((key, window));
        assert!(link.needs_schedule(playing, true));
        assert!(!link.needs_schedule(playing, true));
        assert!(link.needs_schedule(playing, false), "retry a missing or inexact plan");
        assert!(link.needs_schedule(Some((key, PlaybackWindow { last: 15, ..window })), true), "new loop boundary");
        let reverse = PlaybackWindow { speed: -1.0, last: 15, ..window };
        assert!(link.needs_schedule(Some((key, reverse)), true));
        let seek = FrameKey { frame: 3, ..key };
        assert!(link.needs_schedule(Some((seek, reverse)), true));
        let full = FrameKey { size: 1000, draft: false, ..seek };
        assert!(link.needs_schedule(Some((full, reverse)), true));
        let edit = Some((FrameKey { revision: 2, ..full }, reverse));
        assert!(link.needs_schedule(edit, true));
        assert!(!link.needs_schedule(None, true), "pause or preroll resets the playback window");
        assert!(link.needs_schedule(edit, true));
        assert_eq!(link.coalesced_schedules, 1);
    }

    #[test]
    fn delayed_plans_must_advance_the_picture_in_either_direction() {
        for dir in [1, -1] {
            let back = Lookback { frames: 4, dir };
            let due = 12;
            let shown = due - 2 * dir;
            assert!(advances(due - dir, due, Some(shown), back));
            assert!(!advances(shown, due, Some(shown), back));
            assert!(!advances(shown - dir, due, Some(shown), back));
            assert!(!advances(due + dir, due, None, back));
            assert!(!advances(due - dir, due, Some(due), back));
            assert!(!advances(due - 5 * dir, due, None, back));
            assert!(advances(due - dir, due, Some(due + 10 * dir), back), "seek across the displayed picture");
        }
    }

    #[test]
    fn only_a_late_result_in_the_current_direction_needs_catchup() {
        assert_eq!(lag_steps(9, 10, 11), 1);
        assert_eq!(lag_steps(13, 10, 9), 3);
        assert_eq!(lag_steps(10, 10, 11), 0);
        assert_eq!(lag_steps(9, 10, 9), 0);
        assert_eq!(lag_steps(11, 10, 11), 0);
        assert_eq!(lag_steps(9, 10, 20), 0);
        assert_eq!(lag_steps(i64::MAX, i64::MIN, i64::MAX), 0);
    }
}
