//! Playback: the clock, the audio mixed ahead of the speaker, the meters, and which frame the
//! Program (or Source) monitor shows while playing.
//!
//! Sound is mixed on its own thread into a [`Ring`] that stays `lead` ahead of the device; the
//! device's render callback ([`Player::render_audio`], called from Core Audio's real-time thread)
//! only copies samples out, so it never decodes, allocates or takes a lock. The clock is the number of
//! samples the device has consumed: the picture follows the sound. With no sound (reverse, fast
//! shuttle, no output) the wall clock runs playback instead.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use filmcraft_audio_dsp::LoudnessMeter;
use filmcraft_project::ItemId;
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};

use crate::ring::Ring;

/// What is playing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayTarget {
    Sequence(ItemId),
    Item(ItemId),
}

/// Where playback is ([`Player::advance`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Position {
    Playing {
        target: PlayTarget,
        time: Tick,
        rate: FrameRate,
        speed: f64,
    },
    /// The play reached `at` and stopped; a looping play starts again at `restart`.
    Ended {
        target: PlayTarget,
        at: Tick,
        restart: Tick,
        looping: bool,
    },
    Stopped,
}

/// Mixes `buf.len() / channels` interleaved frames of the program from device frame `cursor`.
pub type MixFn = Box<dyn FnMut(i64, &mut [f32], usize) + Send>;

/// The audio device as Swift configured it.
pub struct Clock {
    pub sample_rate: AtomicU32,
    pub channels: AtomicU32,
    /// Output latency the device reports (µs): the sound leaving the speaker now was handed over
    /// this long ago.
    pub latency_us: AtomicU64,
    /// Device frames consumed since playback started.
    played: AtomicU64,
    /// When the device last called back (ms since `epoch`).
    last_callback_ms: AtomicU64,
    epoch: Instant,
    pub callbacks: AtomicU64,
    pub underruns: AtomicU64,
    pub missing_frames: AtomicU64,
}

impl Clock {
    fn new() -> Clock {
        Clock {
            sample_rate: AtomicU32::new(48_000),
            channels: AtomicU32::new(2),
            latency_us: AtomicU64::new(0),
            played: AtomicU64::new(0),
            last_callback_ms: AtomicU64::new(0),
            epoch: Instant::now(),
            callbacks: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            missing_frames: AtomicU64::new(0),
        }
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// The device called back within the last half second.
    fn alive(&self) -> bool {
        let last = self.last_callback_ms.load(Ordering::Relaxed);
        last != 0 && self.now_ms().saturating_sub(last) < 500
    }
}

/// Output levels while playing, readable from any thread.
pub struct Meters {
    /// Peak of each output channel since the last read (f32 bits; left, right).
    peak: [AtomicU32; 2],
    momentary: AtomicU64,
    short_term: AtomicU64,
    integrated: AtomicU64,
    true_peak: AtomicU64,
}

impl Meters {
    fn new() -> Meters {
        let ninf = f64::NEG_INFINITY.to_bits();
        Meters {
            peak: [AtomicU32::new(0), AtomicU32::new(0)],
            momentary: AtomicU64::new(ninf),
            short_term: AtomicU64::new(ninf),
            integrated: AtomicU64::new(ninf),
            true_peak: AtomicU64::new(ninf),
        }
    }

    fn post_peaks(&self, block: &[f32], channels: usize) {
        let ch = channels.max(1);
        for c in 0..ch.min(2) {
            let p = block.iter().skip(c).step_by(ch).fold(0f32, |m, v| m.max(v.abs()));
            let slot = &self.peak[c];
            let mut cur = slot.load(Ordering::Relaxed);
            while f32::from_bits(cur) < p {
                match slot.compare_exchange_weak(cur, p.to_bits(), Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => break,
                    Err(x) => cur = x,
                }
            }
        }
        if ch == 1 {
            self.peak[1].store(self.peak[0].load(Ordering::Relaxed), Ordering::Relaxed);
        }
    }

    fn post_loudness(&self, m: &LoudnessMeter) {
        self.momentary.store(m.momentary().to_bits(), Ordering::Relaxed);
        self.short_term.store(m.short_term().to_bits(), Ordering::Relaxed);
        self.integrated.store(m.integrated().to_bits(), Ordering::Relaxed);
        self.true_peak.store(m.true_peak_dbtp().to_bits(), Ordering::Relaxed);
    }

    /// Peaks since the last read (dBFS), then the loudness readings (LUFS, dBTP).
    pub fn read(&self) -> serde_json::Value {
        let db = |x: f32| if x > 1e-6 { 20.0 * f64::from(x).log10() } else { -90.0 };
        let finite = |bits: u64| {
            let v = f64::from_bits(bits);
            if v.is_finite() { serde_json::json!(v) } else { serde_json::Value::Null }
        };
        let l = f32::from_bits(self.peak[0].swap(0, Ordering::Relaxed));
        let r = f32::from_bits(self.peak[1].swap(0, Ordering::Relaxed));
        serde_json::json!({
            "peakDb": [db(l), db(r)],
            "momentary": finite(self.momentary.load(Ordering::Relaxed)),
            "shortTerm": finite(self.short_term.load(Ordering::Relaxed)),
            "integrated": finite(self.integrated.load(Ordering::Relaxed)),
            "truePeak": finite(self.true_peak.load(Ordering::Relaxed)),
        })
    }

    fn reset_loudness(&self) {
        let ninf = f64::NEG_INFINITY.to_bits();
        for a in [&self.momentary, &self.short_term, &self.integrated, &self.true_peak] {
            a.store(ninf, Ordering::Relaxed);
        }
    }
}

struct State {
    target: Option<PlayTarget>,
    /// Where this play started (timeline time for sequences, media time for items).
    origin: Tick,
    speed: f64,
    started: Instant,
    rate: FrameRate,
    /// The playable span: playback stops (or loops) at `end`.
    start: Tick,
    end: Tick,
    looping: bool,
    /// This play mixes sound (normal speed forward).
    audio: bool,
    /// Frame last shown, frames shown and frames skipped.
    last_shown: Option<i64>,
    shown: u64,
    dropped: u64,
}

/// Frames mixed per block on the mixing thread.
const BLOCK_FRAMES: usize = 1024;

pub struct Player {
    playing: AtomicBool,
    clock: Arc<Clock>,
    ring: Arc<Ring>,
    meters: Arc<Meters>,
    state: Mutex<State>,
    mixer: Mutex<Option<(Arc<AtomicBool>, JoinHandle<()>)>>,
    lead_ms: AtomicU32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What [`Player::start`] needs to know about the play.
pub struct Start {
    pub target: PlayTarget,
    pub origin: Tick,
    pub speed: f64,
    pub rate: FrameRate,
    pub start: Tick,
    pub end: Tick,
    pub looping: bool,
    /// The program mix (None: silent play).
    pub mix: Option<MixFn>,
}

impl Player {
    pub fn new(lead_ms: u32) -> Player {
        Player {
            playing: AtomicBool::new(false),
            clock: Arc::new(Clock::new()),
            // two seconds of 8 channels at 48 kHz: room for any lead the profiles use
            ring: Arc::new(Ring::new(48_000 * 8 * 2)),
            meters: Arc::new(Meters::new()),
            state: Mutex::new(State {
                target: None,
                origin: Tick::ZERO,
                speed: 1.0,
                started: Instant::now(),
                rate: FrameRate::FPS_24,
                start: Tick::ZERO,
                end: Tick::ZERO,
                looping: false,
                audio: false,
                last_shown: None,
                shown: 0,
                dropped: 0,
            }),
            mixer: Mutex::new(None),
            lead_ms: AtomicU32::new(lead_ms),
        }
    }

    pub fn set_lead_ms(&self, ms: u32) {
        self.lead_ms.store(ms.clamp(50, 1000), Ordering::Relaxed);
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn meters(&self) -> &Meters {
        &self.meters
    }

    /// Swift's audio engine started (or changed route): its rate, channel count and latency.
    pub fn configure_audio(&self, sample_rate: u32, channels: u32, latency_s: f64) {
        self.clock.sample_rate.store(sample_rate.max(8_000), Ordering::Relaxed);
        self.clock.channels.store(channels.clamp(1, 8), Ordering::Relaxed);
        self.clock.latency_us.store((latency_s.max(0.0) * 1e6) as u64, Ordering::Relaxed);
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    pub fn target(&self) -> Option<PlayTarget> {
        if self.is_playing() { lock(&self.state).target } else { None }
    }

    /// Start playing (a play already running is stopped first).
    pub fn start(&self, s: Start) {
        self.stop_mixer();
        self.ring.reset();
        self.clock.played.store(0, Ordering::Relaxed);
        self.clock.last_callback_ms.store(0, Ordering::Relaxed);
        self.clock.underruns.store(0, Ordering::Relaxed);
        self.clock.missing_frames.store(0, Ordering::Relaxed);
        self.meters.reset_loudness();
        let audio = s.mix.is_some() && (s.speed - 1.0).abs() < 1e-9;
        {
            let mut st = lock(&self.state);
            *st = State {
                target: Some(s.target),
                origin: s.origin,
                speed: s.speed,
                started: Instant::now(),
                rate: s.rate,
                start: s.start,
                end: s.end,
                looping: s.looping,
                audio,
                last_shown: None,
                shown: 0,
                dropped: 0,
            };
        }
        if let (true, Some(mix)) = (audio, s.mix) {
            self.start_mixer(mix, s.origin);
        }
        self.playing.store(true, Ordering::Release);
    }

    fn start_mixer(&self, mut mix: MixFn, origin: Tick) {
        let stop = Arc::new(AtomicBool::new(false));
        let (ring, clock, meters) = (self.ring.clone(), self.clock.clone(), self.meters.clone());
        let lead_ms = self.lead_ms.load(Ordering::Relaxed);
        let stop2 = stop.clone();
        let spawned = std::thread::Builder::new().name("filmcraft-mix".into()).spawn(move || {
            let sr = clock.sample_rate.load(Ordering::Relaxed);
            let ch = clock.channels.load(Ordering::Relaxed).max(1) as usize;
            // device frame of the play's first sample
            let mut cursor = (origin.0 as i128 * i128::from(sr) / i128::from(TICKS_PER_SECOND)) as i64;
            let mut block = vec![0f32; BLOCK_FRAMES * ch];
            let mut loudness = LoudnessMeter::new(f64::from(sr), ch.min(2));
            let lead = (u64::from(sr) * u64::from(lead_ms) / 1000) as usize * ch;
            while !stop2.load(Ordering::Relaxed) {
                if ring.len() >= lead.max(BLOCK_FRAMES * ch) || ring.space() < block.len() {
                    std::thread::sleep(Duration::from_millis(3));
                    continue;
                }
                block.fill(0.0);
                let mixed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| mix(cursor, &mut block, ch)));
                if mixed.is_err() {
                    log::error!("the playback mix panicked; playing silence");
                    block.fill(0.0);
                }
                meters.post_peaks(&block, ch);
                if ch >= 2 {
                    let stereo: Vec<f32> = block.chunks(ch).flat_map(|f| [f[0], f[1]]).collect();
                    loudness.process_interleaved(&stereo);
                } else {
                    loudness.process_interleaved(&block);
                }
                meters.post_loudness(&loudness);
                ring.push(&block);
                cursor += BLOCK_FRAMES as i64;
            }
        });
        match spawned {
            Ok(handle) => *lock(&self.mixer) = Some((stop, handle)),
            Err(e) => log::error!("no mixing thread ({e}): playing silently"),
        }
    }

    fn stop_mixer(&self) {
        if let Some((stop, handle)) = lock(&self.mixer).take() {
            stop.store(true, Ordering::Relaxed);
            let _ = handle.join();
        }
    }

    /// Stop playing; returns where playback was.
    pub fn stop(&self) -> Option<(PlayTarget, Tick)> {
        if !self.playing.swap(false, Ordering::AcqRel) {
            return None;
        }
        let t = self.now_unchecked();
        self.stop_mixer();
        self.ring.reset();
        let st = lock(&self.state);
        st.target.map(|target| (target, t))
    }

    /// The real-time render callback: fill `out` (interleaved, `channels` per frame) with the
    /// mixed sound, silence where there is none. Never blocks.
    pub fn render_audio(&self, out: &mut [f32], channels: usize) {
        let frames = out.len() / channels.max(1);
        if !self.playing.load(Ordering::Acquire) {
            out.fill(0.0);
            return;
        }
        let got = self.ring.pop(out);
        if got < out.len() {
            out[got..].fill(0.0);
            // count only once sound has started flowing (the first callbacks find the ring filling)
            if self.clock.played.load(Ordering::Relaxed) > 0 {
                self.clock.underruns.fetch_add(1, Ordering::Relaxed);
                self.clock.missing_frames.fetch_add(((out.len() - got) / channels.max(1)) as u64, Ordering::Relaxed);
            }
        }
        self.clock.played.fetch_add(frames as u64, Ordering::Relaxed);
        self.clock.callbacks.fetch_add(1, Ordering::Relaxed);
        self.clock.last_callback_ms.store(self.clock.now_ms().max(1), Ordering::Relaxed);
    }

    /// The playback time now (None while stopped).
    pub fn now(&self) -> Option<Tick> {
        if !self.is_playing() {
            return None;
        }
        Some(self.now_unchecked())
    }

    fn now_unchecked(&self) -> Tick {
        let st = lock(&self.state);
        let elapsed = if st.audio && self.clock.alive() {
            let sr = f64::from(self.clock.sample_rate.load(Ordering::Relaxed).max(1));
            let latency = self.clock.latency_us.load(Ordering::Relaxed) as f64 / 1e6;
            (self.clock.played.load(Ordering::Relaxed) as f64 / sr - latency).max(0.0)
        } else {
            st.started.elapsed().as_secs_f64()
        };
        let t = st.origin.0 as f64 + elapsed * st.speed * TICKS_PER_SECOND as f64;
        Tick(t.round() as i64)
    }

    /// Where the play is now. At the end of the playable span (the start, playing backwards)
    /// playback stops and says so; the host starts it again when it loops.
    pub fn advance(&self) -> Position {
        let Some(t) = self.now() else { return Position::Stopped };
        let (target, rate, speed, start, end, looping) = {
            let st = lock(&self.state);
            let Some(target) = st.target else { return Position::Stopped };
            (target, st.rate, st.speed, st.start, st.end, st.looping)
        };
        let past = if speed >= 0.0 { t >= end } else { t <= start };
        if !past {
            return Position::Playing { target, time: t, rate, speed };
        }
        self.stop();
        Position::Ended { target, at: if speed >= 0.0 { end } else { start }, restart: if speed >= 0.0 { start } else { end }, looping }
    }

    /// Note the frame shown (dropped-frame counting).
    pub fn shown(&self, frame: i64) {
        let mut st = lock(&self.state);
        if let Some(last) = st.last_shown {
            let step = if st.speed >= 0.0 { frame - last } else { last - frame };
            if step > 1 {
                st.dropped += (step - 1) as u64;
            }
            if step == 0 {
                return;
            }
        }
        st.last_shown = Some(frame);
        st.shown += 1;
    }

    pub fn stats(&self) -> serde_json::Value {
        let st = lock(&self.state);
        let total = st.shown + st.dropped;
        serde_json::json!({
            "playing": self.is_playing(),
            "speed": st.speed,
            "shown": st.shown,
            "dropped": st.dropped,
            "dropRate": if total == 0 { 0.0 } else { st.dropped as f64 / total as f64 },
            "audio": {
                "running": self.clock.alive(),
                "sampleRate": self.clock.sample_rate.load(Ordering::Relaxed),
                "channels": self.clock.channels.load(Ordering::Relaxed),
                "callbacks": self.clock.callbacks.load(Ordering::Relaxed),
                "underruns": self.clock.underruns.load(Ordering::Relaxed),
                "missingFrames": self.clock.missing_frames.load(Ordering::Relaxed),
                "bufferedMs": self.ring.len() as f64 / f64::from(self.clock.channels.load(Ordering::Relaxed).max(1)) / f64::from(self.clock.sample_rate.load(Ordering::Relaxed).max(1)) * 1000.0,
            },
        })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.playing.store(false, Ordering::Release);
        self.stop_mixer();
    }
}
