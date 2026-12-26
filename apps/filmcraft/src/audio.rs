//! cpal audio output: the playback master clock. Settings ▸ Audio Hardware picks the host
//! ("Device Class"), the output device, the I/O buffer size and the sample rate.
//!
//! A stream the device drops while playing (an ALSA xrun the backend does not recover from, which
//! cpal reports as `poll() returned POLLERR`; an unplugged device) is restarted by
//! [`AudioOut::recover`], keeping the played-frame clock and the play-ahead mixer, so sound
//! resumes where it stopped instead of playback going silent (#840).
//!
//! The played-frame clock ([`PlayClock`]) runs on between device callbacks, so the playhead moves
//! on every UI pass rather than once per device buffer (#5421).
//!
//! The scrub grain plays on [`CpalScrubOut`], a second output owned by its own thread, because
//! opening a WASAPI stream can take 0.5-1 s and a playhead drag cannot wait for it (#2633).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use filmcraft_engine::settings::AudioHardwarePrefs;
use filmcraft_ui_egui::scrub::ScrubOut;
use filmcraft_ui_egui::{AudioDevices, AudioOut};

/// The playback mixer callback handed to [`AudioOut::start`].
type Fill = Box<dyn FnMut(&mut [f32], usize) + Send>;

pub struct CpalOut {
    stream: Option<cpal::Stream>,
    /// The running playback's mixer, shared with the stream so a restarted stream continues it.
    fill: Option<Arc<Mutex<Fill>>>,
    clock: Arc<PlayClock>,
    health: Arc<Health>,
    watchdog: Watchdog,
    /// Time base for the watchdog.
    epoch: Instant,
    rate: u32,
    channels: u16,
    hw: AudioHardwarePrefs,
    /// Sequence sample rate for "Attempt to force hardware to document sample rate".
    document_rate: Option<u32>,
    /// Status-bar note: the host's default device could not be opened and a fallback device is
    /// in use, or no output device was found (playing without sound).
    note: Option<Note>,
    simulated_note: Mutex<Option<String>>,
    /// The fallback picked when the default device could not be opened, as (host, device) names,
    /// so later lookups (`devices`, `configure`, `start`) reuse it instead of probing every PCM.
    fallback: Mutex<Option<(String, String)>>,
}

/// A hardware note for the status bar, translated when it is shown.
#[derive(Clone, Debug, PartialEq)]
enum Note {
    /// The default output device cannot be opened; this named device is used instead.
    Fallback(String),
    /// No output device at all: playback runs without sound.
    NoDevice,
}

impl Note {
    /// Localized status text for a fallback device (name interpolated through `fmt`) or for no output device.
    fn text(&self) -> String {
        use filmcraft_ui_egui::i18n::{fmt, t};
        match self {
            Note::Fallback(device) => fmt(t("Audio hardware: the default output device cannot be opened; using '{device}'"), &[("device", device)]),
            Note::NoDevice => t("No audio output device found: playing without sound (check Settings > Audio Hardware)").to_string(),
        }
    }
}

/// Whether the settings name a sample rate the device does not already run at, so its supported
/// configurations have to be listed. `0` is the settings' "device default".
fn needs_rate_search(default_rate: u32, want: u32) -> bool {
    want != 0 && want != default_rate
}

/// The stream configuration the settings ask for, falling back to the device default.
///
/// Listing a device's configurations means probing every format and rate in the driver:
/// 150-215 ms on WASAPI (measured), while opening the stream itself costs ~20 ms warm (0.5-1 s
/// from a cold audio engine). So the list is only asked for when the settings name a rate the
/// device does not already run at (#2633).
fn stream_config(hw: &AudioHardwarePrefs, document_rate: Option<u32>, dev: &cpal::Device) -> Result<cpal::SupportedStreamConfig, String> {
    let default = dev.default_output_config().map_err(|e| e.to_string())?;
    let want = if hw.force_document_rate { document_rate.unwrap_or(hw.sample_rate) } else { hw.sample_rate };
    if !needs_rate_search(default.sample_rate(), want) {
        return Ok(default);
    }
    let exact = dev.supported_output_configs().ok().and_then(|it| {
        it.filter(|c| c.channels() > 0 && (c.min_sample_rate()..=c.max_sample_rate()).contains(&want))
            .max_by_key(|c| (c.channels() == default.channels(), c.sample_format() == cpal::SampleFormat::F32, c.sample_format() == default.sample_format()))
            .and_then(|c| c.try_with_sample_rate(want))
    });
    Ok(exact.unwrap_or(default))
}

/// Build the output stream for `config`'s sample format, rendering `fill` into it.
fn stream_for(
    dev: &cpal::Device,
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    fill: Arc<Mutex<Fill>>,
    clock: Arc<PlayClock>,
    health: Arc<Health>,
) -> Result<cpal::Stream, String> {
    let channels = usize::from(config.channels);
    let stream = match format {
        cpal::SampleFormat::F32 => {
            let error_health = health.clone();
            dev.build_output_stream(
                *config,
                move |buf: &mut [f32], _| render(&fill, buf, channels, &clock, &health),
                move |e| stream_error(&error_health, e),
                None,
            )
        }
        cpal::SampleFormat::I8 => converted_stream::<i8>(dev, config, fill, clock, health),
        cpal::SampleFormat::I16 => converted_stream::<i16>(dev, config, fill, clock, health),
        cpal::SampleFormat::I24 => converted_stream::<cpal::I24>(dev, config, fill, clock, health),
        cpal::SampleFormat::I32 => converted_stream::<i32>(dev, config, fill, clock, health),
        cpal::SampleFormat::I64 => converted_stream::<i64>(dev, config, fill, clock, health),
        cpal::SampleFormat::U8 => converted_stream::<u8>(dev, config, fill, clock, health),
        cpal::SampleFormat::U16 => converted_stream::<u16>(dev, config, fill, clock, health),
        cpal::SampleFormat::U32 => converted_stream::<u32>(dev, config, fill, clock, health),
        cpal::SampleFormat::U64 => converted_stream::<u64>(dev, config, fill, clock, health),
        cpal::SampleFormat::F64 => converted_stream::<f64>(dev, config, fill, clock, health),
        other => return Err(format!("unsupported sample format {other:?}")),
    };
    stream.map_err(|e| e.to_string())
}

fn converted_stream<T>(
    dev: &cpal::Device,
    config: &cpal::StreamConfig,
    fill: Arc<Mutex<Fill>>,
    clock: Arc<PlayClock>,
    health: Arc<Health>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let error_health = health.clone();
    let mut scratch = Vec::new();
    dev.build_output_stream(
        *config,
        move |buf: &mut [T], _| {
            // Reuse the conversion buffer. A pathological driver buffer must not panic the audio thread.
            if buf.len() > 1_048_576 || scratch.try_reserve(buf.len().saturating_sub(scratch.len())).is_err() {
                buf.fill(T::EQUILIBRIUM);
                if !health.failed.swap(true, Ordering::SeqCst) {
                    eprintln!("filmcraft: unable to allocate the audio conversion buffer");
                }
                return;
            }
            scratch.resize(buf.len(), 0.0);
            render(&fill, &mut scratch, channels, &clock, &health);
            convert_samples(&scratch, buf);
        },
        move |e| stream_error(&error_health, e),
        None,
    )
}

/// The host named in the settings (empty or unknown = the default host).
fn host(name: &str) -> cpal::Host {
    if !name.is_empty()
        && let Some(id) = cpal::available_hosts().into_iter().find(|h| h.name() == name)
        && let Ok(h) = cpal::host_from_id(id)
    {
        return h;
    }
    cpal::default_host()
}

/// The output device the settings ask for, with a status-bar note when a fallback is in use.
struct DeviceChoice {
    device: cpal::Device,
    /// The host's default device could not be opened: this device is the fallback.
    fallback: Option<Note>,
}

/// An enumerated device with the label Settings shows and stores for it.
pub(crate) struct Listed {
    /// Unique within its list, so each entry can be told apart and chosen.
    pub(crate) label: String,
    name: String,
    /// The backend's identifier (the ALSA PCM id, e.g. `pulse` or `hw:CARD=PCH,DEV=0`), if any.
    driver: Option<String>,
    pub(crate) device: cpal::Device,
}

impl Listed {
    /// The identifier [`fallback_rank`] ranks: the backend id, else the name.
    fn id(&self) -> &str {
        self.driver.as_deref().unwrap_or(&self.name)
    }
}

/// Unique labels for devices given as (name, backend id). A name several devices share (ALSA lists
/// a card's `hw:` and `plughw:` PCMs under one description) gets its backend id appended; labels
/// that are still equal are numbered.
fn unique_labels(entries: &[(String, Option<String>)]) -> Vec<String> {
    let labels: Vec<String> = entries
        .iter()
        .map(|(name, driver)| match driver {
            Some(driver) if entries.iter().filter(|(n, _)| n == name).count() > 1 => format!("{name} ({driver})"),
            _ => name.clone(),
        })
        .collect();
    let mut used = std::collections::HashSet::new();
    let reserved: std::collections::HashSet<_> = labels.iter().map(String::as_str).chain(entries.iter().map(|(name, _)| name.as_str())).collect();
    labels
        .iter()
        .map(|label| {
            if used.insert(label.clone()) {
                return label.clone();
            }
            let mut number = 2;
            loop {
                let candidate = format!("{label} #{number}");
                if !reserved.contains(candidate.as_str()) && used.insert(candidate.clone()) {
                    return candidate;
                }
                number += 1;
            }
        })
        .collect()
}

/// The devices of one enumeration with their unique labels.
pub(crate) fn list_devices(devs: impl Iterator<Item = cpal::Device>) -> Vec<Listed> {
    let described: Vec<(String, Option<String>, cpal::Device)> = devs
        .filter_map(|d| {
            let desc = d.description().ok()?;
            Some((desc.name().to_owned(), desc.driver().map(str::to_owned), d))
        })
        .collect();
    let keys: Vec<(String, Option<String>)> = described.iter().map(|(n, dr, _)| (n.clone(), dr.clone())).collect();
    unique_labels(&keys).into_iter().zip(described).map(|(label, (name, driver, device))| Listed { label, name, driver, device }).collect()
}

/// Where in `entries` (label, name, backend id) the saved choice `saved` is: the label Settings
/// stores, else a backend id (what CPAL 0.16 stored on ALSA: `default`, `pulse`, ...), else a name,
/// else a card name (the part of a "Card, Device" name before the comma).
fn position_of(entries: &[(&str, &str, Option<&str>)], saved: &str) -> Option<usize> {
    entries
        .iter()
        .position(|(label, ..)| *label == saved)
        .or_else(|| entries.iter().position(|(.., driver)| *driver == Some(saved)))
        // A "name (id)" label from [`unique_labels`] whose name is no longer shared. The name has to
        // match too: Windows names are "Endpoint (Adapter)" with the adapter as the id.
        .or_else(|| entries.iter().position(|(_, name, driver)| driver.is_some_and(|id| saved == format!("{name} ({id})"))))
        .or_else(|| entries.iter().position(|(_, name, _)| *name == saved))
        // CPAL 0.16 stored a card by its card name alone; CPAL 0.18 names its devices "Card, Device".
        .or_else(|| entries.iter().position(|(_, name, _)| name.split_once(", ").is_some_and(|(card, _)| card == saved)))
}

/// The listed device a saved Settings choice stands for.
pub(crate) fn device_index(devs: &[Listed], saved: &str) -> Option<usize> {
    let entries: Vec<(&str, &str, Option<&str>)> = devs.iter().map(|l| (l.label.as_str(), l.name.as_str(), l.driver.as_deref())).collect();
    position_of(&entries, saved)
}

pub(crate) fn pick_device(mut devs: Vec<Listed>, saved: &str) -> Option<Listed> {
    let index = device_index(&devs, saved)?;
    Some(devs.swap_remove(index))
}

/// Fallback order when the default device cannot be opened, keyed on the backend id (the ALSA PCM
/// id, or the device name where a backend has none): the sound-server bridges first
/// (`pipewire`, `pulse`: they share the card with every other app), then other named PCMs, and
/// raw `hw:`/`plughw:` devices last (opening one takes the card exclusively and silences the
/// rest of the desktop).
fn fallback_rank(name: &str) -> u8 {
    let n = name.to_ascii_lowercase();
    if n == "pipewire" || n.starts_with("pipewire:") {
        0
    } else if n == "pulse" || n.starts_with("pulse:") {
        1
    } else if n.starts_with("hw:") || n.starts_with("plughw:") {
        3
    } else {
        2
    }
}

/// The output device named in the settings (empty or missing = the host's default). When the
/// default cannot be opened — a broken ALSA `default` (missing `99-pipewire-default.conf`,
/// #23/#106) — a fallback that can, so the app is not silently mute. The fallback list is probed
/// only after the default fails, in [`fallback_rank`] order, and the pick is cached in `cache`.
fn output_device(h: &cpal::Host, name: &str, cache: &Mutex<Option<(String, String)>>) -> Option<DeviceChoice> {
    if !name.is_empty()
        && let Ok(devs) = h.output_devices()
        && let Some(l) = pick_device(list_devices(devs), name)
    {
        return Some(DeviceChoice { device: l.device, fallback: None });
    }
    if !name.is_empty() {
        log::warn!("the saved audio output device '{name}' was not found; using the default device");
    }
    if let Some(d) = h.default_output_device()
        && d.default_output_config().is_ok()
    {
        return Some(DeviceChoice { device: d, fallback: None });
    }
    let host_name = h.id().name().to_string();
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    let mut devs = list_devices(h.output_devices().ok()?);
    // ALSA's `null` PCM opens fine and discards everything: never a fallback.
    devs.retain(|l| !l.id().eq_ignore_ascii_case("null"));
    if let Some((cached_host, cached)) = cache.as_ref()
        && *cached_host == host_name
        && let Some(i) = devs.iter().position(|l| l.label == *cached)
    {
        let l = devs.swap_remove(i);
        return Some(DeviceChoice { device: l.device, fallback: Some(Note::Fallback(l.label)) });
    }
    devs.sort_by_key(|l| fallback_rank(l.id()));
    let Listed { label: found, device: d, .. } = devs.into_iter().find(|l| l.device.default_output_config().is_ok())?;
    log::warn!("the default audio output device cannot be opened; falling back to '{found}'");
    *cache = Some((host_name, found.clone()));
    Some(DeviceChoice { device: d, fallback: Some(Note::Fallback(found)) })
}

impl CpalOut {
    pub fn new() -> Self {
        let host = cpal::default_host();
        let fallback = Mutex::new(None);
        let choice = output_device(&host, "", &fallback);
        let cfg = choice.as_ref().and_then(|c| c.device.default_output_config().ok());
        let note = match choice {
            Some(c) => c.fallback,
            None => {
                log::warn!("no audio output device found");
                Some(Note::NoDevice)
            }
        };
        Self {
            stream: None,
            fill: None,
            clock: Arc::new(PlayClock::new(cfg!(target_os = "linux"))),
            health: Arc::new(Health::default()),
            watchdog: Watchdog::default(),
            epoch: Instant::now(),
            rate: cfg.as_ref().map_or(48_000, |c| c.sample_rate()),
            channels: cfg.as_ref().map_or(2, |c| c.channels()),
            hw: AudioHardwarePrefs::default(),
            document_rate: None,
            note,
            simulated_note: Mutex::new(None),
            fallback,
        }
    }

    /// The stream configuration the settings ask for (see [`stream_config`]).
    fn config(&self, dev: &cpal::Device) -> Result<cpal::SupportedStreamConfig, String> {
        stream_config(&self.hw, self.document_rate, dev)
    }

    /// Open the configured output device and play `fill` on it. `expect` is the (sample rate,
    /// channels) a restarted stream must keep: the mixer was set up for them.
    fn open(&mut self, fill: Arc<Mutex<Fill>>, expect: Option<(u32, u16)>) -> Result<(), String> {
        let host = host(&self.hw.device_class);
        let DeviceChoice { device: dev, fallback } = output_device(&host, &self.hw.default_output, &self.fallback).ok_or("no output device")?;
        self.note = fallback;
        let cfg = self.config(&dev)?;
        let channels = cfg.channels() as usize;
        if channels == 0 || cfg.sample_rate() == 0 {
            return Err("the output device returned an invalid channel count or sample rate".into());
        }
        // A retry builds a fresh mixer from these values even if this mixer can no longer run.
        self.rate = cfg.sample_rate();
        self.channels = cfg.channels();
        if let Some((rate, ch)) = expect
            && (rate, ch) != (cfg.sample_rate(), cfg.channels())
        {
            return Err(format!("the output device now runs at {} Hz with {} channels", cfg.sample_rate(), cfg.channels()));
        }
        let mut config: cpal::StreamConfig = cfg.into();
        if let cpal::SupportedBufferSize::Range { min, max } = cfg.buffer_size()
            && (*min..=*max).contains(&self.hw.buffer_size)
        {
            config.buffer_size = cpal::BufferSize::Fixed(self.hw.buffer_size);
        }
        self.clock.set_rate(self.rate);
        let stream = stream_for(&dev, &config, cfg.sample_format(), fill, self.clock.clone(), self.health.clone())?;
        stream.play().map_err(|e| e.to_string())?;
        self.stream = Some(stream);
        Ok(())
    }

    /// Replace a dropped stream with a new one on the same mixer, clock and format.
    fn restart(&mut self) -> Result<(), String> {
        let fill = self.fill.clone().ok_or("nothing is playing")?;
        let expect = (self.rate, self.channels);
        // The old stream (and its audio thread) goes first: only one stream ever runs the mixer.
        self.stream = None;
        self.health.clear_errors();
        self.clock.restarted();
        self.open(fill, Some(expect))
    }
}

/// What the audio thread reports to the UI thread.
#[derive(Default)]
struct Health {
    /// The device went away (unplugged): restart the stream at once.
    lost: AtomicBool,
    /// A backend error since the last check (cpal keeps the stream alive after these): restart
    /// only if the stream also stopped consuming samples.
    errored: AtomicBool,
    /// Unrecoverable: the mixer panicked, a buffer could not be allocated, or restarts ran out.
    /// [`AudioOut::played_frames`] reports `None` and playback goes on without sound.
    failed: AtomicBool,
    /// The first error of a stream has been printed.
    reported: AtomicBool,
}

impl Health {
    fn clear_errors(&self) {
        self.lost.store(false, Ordering::SeqCst);
        self.errored.store(false, Ordering::SeqCst);
        self.reported.store(false, Ordering::SeqCst);
    }
}

/// The playback master clock: frames handed to the device since `start`, read so that it runs on
/// between device callbacks (#5421).
///
/// The device asks for a whole buffer at a time (480 frames every 10 ms is a common WASAPI
/// period), so a bare counter moves only 100 times a second, and a 119.88 fps sequence shown at
/// those positions skips one frame in six. This clock instead keeps a position that runs at the
/// sample rate, the way the device plays, and holds it between two bounds:
///
/// - it never passes the frames handed over: a device that is not given frames stops, and the
///   clock waits on the count with it, so the UI's stall check still sees a stalled device;
/// - it is never more than two of the device's largest pieces behind them, or on Linux the
///   largest observed burst of closely spaced callbacks if larger (burst allowance capped at 100 ms).
///   If it would be, it is moved up to that bound.
///
/// A callback only raises what the position may run to. It does not move the position unless the
/// second bound does: one that comes early or late leaves the reading where it was, continuous
/// and at the sample rate, while callbacks that hand over more frames than the lag limit
/// ahead of the position (e.g. a device whose clock runs fast) move it up to that bound.
/// A device that is topped up at every callback (WASAPI's shared mode) takes its whole buffer
/// first and afterwards what it has played out; there the position is the frames the device has
/// played out. A device that takes the same number of frames every time reads
/// from zero to one piece behind the start of the piece it took last, depending on how early its
/// callbacks have come.
struct PlayClock {
    /// Time base for `last_at`.
    epoch: Instant,
    /// The stream's sample rate, set before the stream starts.
    rate: AtomicU64,
    /// Odd while the audio thread updates `played`, `position`, `fraction` and `last_at`. A reader
    /// that sees it odd or changed reads them again (a sequence lock: the audio thread never
    /// waits for the UI).
    seq: AtomicU64,
    /// Frames handed to the device since `start`.
    played: AtomicU64,
    /// The largest number of frames the stream's device has taken in one callback (audio thread).
    buffer: AtomicU64,
    /// Linux audio servers can request a quantum in several callbacks instead of one.
    tolerate_bursts: bool,
    /// Frames in the ongoing burst and the largest capped burst seen on this stream (audio thread).
    burst_frames: AtomicU64,
    largest_burst_frames: AtomicU64,
    /// Where the clock was when frames were last handed over: whole frames, and the rest of a
    /// frame in frame-nanoseconds, so that nothing is lost from one callback to the next.
    position: AtomicU64,
    fraction: AtomicU64,
    /// When frames were last handed over, in nanoseconds since `epoch`.
    last_at: AtomicU64,
    /// The highest reading given out since `start`: the clock never steps back, and this is the
    /// reading when the audio thread is caught in the middle of an update.
    reading_bits: AtomicU64,
}

/// Tries a reader makes for a consistent [`PlayClock`] snapshot before it repeats its last
/// reading. The writer's update is a few stores, so the first or second try almost always holds;
/// it fails when the audio thread is descheduled in the middle of one.
const CLOCK_READ_TRIES: u32 = 64;

const NS_PER_S: u128 = 1_000_000_000;

/// What the audio thread publishes at each callback.
#[derive(Clone, Copy)]
struct ClockState {
    played: u64,
    position: u64,
    fraction: u64,
    at: u64,
}

impl ClockState {
    /// Where the clock is at `now_ns`: run on from the last callback at `rate`, up to the frames
    /// handed over. Returns whole frames and the rest of a frame.
    fn run_to(self, now_ns: u64, rate: u64) -> (u64, u64) {
        let ran = u128::from(now_ns.saturating_sub(self.at)) * u128::from(rate) + u128::from(self.fraction);
        let frames = self.position.saturating_add(u64::try_from(ran / NS_PER_S).unwrap_or(u64::MAX));
        if frames >= self.played { (self.played, 0) } else { (frames, u64::try_from(ran % NS_PER_S).unwrap_or(0)) }
    }
}

impl PlayClock {
    fn new(tolerate_bursts: bool) -> Self {
        Self {
            epoch: Instant::now(),
            rate: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            played: AtomicU64::new(0),
            buffer: AtomicU64::new(0),
            tolerate_bursts,
            burst_frames: AtomicU64::new(0),
            largest_burst_frames: AtomicU64::new(0),
            position: AtomicU64::new(0),
            fraction: AtomicU64::new(0),
            last_at: AtomicU64::new(0),
            reading_bits: AtomicU64::new(0),
        }
    }

    /// Nanoseconds since `epoch` (saturating; u64 nanoseconds last centuries).
    fn now_ns(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// The sample rate of the stream about to start. Only called with no stream running.
    fn set_rate(&self, rate: u32) {
        self.rate.store(u64::from(rate), Ordering::SeqCst);
    }

    /// Back to zero, for a new `start`. Only called with no stream running.
    fn reset(&self) {
        self.restarted();
        self.publish(ClockState { played: 0, position: 0, fraction: 0, at: 0 });
        self.reading_bits.store(0, Ordering::SeqCst);
    }

    /// A new stream replaces a dropped one (no stream is running): the frame count and the
    /// position go on, and the new stream's device establishes its own buffer and burst sizes.
    fn restarted(&self) {
        self.buffer.store(0, Ordering::SeqCst);
        self.burst_frames.store(0, Ordering::SeqCst);
        self.largest_burst_frames.store(0, Ordering::SeqCst);
    }

    /// The device took a buffer of `frames` (audio thread).
    fn advance(&self, frames: u64) {
        self.advance_at(frames, self.now_ns());
    }

    fn advance_at(&self, frames: u64, at_ns: u64) {
        // The audio thread is the only writer while a stream runs, so it reads its own state
        // without the sequence lock.
        let before = self.state();
        let rate = self.rate.load(Ordering::SeqCst);
        let (position, fraction) = before.run_to(at_ns, rate);
        let played = before.played.saturating_add(frames);
        let buffer = self.buffer.fetch_max(frames, Ordering::SeqCst).max(frames);
        let floor = played.saturating_sub(self.lag_limit(rate, frames, buffer, at_ns.saturating_sub(before.at)));
        let (position, fraction) = if position < floor { (floor, 0) } else { (position, fraction) };
        self.publish(ClockState { played, position, fraction, at: at_ns });
    }

    /// Keep the existing two-buffer limit for regular callbacks. A Linux ALSA/PulseAudio
    /// backend can deliver one quantum in several pieces a few microseconds apart: treating
    /// these as separate periods moves the clock ahead, then leaves it waiting on the count.
    /// Group callbacks arriving less than half a piece's play time apart. Keep the largest
    /// group seen on this stream, just as we keep the largest individual piece: a later
    /// regular callback need not mean the previously queued sound has played out.
    /// Cap the burst allowance at 100 ms so an unpaced producer cannot accumulate arbitrary
    /// lag; the original two-buffer allowance can still be larger for a large individual buffer.
    fn lag_limit(&self, rate: u64, frames: u64, buffer: u64, gap_ns: u64) -> u64 {
        let regular = buffer.saturating_mul(2);
        if !self.tolerate_bursts {
            return regular;
        }
        let current = self.burst_frames.load(Ordering::SeqCst);
        let burst = if current != 0 && u128::from(gap_ns) * u128::from(rate) * 2 < u128::from(frames) * NS_PER_S {
            current.saturating_add(frames)
        } else {
            frames
        };
        self.burst_frames.store(burst, Ordering::SeqCst);
        let capped = burst.min(rate / 10);
        let largest = self.largest_burst_frames.fetch_max(capped, Ordering::SeqCst).max(capped);
        regular.max(largest)
    }

    fn state(&self) -> ClockState {
        ClockState {
            played: self.played.load(Ordering::SeqCst),
            position: self.position.load(Ordering::SeqCst),
            fraction: self.fraction.load(Ordering::SeqCst),
            at: self.last_at.load(Ordering::SeqCst),
        }
    }

    /// Store `state` as one write of the sequence lock. There is one writer at a time: the running
    /// stream's callback, or the UI thread while no stream runs.
    fn publish(&self, state: ClockState) {
        self.seq.fetch_add(1, Ordering::SeqCst);
        self.played.store(state.played, Ordering::SeqCst);
        self.position.store(state.position, Ordering::SeqCst);
        self.fraction.store(state.fraction, Ordering::SeqCst);
        self.last_at.store(state.at, Ordering::SeqCst);
        self.seq.fetch_add(1, Ordering::SeqCst);
    }

    /// Frames handed to the device so far, as counted at the callbacks.
    fn frames(&self) -> u64 {
        self.played.load(Ordering::SeqCst)
    }

    /// The clock now (see the type's description).
    fn estimate(&self) -> f64 {
        self.estimate_position_at(self.now_ns())
    }

    #[cfg(test)]
    fn estimate_at(&self, now_ns: u64) -> u64 {
        self.estimate_position_at(now_ns) as u64
    }

    fn estimate_position_at(&self, now_ns: u64) -> f64 {
        let Some(state) = self.snapshot() else {
            // The audio thread is in the middle of an update. The bare counter may already hold
            // the new buffer, ahead of the readings around it, so the clock repeats its last
            // reading for this pass.
            return f64::from_bits(self.reading_bits.load(Ordering::SeqCst));
        };
        let (frames, fraction) = state.run_to(now_ns, self.rate.load(Ordering::SeqCst));
        // These frame positions are finite and nonnegative, so their bits have numeric order.
        let bits = (frames as f64 + fraction as f64 / NS_PER_S as f64).to_bits();
        f64::from_bits(self.reading_bits.fetch_max(bits, Ordering::SeqCst).max(bits))
    }

    /// The state from one write of the audio thread, or None if it kept changing.
    fn snapshot(&self) -> Option<ClockState> {
        for _ in 0..CLOCK_READ_TRIES {
            let before = self.seq.load(Ordering::SeqCst);
            if before.is_multiple_of(2) {
                let read = self.state();
                if self.seq.load(Ordering::SeqCst) == before {
                    return Some(read);
                }
            }
            std::hint::spin_loop();
        }
        None
    }
}

/// How long a stream that reported an error may go without consuming samples before it is
/// restarted. Well under the UI's `AUDIO_STALL_S`, which gives up on the device clock.
const STALL_RESTART: Duration = Duration::from_millis(300);
/// At most this many restarts within [`RESTART_WINDOW`]; a device that keeps failing gives up.
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(10);

/// What [`Watchdog::check`] decides about the running stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Healthy,
    Restart,
    GiveUp,
}

/// Decides when a stream that reported errors is restarted (UI thread, every frame).
#[derive(Default)]
struct Watchdog {
    /// Played-frame count last seen, and when it last changed.
    seen: (u64, Duration),
    /// An error was reported and the stream has not consumed samples since.
    pending_error: bool,
    /// When recent restarts happened (at most [`MAX_RESTARTS`] kept).
    restarts: Vec<Duration>,
}

impl Watchdog {
    fn reset(&mut self, now: Duration) {
        *self = Self { seen: (0, now), ..Self::default() };
    }

    fn check(&mut self, now: Duration, played: u64, errored: bool, lost: bool) -> Verdict {
        if played != self.seen.0 {
            self.seen = (played, now);
            self.pending_error = false;
        }
        // An error that arrives with the stream still consuming samples is only a hiccup.
        self.pending_error |= errored;
        let stalled = now.saturating_sub(self.seen.1) >= STALL_RESTART;
        if !(lost || (self.pending_error && stalled)) {
            return Verdict::Healthy;
        }
        self.restarts.retain(|t| now.saturating_sub(*t) < RESTART_WINDOW);
        if self.restarts.len() >= MAX_RESTARTS {
            return Verdict::GiveUp;
        }
        self.restarts.push(now);
        self.seen = (played, now);
        self.pending_error = false;
        Verdict::Restart
    }
}

/// One device callback: run the shared mixer into `buf` and advance the clock. Never panics: a
/// panicking mixer plays silence and fails the stream, and a mixer held by another stream (never
/// expected: a restart drops the old stream first) plays silence without advancing the clock.
fn render(fill: &Mutex<Fill>, buf: &mut [f32], channels: usize, clock: &PlayClock, health: &Health) {
    let mut guard = match fill.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            buf.fill(0.0);
            return;
        }
    };
    if health.failed.load(Ordering::SeqCst) || catch_unwind(AssertUnwindSafe(|| (*guard)(buf, channels))).is_err() {
        buf.fill(0.0);
        if !health.failed.swap(true, Ordering::SeqCst) {
            eprintln!("filmcraft: the audio mixer failed; playing without sound");
        }
        return;
    }
    clock.advance((buf.len() / channels.max(1)) as u64);
}

fn stream_error(health: &Health, e: cpal::Error) {
    match e.kind() {
        cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated => health.lost.store(true, Ordering::SeqCst),
        cpal::ErrorKind::DeviceChanged => return,
        _ => health.errored.store(true, Ordering::SeqCst),
    }
    if !health.reported.swap(true, Ordering::SeqCst) {
        eprintln!("filmcraft: audio stream error: {e}");
    }
}

fn convert_samples<T: cpal::Sample + cpal::FromSample<f32>>(input: &[f32], output: &mut [T]) {
    // Integer conversion represents [-1, 1). In particular I24 cannot represent +1 exactly.
    let upper = f32::from_bits(1.0_f32.to_bits() - 1);
    for (sample, converted) in input.iter().zip(output) {
        *converted = T::from_sample(if sample.is_finite() { sample.clamp(-1.0, upper) } else { 0.0 });
    }
}

impl AudioOut for CpalOut {
    fn start(&mut self, fill: Box<dyn FnMut(&mut [f32], usize) + Send>) -> Result<u32, String> {
        self.stop();
        self.clock.reset();
        self.health = Arc::new(Health::default());
        self.watchdog.reset(self.epoch.elapsed());
        let fill = Arc::new(Mutex::new(fill));
        self.open(fill.clone(), None)?;
        self.fill = Some(fill);
        Ok(self.rate)
    }
    fn stop(&mut self) {
        self.stream = None;
        self.fill = None;
    }
    fn recover(&mut self) {
        if self.stream.is_none() || self.health.failed.load(Ordering::SeqCst) {
            return;
        }
        let lost = self.health.lost.swap(false, Ordering::SeqCst);
        let errored = self.health.errored.swap(false, Ordering::SeqCst);
        match self.watchdog.check(self.epoch.elapsed(), self.clock.frames(), errored, lost) {
            Verdict::Healthy => {}
            Verdict::Restart => {
                log::warn!("the audio output stream {}; restarting it", if lost { "lost its device" } else { "stopped after an error" });
                if let Err(e) = self.restart() {
                    log::warn!("the audio output stream could not be restarted: {e}");
                    self.stream = None;
                    self.health.failed.store(true, Ordering::SeqCst);
                }
            }
            Verdict::GiveUp => {
                log::warn!("the audio output stream keeps failing ({MAX_RESTARTS} restarts within {} s)", RESTART_WINDOW.as_secs());
                self.health.failed.store(true, Ordering::SeqCst);
            }
        }
    }
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> usize {
        self.channels as usize
    }
    fn played_frames(&self) -> Option<u64> {
        self.playback_position_frames().map(|frames| frames as u64)
    }
    fn playback_position_frames(&self) -> Option<f64> {
        self.stream.as_ref().filter(|_| !self.health.failed.load(Ordering::SeqCst)).map(|_| self.clock.estimate())
    }
    fn devices(&self) -> AudioDevices {
        let h = host(&self.hw.device_class);
        let outputs = h.output_devices().map(|d| list_devices(d).into_iter().map(|l| l.label).collect()).unwrap_or_default();
        let inputs = h.input_devices().map(|d| list_devices(d).into_iter().map(|l| l.label).collect()).unwrap_or_default();
        let output_channels = output_device(&h, &self.hw.default_output, &self.fallback).map_or(0, |c| match self.config(&c.device) {
            Ok(cfg) => cfg.channels(),
            Err(e) => {
                log::debug!("output device configuration unavailable: {e}");
                0
            }
        });
        AudioDevices { hosts: cpal::available_hosts().iter().map(|h| h.name().to_string()).collect(), inputs, outputs, output_channels }
    }
    fn configure(&mut self, hw: &AudioHardwarePrefs, document_rate: Option<u32>) {
        self.hw = hw.clone();
        self.document_rate = document_rate;
        // the rate playback mixes at must be known before `start`
        let host = host(&self.hw.device_class);
        if let Some(choice) = output_device(&host, &self.hw.default_output, &self.fallback)
            && let Ok(cfg) = self.config(&choice.device)
        {
            self.rate = cfg.sample_rate();
            self.channels = cfg.channels();
            self.note = choice.fallback;
        }
    }
    fn note(&self) -> Option<String> {
        self.simulated_note.lock().unwrap_or_else(PoisonError::into_inner).clone().or_else(|| self.note.as_ref().map(Note::text))
    }
    fn simulate_note(&self, note: Option<String>) {
        *self.simulated_note.lock().unwrap_or_else(PoisonError::into_inner) = note;
    }
}

/// How long the scrub stream stays open after the last grain. A run of scrubs — the usual way of
/// scrubbing — then never pays the open again, and the device goes back to the desktop when the
/// user stops.
const SCRUB_KEEP: Duration = Duration::from_secs(filmcraft_ui_egui::scrub::KEEP_S);

/// How long [`ScrubOut::release`] waits for the scrub thread to close its stream. Dropping an open
/// stream takes a few milliseconds (2.5-22 ms measured on WASAPI); a stream that is still opening
/// is not waited for longer than this, and playback goes ahead.
const RELEASE_WAIT: Duration = Duration::from_millis(250);

/// The scrub grain's output, on its own thread (#2633).
///
/// Opening a WASAPI output stream starts the Windows audio engine: 0.5-1 s measured on Realtek,
/// against ~20 ms when another stream is already running. On the UI thread that froze the playhead
/// at the start of every click and drag. `cpal::Stream` is `!Send`, so the thread that opens it
/// keeps owning it; the UI only posts the grain's mixer and returns, and a drag never waits for
/// the device.
pub struct CpalScrubOut {
    tx: Sender<ScrubCmd>,
    /// The rate the grain is mixed at, read off the device's configuration without opening it.
    rate: u32,
}

enum ScrubCmd {
    Play(Fill),
    Stop,
    /// Close the stream now and say so: playback opens its own next.
    Release(Sender<()>),
    Configure(AudioHardwarePrefs, Option<u32>),
}

impl CpalScrubOut {
    pub fn new(hw: &AudioHardwarePrefs, document_rate: Option<u32>) -> Self {
        Self::spawn(scrub_rate(hw, document_rate), hw.clone(), document_rate, open_scrub)
    }

    /// The output at mix rate `rate`, with `open` opening its stream on the scrub thread. The
    /// tests pass one that never touches a device: cpal's WASAPI device enumerator lives in the
    /// COM apartment of the thread that first used it, and a test's thread ends with its test.
    fn spawn<S>(
        rate: u32,
        hw: AudioHardwarePrefs,
        document_rate: Option<u32>,
        open: impl FnMut(&AudioHardwarePrefs, Option<u32>, Fill) -> Result<(S, Arc<Mutex<Fill>>), String> + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        if let Err(e) = std::thread::Builder::new().name("filmcraft-scrub".into()).spawn(move || run_scrub(rx, hw, document_rate, open)) {
            log::warn!("the scrub audio thread could not start: {e}");
        }
        Self { tx, rate }
    }

    fn send(&self, cmd: ScrubCmd) {
        if let Err(e) = self.tx.send(cmd) {
            log::warn!("the scrub audio thread is gone: {e}");
        }
    }
}

impl ScrubOut for CpalScrubOut {
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn play(&mut self, fill: Fill) {
        self.send(ScrubCmd::Play(fill));
    }
    fn stop(&mut self) {
        self.send(ScrubCmd::Stop);
    }
    fn release(&mut self) {
        let (ack, done) = channel();
        self.send(ScrubCmd::Release(ack));
        if done.recv_timeout(RELEASE_WAIT).is_err() {
            log::warn!("the scrub audio stream did not close within {RELEASE_WAIT:?}; starting playback anyway");
        }
    }
    fn configure(&mut self, hw: &AudioHardwarePrefs, document_rate: Option<u32>) {
        self.rate = scrub_rate(hw, document_rate);
        self.send(ScrubCmd::Configure(hw.clone(), document_rate));
    }
}

/// The scrub thread: owns the stream (cpal's `Stream` is `!Send`) and closes it once nothing has
/// played for [`SCRUB_KEEP`].
fn run_scrub<S>(
    rx: Receiver<ScrubCmd>,
    mut hw: AudioHardwarePrefs,
    mut document_rate: Option<u32>,
    mut open: impl FnMut(&AudioHardwarePrefs, Option<u32>, Fill) -> Result<(S, Arc<Mutex<Fill>>), String>,
) {
    let mut stream: Option<S> = None;
    // the mixer the open stream's callback runs: a new grain swaps in the current one
    let mut slot: Option<Arc<Mutex<Fill>>> = None;
    loop {
        let cmd = if stream.is_some() {
            match rx.recv_timeout(SCRUB_KEEP) {
                Ok(cmd) => cmd,
                Err(RecvTimeoutError::Timeout) => {
                    stream = None;
                    slot = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => break,
            }
        };
        match cmd {
            ScrubCmd::Play(fill) => match slot.as_ref() {
                // the stream is still warm: play this grain's mixer on it
                Some(slot) => *slot.lock().unwrap_or_else(PoisonError::into_inner) = fill,
                None => match open(&hw, document_rate, fill) {
                    Ok((s, f)) => {
                        stream = Some(s);
                        slot = Some(f);
                    }
                    Err(e) => log::warn!("audio output unavailable for scrubbing: {e}"),
                },
            },
            // the grain and the UI's linger are over; the idle timeout above closes the stream
            ScrubCmd::Stop => {}
            ScrubCmd::Release(ack) => {
                stream = None;
                slot = None;
                let _ = ack.send(());
            }
            ScrubCmd::Configure(new_hw, new_rate) => {
                hw = new_hw;
                document_rate = new_rate;
                stream = None;
                slot = None;
            }
        }
    }
}

/// The rate the scrub grain is mixed at: the device's configuration, without opening a stream.
fn scrub_rate(hw: &AudioHardwarePrefs, document_rate: Option<u32>) -> u32 {
    let host = host(&hw.device_class);
    output_device(&host, &hw.default_output, &Mutex::new(None)).map_or(48_000, |c| match stream_config(hw, document_rate, &c.device) {
        Ok(cfg) => cfg.sample_rate(),
        Err(e) => {
            log::debug!("scrub stream configuration unavailable: {e}");
            48_000
        }
    })
}

fn open_scrub(hw: &AudioHardwarePrefs, document_rate: Option<u32>, fill: Fill) -> Result<(cpal::Stream, Arc<Mutex<Fill>>), String> {
    let host = host(&hw.device_class);
    let dev = output_device(&host, &hw.default_output, &Mutex::new(None)).ok_or("no output device")?.device;
    let cfg = stream_config(hw, document_rate, &dev)?;
    let mut config: cpal::StreamConfig = cfg.into();
    if let cpal::SupportedBufferSize::Range { min, max } = cfg.buffer_size()
        && (*min..=*max).contains(&hw.buffer_size)
    {
        config.buffer_size = cpal::BufferSize::Fixed(hw.buffer_size);
    }
    let fill = Arc::new(Mutex::new(fill));
    let stream = stream_for(&dev, &config, cfg.sample_format(), fill.clone(), Arc::new(PlayClock::new(false)), Arc::new(Health::default()))?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, fill))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpal::Sample;

    #[test]
    fn fallback_prefers_sound_servers_over_raw_hardware() {
        let mut names = vec!["plughw:CARD=PCH,DEV=0", "hw:CARD=PCH,DEV=0", "sysdefault:CARD=PCH", "pulse", "pipewire"];
        names.sort_by_key(|n| fallback_rank(n));
        assert_eq!(names, ["pipewire", "pulse", "sysdefault:CARD=PCH", "plughw:CARD=PCH,DEV=0", "hw:CARD=PCH,DEV=0"]);
    }

    #[test]
    fn shared_names_get_their_backend_id_so_every_entry_can_be_chosen() {
        let e = |n: &str, d: &str| (n.to_string(), Some(d.to_string()));
        let entries = [e("HDA Intel PCH", "hw:CARD=PCH,DEV=0"), e("HDA Intel PCH", "plughw:CARD=PCH,DEV=0"), e("PipeWire Sound Server", "pipewire")];
        assert_eq!(unique_labels(&entries), ["HDA Intel PCH (hw:CARD=PCH,DEV=0)", "HDA Intel PCH (plughw:CARD=PCH,DEV=0)", "PipeWire Sound Server"]);
        let collision = [("Mic".into(), None), ("Mic".into(), None), ("Mic #2".into(), None)];
        assert_eq!(unique_labels(&collision), ["Mic", "Mic #3", "Mic #2"]);
        let same = [e("Card", "x"), e("Card", "x"), ("Mic".into(), None), ("Mic".into(), None)];
        assert_eq!(unique_labels(&same), ["Card (x)", "Card (x) #2", "Mic", "Mic #2"]);
    }

    #[test]
    fn saved_choices_match_label_then_backend_id_then_name() {
        let entries = [
            ("PipeWire Sound Server", "PipeWire Sound Server", Some("pipewire")),
            ("Card (hw:0)", "Card", Some("hw:0")),
            ("Card (hw:1)", "Card", Some("hw:1")),
        ];
        assert_eq!(position_of(&entries, "Card (hw:1)"), Some(2));
        assert_eq!(position_of(&entries, "pipewire"), Some(0), "a CPAL 0.16 PCM id");
        assert_eq!(position_of(&entries, "hw:1"), Some(2));
        assert_eq!(position_of(&entries, "Card"), Some(1), "a bare name takes the first");
        let cards = [("HDA Intel PCH, ALC3232 Analog", "HDA Intel PCH, ALC3232 Analog", Some("hw:CARD=PCH,DEV=0"))];
        assert_eq!(position_of(&cards, "HDA Intel PCH"), Some(0), "a CPAL 0.16 card name");
        let remaining = [("Card", "Card", Some("hw:1"))];
        assert_eq!(position_of(&remaining, "Card (hw:1)"), Some(0));
        let adapter = [("Line In (Realtek Audio)", "Line In (Realtek Audio)", Some("Realtek Audio"))];
        assert_eq!(position_of(&adapter, "Headphones (Realtek Audio)"), None, "another endpoint of the same adapter");
        assert_eq!(position_of(&entries, "missing"), None);
    }

    #[test]
    fn notes_name_the_fallback_device() {
        assert!(Note::Fallback("pipewire".into()).text().contains("'pipewire'"));
        assert!(!Note::NoDevice.text().is_empty());
    }

    /// #2633: the rate search costs ~190 ms on WASAPI, so the device default is taken as is.
    #[test]
    fn the_device_default_rate_is_used_without_listing_every_configuration() {
        assert!(!needs_rate_search(48_000, 48_000), "the settings ask for the rate the device runs at");
        assert!(!needs_rate_search(44_100, 0), "0 is the device default");
        assert!(needs_rate_search(48_000, 44_100), "another rate has to be searched for");
        assert!(needs_rate_search(48_000, 96_000));
    }

    #[test]
    fn integer_conversion_clips_and_preserves_interleaved_channels() {
        let mut signed = [0_i16; 8];
        convert_samples(&[-2.0, 2.0, -0.5, 0.5, 0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY], &mut signed);
        assert_eq!(signed, [i16::MIN, i16::MAX, -16_384, 16_384, 0, 0, 0, 0]);
        let mut unsigned = [0_u16; 3];
        convert_samples(&[-1.0, 0.0, 1.0], &mut unsigned);
        assert_eq!(unsigned, [0, 32_768, u16::MAX]);
    }

    #[test]
    fn full_scale_24_bit_samples_remain_representable() {
        let mut samples = [cpal::I24::EQUILIBRIUM; 3];
        convert_samples(&[-1.0, 0.0, 1.0], &mut samples);
        assert_eq!(samples.map(|s| s.inner()), [-8_388_608, 0, 8_388_607]);
    }

    #[test]
    fn stream_errors_ask_for_a_restart_instead_of_failing_playback() {
        let health = Health::default();
        stream_error(&health, cpal::Error::with_message(cpal::ErrorKind::BackendError, "poll error"));
        assert!(health.errored.load(Ordering::SeqCst) && !health.lost.load(Ordering::SeqCst));
        stream_error(&health, cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        assert!(health.lost.load(Ordering::SeqCst));
        assert!(!health.failed.load(Ordering::SeqCst), "a stream error alone must not silence playback");
        let output = CpalOut::new();
        assert_eq!(output.played_frames(), None, "no stream, no clock");
    }

    /// A stand-in for a device stream that reports when it is dropped. The scrub tests never touch
    /// a real device: cpal's WASAPI device enumerator lives in the COM apartment of the thread that
    /// first used it, and libtest's per-test threads end with their test, so the next test to use
    /// it on Windows read freed memory (STATUS_ACCESS_VIOLATION).
    struct FakeStream(Sender<&'static str>);

    impl Drop for FakeStream {
        fn drop(&mut self) {
            let _ = self.0.send("closed");
        }
    }

    /// A scrub output whose open waits on a gate, reporting "opened" and "closed".
    fn fake_scrub_output(gate: Receiver<()>) -> (CpalScrubOut, Receiver<&'static str>) {
        let (log, events) = channel();
        let open = move |_: &AudioHardwarePrefs, _: Option<u32>, fill: Fill| {
            let _ = gate.recv();
            let _ = log.send("opened");
            Ok((FakeStream(log.clone()), Arc::new(Mutex::new(fill))))
        };
        (CpalScrubOut::spawn(48_000, AudioHardwarePrefs::default(), None, open), events)
    }

    fn silence() -> Fill {
        Box::new(|buf: &mut [f32], _| buf.fill(0.0))
    }

    /// #2633: the frame that moves the playhead asks for the scrub output, so the ask must not
    /// wait for the device, however long the open takes on the scrub thread. A grain on the open
    /// stream opens nothing more.
    #[test]
    fn asking_for_the_scrub_output_hands_the_open_to_its_thread() {
        let (gate, receiver) = channel();
        let (mut out, events) = fake_scrub_output(receiver);
        assert_eq!(out.sample_rate(), 48_000, "the mix rate is known before the stream opens");
        out.play(silence());
        assert!(events.try_recv().is_err());
        gate.send(()).unwrap();
        assert_eq!(events.recv_timeout(ms(5_000)), Ok("opened"), "the scrub thread opened it");
        out.play(silence());
        out.release();
        assert_eq!(events.recv_timeout(ms(5_000)), Ok("closed"), "the second grain reused the stream");
        assert!(events.try_recv().is_err());
    }

    /// Playback gives the scrub device back first: `release` returns once an open stream is
    /// closed, at once when none is open, and after at most [`RELEASE_WAIT`] while one is still
    /// opening; that one closes as soon as its open finishes.
    #[test]
    fn releasing_the_scrub_output_closes_it_and_never_waits_long() {
        let (gate, receiver) = channel();
        let (mut out, events) = fake_scrub_output(receiver);
        out.release();
        assert!(events.try_recv().is_err());
        out.play(silence());
        gate.send(()).unwrap();
        assert_eq!(events.recv_timeout(ms(5_000)), Ok("opened"));
        out.release();
        assert_eq!(events.try_recv(), Ok("closed"), "the stream closed before release returned");

        let (gate, receiver) = channel();
        let (mut slow, slow_events) = fake_scrub_output(receiver);
        slow.play(silence());
        slow.release();
        assert!(slow_events.try_recv().is_err());
        gate.send(()).unwrap();
        assert_eq!(slow_events.recv_timeout(ms(5_000)), Ok("opened"));
        assert_eq!(slow_events.recv_timeout(ms(5_000)), Ok("closed"), "the release closes it once it is open");
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn an_error_while_samples_keep_flowing_is_only_a_hiccup() {
        let mut w = Watchdog::default();
        w.reset(ms(0));
        assert_eq!(w.check(ms(10), 480, true, false), Verdict::Healthy);
        // the stream keeps consuming samples after the error: never restarted
        for (i, t) in (20..2_000).step_by(20).enumerate() {
            assert_eq!(w.check(ms(t), 480 * (i as u64 + 2), false, false), Verdict::Healthy);
        }
    }

    #[test]
    fn a_stream_that_errors_and_stops_consuming_is_restarted() {
        let mut w = Watchdog::default();
        w.reset(ms(0));
        assert_eq!(w.check(ms(10), 480, false, false), Verdict::Healthy);
        // POLLERR: the backend reports errors and no longer calls back
        assert_eq!(w.check(ms(20), 480, true, false), Verdict::Healthy);
        assert_eq!(w.check(ms(200), 480, true, false), Verdict::Healthy);
        assert_eq!(w.check(ms(310), 480, false, false), Verdict::Restart);
        // the restarted stream gets a fresh grace period
        assert_eq!(w.check(ms(400), 480, false, false), Verdict::Healthy);
        // a stall without any reported error is left to the UI's own watchdog
        assert_eq!(w.check(ms(2_000), 480, false, false), Verdict::Healthy);
    }

    #[test]
    fn a_lost_device_restarts_at_once_and_repeated_failures_give_up() {
        let mut w = Watchdog::default();
        w.reset(ms(0));
        assert_eq!(w.check(ms(5), 0, false, true), Verdict::Restart);
        assert_eq!(w.check(ms(10), 0, false, true), Verdict::Restart);
        assert_eq!(w.check(ms(15), 0, false, true), Verdict::Restart);
        assert_eq!(w.check(ms(20), 0, false, true), Verdict::GiveUp);
        // sporadic failures far apart keep being recovered
        assert_eq!(w.check(ms(10_006), 0, false, true), Verdict::Restart);
    }

    #[test]
    fn the_device_callback_never_panics_and_counts_played_frames() {
        let (played, health) = (PlayClock::new(false), Health::default());
        let fill: Mutex<Fill> = Mutex::new(Box::new(|buf: &mut [f32], _| buf.fill(0.25)));
        let mut buf = [1.0_f32; 8];
        render(&fill, &mut buf, 2, &played, &health);
        assert_eq!((buf, played.frames()), ([0.25; 8], 4));
        // a mixer still held elsewhere plays silence without moving the clock
        {
            let _held = fill.lock().unwrap();
            render(&fill, &mut buf, 2, &played, &health);
        }
        assert_eq!((buf, played.frames()), ([0.0; 8], 4));
        // zero channels from a broken driver must not divide by zero
        render(&fill, &mut buf, 0, &played, &health);
        assert_eq!(played.frames(), 12);
    }

    /// A device that takes 480 frames every 10 ms (a 48 kHz WASAPI period), read 240 times a
    /// second: a 119.88 fps sequence played on the clock reaches every frame, and the reading
    /// never steps back or runs past what the device was handed (#5421). A bare per-callback
    /// counter moves 100 times a second and skipped one frame in six.
    #[test]
    fn between_device_callbacks_the_clock_runs_on_and_reaches_every_frame() {
        let (rate, period_ns, len) = (48_000_u32, 10_000_000_u64, 480_u64);
        let fps = 120_000.0 / 1001.0;
        let clock = clock_at(rate);
        let (mut next_callback, mut last) = (0_u64, 0_u64);
        let mut reached = std::collections::BTreeSet::new();
        for pass in 0..2 * 240_u64 {
            let now = pass * NS / 240;
            while next_callback <= now {
                clock.advance_at(len, next_callback);
                next_callback += period_ns;
            }
            let reading = clock.estimate_at(now);
            assert!(reading >= last, "pass {pass}: stepped back {last} -> {reading}");
            assert!(reading <= clock.frames(), "pass {pass}: {reading} is ahead of the {} frames handed over", clock.frames());
            last = reading;
            reached.insert((reading as f64 / f64::from(rate) * fps) as u64);
        }
        let highest = reached.last().copied().unwrap_or(0);
        let missed: Vec<u64> = (0..=highest).filter(|f| !reached.contains(f)).collect();
        assert!(highest > 200 && missed.is_empty(), "frames never reached up to {highest}: {missed:?}");

        // The device stops calling back: the clock stops where its last buffer ends, so the UI's
        // stall check still sees the device stall.
        let stopped = clock.estimate_at(next_callback + NS);
        assert_eq!(stopped, clock.estimate_at(next_callback + 2 * NS), "a stopped device stops the clock");
        assert!(stopped <= clock.frames());
    }

    const NS: u64 = 1_000_000_000;

    fn clock_at(rate: u32) -> PlayClock {
        let clock = PlayClock::new(false);
        clock.set_rate(rate);
        clock
    }

    /// A Linux audio server can deliver a whole quantum as four or five 511-frame callbacks
    /// a few microseconds apart, then wait until it has played out. The two-piece limit used
    /// to jump over frames within each burst and then hold the clock still between bursts.
    #[test]
    fn a_linux_callback_burst_does_not_skip_video_frames() {
        let (rate, len) = (48_000_u32, 511_u64);
        for pieces in [4_u64, 5] {
            let clock = PlayClock::new(true);
            clock.set_rate(rate);
            // The observed four-piece pattern had intervals of 35, 32 and 30 µs.
            // Approximate these intervals and repeat at the rate of one quantum.
            let callback_at = |n: u64| n / pieces * pieces * len * NS / u64::from(rate) + n % pieces * 35_000;
            let mut next = 0;
            let mut previous = 0.0;
            let mut reached = std::collections::BTreeSet::new();
            for pass in 0..480_u64 {
                let now = pass * NS / 240;
                while callback_at(next) <= now {
                    clock.advance_at(len, callback_at(next));
                    next += 1;
                }
                let position = clock.estimate_position_at(now);
                assert!(position >= previous && position <= clock.frames() as f64, "{pieces} pieces: {previous} -> {position}");
                previous = position;
                reached.insert((position / f64::from(rate) * 60.0) as u64);
            }
            assert!(reached.len() > 110 && missed(&reached).is_empty(), "{pieces} pieces: never reached {:?}", missed(&reached));
        }
    }

    /// After filling its queue in a burst, a device may resume regular callbacks without
    /// draining the queued sound at once. Forgetting that burst would jump the playhead.
    #[test]
    fn regular_callbacks_after_a_linux_burst_do_not_move_the_clock_ahead() {
        let (rate, len) = (48_000_u32, 511_u64);
        let clock = PlayClock::new(true);
        clock.set_rate(rate);
        for _ in 0..5 {
            clock.advance_at(len, 0);
        }
        let mut next = 1;
        let mut reached = std::collections::BTreeSet::new();
        for pass in 0..240_u64 {
            let now = pass * NS / 240;
            while next * len * NS / u64::from(rate) <= now {
                clock.advance_at(len, next * len * NS / u64::from(rate));
                next += 1;
            }
            reached.insert((clock.estimate_position_at(now) / f64::from(rate) * 60.0) as u64);
        }
        assert!(reached.len() > 55 && missed(&reached).is_empty(), "never reached {:?}", missed(&reached));
    }

    /// An unpaced stream that keeps supplying frames in one burst must not make the lag grow
    /// indefinitely; it must also stop advancing once its last submitted frame is reached.
    #[test]
    fn linux_burst_tolerance_cannot_grow_without_bound() {
        let rate = 48_000_u32;
        let clock = PlayClock::new(true);
        clock.set_rate(rate);
        for _ in 0..60 {
            clock.advance_at(511, 0);
        }
        let reading = clock.estimate_at(0);
        assert!(reading + u64::from(rate) / 10 >= clock.frames(), "lag: {}", clock.frames() - reading);
        assert_eq!(clock.estimate_at(NS), clock.frames());
        assert_eq!(clock.estimate_at(2 * NS), clock.frames());
    }

    /// A new device must establish its own lag limit, not inherit the burst of the old device.
    #[test]
    fn linux_burst_history_does_not_survive_stream_restart() {
        let clock = PlayClock::new(true);
        clock.set_rate(48_000);
        for _ in 0..5 {
            clock.advance_at(511, 0);
        }
        let before = clock.estimate_at(0);
        clock.restarted();
        clock.advance_at(128, 1_000_000);
        let reading = clock.estimate_at(1_000_000);
        assert!(reading >= before && reading <= clock.frames());
        assert!(reading + 2 * 128 >= clock.frames(), "lag: {}", clock.frames() - reading);
    }

    /// One second of a device that takes `len` frames every `len / rate` seconds, with the clock
    /// read `refresh` times a second: the frames of an `fps` sequence those readings land on.
    fn frames_reached(rate: u32, len: u64, fps: f64, refresh: u64) -> std::collections::BTreeSet<u64> {
        let clock = clock_at(rate);
        let mut callbacks = 0_u64;
        (0..refresh)
            .map(|pass| {
                let now = pass * NS / refresh;
                while callbacks * len * NS / u64::from(rate) <= now {
                    clock.advance_at(len, callbacks * len * NS / u64::from(rate));
                    callbacks += 1;
                }
                (clock.estimate_at(now) as f64 / f64::from(rate) * fps) as u64
            })
            .collect()
    }

    /// The frames up to the highest one reached that no reading landed on.
    fn missed(reached: &std::collections::BTreeSet<u64>) -> Vec<u64> {
        (0..reached.last().copied().unwrap_or(0)).filter(|f| !reached.contains(f)).collect()
    }

    /// How many frames the device takes at a time does not limit the frames a sequence reaches:
    /// the clock runs through a 4096-frame buffer (85 ms at 48 kHz) as it does through a
    /// 128-frame one. A per-callback counter reaches 12 positions a second at 4096 frames.
    #[test]
    fn the_device_buffer_size_does_not_limit_the_frames_reached() {
        for rate in [44_100, 48_000, 96_000] {
            for len in [128, 256, 480, 512, 1024, 2048, 4096] {
                let reached = frames_reached(rate, len, 120.0, 240);
                assert!(reached.len() > 100 && missed(&reached).is_empty(), "{len} frames at {rate} Hz: never reached {:?}", missed(&reached));
            }
        }
    }

    /// With the clock running on, what limits the frames shown is the display, not the audio
    /// device: a display that refreshes faster than the sequence reaches every frame, and one
    /// that refreshes slower shows a new frame on every pass. Pairs within 1 % of each other
    /// (60 Hz and 59.94 fps) are left out: there the two beat, and which frames fall between
    /// passes depends on their phase.
    #[test]
    fn the_display_refresh_rate_is_what_limits_the_frames_shown() {
        for fps in [24_000.0 / 1001.0, 24.0, 25.0, 30_000.0 / 1001.0, 30.0, 50.0, 60_000.0 / 1001.0, 60.0, 100.0, 120_000.0 / 1001.0, 120.0] {
            for refresh in [60, 120, 144, 240] {
                let reached = frames_reached(48_000, 480, fps, refresh);
                let ratio = refresh as f64 / fps;
                if ratio >= 1.01 {
                    assert!(missed(&reached).is_empty(), "{fps:.3} fps at {refresh} Hz: never reached {:?}", missed(&reached));
                } else if ratio <= 0.99 {
                    assert_eq!(reached.len() as u64, refresh, "{fps:.3} fps at {refresh} Hz: every pass shows a new frame");
                }
            }
        }
    }

    /// Callbacks that come early, late, in bursts and with buffers of changing length, in no
    /// pattern a real device has: the reading never steps back, is never ahead of the frames
    /// handed over nor more than two of the largest buffers behind them, and between callbacks it advances
    /// no faster than the sample rate. Left alone it ends on the count of frames handed over and
    /// stays there.
    #[test]
    fn with_irregular_callbacks_the_clock_stays_within_two_of_the_largest_buffer_and_never_steps_back() {
        let rate = 48_000_u32;
        let clock = clock_at(rate);
        let mut seed = 0x5421_u64;
        let mut random = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % below
        };
        let (mut now, mut last, mut largest) = (0_u64, 0_u64, 0_u64);
        for callback in 0..2_000 {
            let len = [128, 256, 480, 512, 1024, 1056][random(6) as usize];
            largest = largest.max(len);
            clock.advance_at(len, now);
            // until the next callback: a burst (20 µs), a starved audio thread (35 ms), or a
            // 10 ms period that is up to half early or late
            let wait = match random(10) {
                0 => 20_000,
                1 => 35_000_000,
                _ => 5_000_000 + random(10_000_000),
            };
            let mut previous_read = None;
            for read in 0..3 {
                let at = now + wait * read / 3;
                let reading = clock.estimate_at(at);
                assert!(reading >= last, "callback {callback}: stepped back {last} -> {reading}");
                assert!(
                    reading <= clock.frames() && reading + 2 * largest >= clock.frames(),
                    "callback {callback}: {reading} is outside the last two buffers of {largest} of {} frames",
                    clock.frames()
                );
                if let Some((before, value)) = previous_read {
                    let most = (at - before) * u64::from(rate) / NS + 1;
                    assert!(reading - value <= most, "callback {callback}: advanced {} frames in {} ns", reading - value, at - before);
                }
                previous_read = Some((at, reading));
                last = reading;
            }
            now += wait;
        }
        let settled = clock.estimate_at(now + NS);
        assert_eq!((settled, clock.estimate_at(now + 10 * NS)), (clock.frames(), clock.frames()), "a stopped device stops the clock on the frames handed over");
    }

    /// A device whose buffer of `capacity` frames is topped up at every callback, as WASAPI's
    /// shared mode does: the first callback hands over a whole buffer, and each later one what
    /// the device has played out since the one before. Time is driven by hand.
    struct ToppedUp {
        clock: PlayClock,
        rate: u32,
        capacity: u64,
        /// Frames the device has played out, when (ns), and the part of a frame carried over.
        out: (u64, u64, u64),
    }

    impl ToppedUp {
        fn new(rate: u32, capacity: u64) -> Self {
            Self { clock: clock_at(rate), rate, capacity, out: (0, 0, 0) }
        }

        /// The frames the device has played out by `now`: it plays at its rate until it runs out.
        fn played_out(&mut self, now: u64) -> u64 {
            let (out, at, carried) = self.out;
            let ran = (now - at) * u64::from(self.rate) + carried;
            let out = (out + ran / NS).min(self.clock.frames());
            self.out = (out, now, if out == self.clock.frames() { 0 } else { ran % NS });
            out
        }

        fn callback(&mut self, now: u64) {
            let room = self.capacity - (self.clock.frames() - self.played_out(now));
            if room > 0 {
                self.clock.advance_at(room, now);
            }
        }

        fn reading(&self, now: u64) -> u64 {
            self.clock.estimate_at(now)
        }
    }

    /// On a device that is topped up, the clock reads the frames the device has played out,
    /// whenever the callbacks come: on time, early, late, in bursts, or not at all for a while
    /// (the device then runs out, and the clock waits with it). So a callback that is early or
    /// late moves the picture by nothing, and playback does not begin with a jump over the part
    /// of the first buffer the second callback did not replace. A clock that runs through only
    /// the last buffer handed over is ahead by the rest of the device's buffer, and jumps there.
    #[test]
    fn on_a_device_that_is_topped_up_the_clock_reads_what_the_device_has_played_out() {
        let ms = 1_000_000_u64;
        let mut device = ToppedUp::new(48_000, 1056);
        let mut seed = 0x5423_u64;
        let mut random = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % below
        };
        let (mut now, mut next_callback) = (0_u64, 0_u64);
        let mut reached = std::collections::BTreeSet::new();
        // read 240 times a second for three seconds
        for pass in 0..3 * 240_u64 {
            now = pass * NS / 240;
            while next_callback <= now {
                device.callback(next_callback);
                next_callback += match pass {
                    // the first second: every 10 ms
                    0..240 => 10 * ms,
                    // then early and late, and now and then twice in a row
                    240..480 => [20_000, 4 * ms, 8 * ms, 10 * ms, 12 * ms, 19 * ms][random(6) as usize],
                    // then a starved audio thread: the device runs out between callbacks
                    _ => 10 * ms + random(4) / 3 * 50 * ms,
                };
            }
            let (reading, out) = (device.reading(now), device.played_out(now));
            assert!(reading.abs_diff(out) <= 1, "pass {pass}: the clock reads {reading}, the device has played out {out}");
            if pass < 480 {
                reached.insert((reading as f64 / 48_000.0 * (120_000.0 / 1001.0)) as u64);
            }
        }
        assert!(reached.len() > 200 && missed(&reached).is_empty(), "while the device never ran out, never reached {:?}", missed(&reached));
        assert_eq!(device.reading(now + NS), device.clock.frames(), "a stopped device stops the clock on the frames handed over");
    }

    #[test]
    fn the_clock_keeps_its_subsample_position_even_during_an_update() {
        let clock = clock_at(48_000);
        clock.advance_at(480, 0);
        let before = clock.estimate_position_at(9_010_000);
        assert!(before > 432.0 && before < 433.0, "subsample position: {before}");
        clock.seq.fetch_add(1, Ordering::SeqCst);
        assert_eq!(clock.estimate_position_at(10_000_000), before);
    }

    /// Read at any point of the audio thread's update (it can be descheduled in the middle of
    /// one), the clock repeats its last reading: the reader gives up after a bounded number of
    /// tries instead of waiting. The bare counter there is a buffer ahead, and the next reading
    /// would step back from it. Once the update is complete the clock runs on from the new buffer.
    #[test]
    fn read_in_the_middle_of_a_device_callback_the_clock_does_not_jump_ahead_and_back() {
        let (rate, ms) = (48_000_u32, 1_000_000_u64);
        let clock = clock_at(rate);
        assert_eq!(clock.estimate_at(5 * ms), 0, "nothing was handed over yet");
        clock.advance_at(480, 0);
        let before = clock.estimate_at(9 * ms);
        // the next callback's update, one store at a time
        clock.seq.fetch_add(1, Ordering::SeqCst);
        let during = clock.estimate_at(10 * ms);
        assert_eq!(during, before, "the lock is taken");
        clock.played.store(960, Ordering::SeqCst);
        assert_eq!(clock.estimate_at(10 * ms), before, "the buffer is counted");
        clock.position.store(480, Ordering::SeqCst);
        assert_eq!(clock.estimate_at(10 * ms), before, "the clock's position is stored");
        clock.last_at.store(10 * ms, Ordering::SeqCst);
        assert_eq!(clock.estimate_at(10 * ms), before, "its time is stored");
        clock.seq.fetch_add(1, Ordering::SeqCst);
        // one millisecond (48 frames) into the second 480-frame buffer
        let after = clock.estimate_at(11 * ms);
        assert_eq!(after, 480 + 48);
        // a new `start` begins from zero again, whatever was read before
        clock.reset();
        assert_eq!(clock.estimate_at(12 * ms), 0);
    }

    /// With the audio thread writing while another thread reads: every snapshot the reader gets is
    /// from one update (the buffer's time and the clock's position belong to its frame count), and the readings
    /// never step back or run ahead of the frames handed over. No timing is asserted.
    #[test]
    fn a_reader_racing_the_audio_thread_sees_whole_updates_and_a_clock_that_never_steps_back() {
        // Each update is recognisable: the buffer's time is the frame count before it, its length
        // follows from that count, and the clock, which runs a frame a nanosecond, is on that count.
        let len_after = |played: u64| 64 * (1 + (played / 64) % 7);
        let rate = 1_000_000_000_u32; // one frame a nanosecond, so times are frame counts
        let clock = clock_at(rate);
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut played = 0_u64;
                for _ in 0..50_000 {
                    let len = len_after(played);
                    clock.advance_at(len, played);
                    played += len;
                }
                done.store(true, Ordering::SeqCst);
            });
            let (mut last, mut reads) = (0_u64, 0_u64);
            loop {
                let finished = done.load(Ordering::SeqCst);
                if let Some(state) = clock.snapshot() {
                    let ClockState { played, position, at, .. } = state;
                    assert!(
                        played == 0 || (at < played && played - at == len_after(at) && position == at),
                        "a torn snapshot: {played} frames, the last buffer at {at}, the clock then at {position}"
                    );
                }
                // read at the end of the newest buffer and at points inside it
                reads += 1;
                let reading = clock.estimate_at(clock.frames().saturating_sub(reads % 3 * 100));
                assert!(reading >= last, "stepped back {last} -> {reading}");
                assert!(reading <= clock.frames(), "{reading} is ahead of the {} frames handed over", clock.frames());
                last = reading;
                if finished {
                    break;
                }
            }
            assert_eq!(clock.estimate_at(clock.frames() + 448), clock.frames(), "read after the last update, once the largest buffer has run out");
        });
    }

    /// A stream restarted on another device keeps the frame count, and from its first callback
    /// the clock is held within two of the new device's pieces of the count, not of the old one's.
    #[test]
    fn a_restarted_stream_keeps_the_count_and_reads_by_its_own_devices_buffer() {
        let (rate, ms) = (48_000_u32, 1_000_000_u64);
        let clock = clock_at(rate);
        clock.advance_at(4096, 0);
        let before = clock.estimate_at(10 * ms);
        clock.restarted();
        clock.advance_at(480, 20 * ms);
        let resumed = clock.estimate_at(20 * ms);
        assert!(resumed >= before && resumed <= clock.frames(), "{before} -> {resumed} of {}", clock.frames());
        assert!(resumed + 2 * 480 >= clock.frames(), "{resumed} is more than two 480-frame pieces behind {}", clock.frames());
    }

    /// A callback that comes early does not move the clock (the review's case: 480 frames at
    /// 45.5 ms instead of 50 ms, on a device that takes 480 frames every time). The reading goes on
    /// at the sample rate through it, so no frame of a 119.88 fps sequence is jumped over.
    #[test]
    fn a_callback_that_comes_early_does_not_move_the_clock() {
        let (rate, len) = (48_000_u32, 480_u64);
        let clock = clock_at(rate);
        let callback_at = |n: u64| if n == 5 { 45_500_000 } else { n * 10_000_000 };
        let (mut next, mut previous) = (0_u64, None);
        let mut reached = std::collections::BTreeSet::new();
        for pass in 0..48_u64 {
            let now = pass * NS / 240;
            while callback_at(next) <= now {
                clock.advance_at(len, callback_at(next));
                next += 1;
            }
            let reading = clock.estimate_at(now);
            if let Some((before, value)) = previous {
                let most = (now - before) * u64::from(rate) / NS + 1;
                assert!(reading >= value && reading - value <= most, "pass {pass}: {value} -> {reading} in {} ns", now - before);
            }
            previous = Some((now, reading));
            reached.insert((reading as f64 / f64::from(rate) * (120_000.0 / 1001.0)) as u64);
        }
        assert!(reached.len() > 20 && missed(&reached).is_empty(), "never reached {:?}", missed(&reached));
    }

    /// A device whose own clock runs a little fast or slow against the computer's (its callbacks
    /// come every 9.95 ms or 10.05 ms, for ten seconds, far more than a real device is off): the
    /// reading stays within two pieces of the count, never moves by more than a few frames beyond
    /// the sample rate, and misses no frame. Nothing accumulates.
    #[test]
    fn a_device_clock_that_runs_fast_or_slow_does_not_carry_the_reading_away() {
        let (rate, len) = (48_000_u32, 480_u64);
        for period in [9_950_000_u64, 10_050_000] {
            let clock = clock_at(rate);
            let (mut next, mut previous) = (0_u64, None);
            let mut reached = std::collections::BTreeSet::new();
            for pass in 0..10 * 240_u64 {
                let now = pass * NS / 240;
                while next * period <= now {
                    clock.advance_at(len, next * period);
                    next += 1;
                }
                let reading = clock.estimate_at(now);
                assert!(reading <= clock.frames() && reading + 2 * len >= clock.frames(), "{period} ns, pass {pass}: {reading} of {}", clock.frames());
                if let Some((before, value)) = previous {
                    let most = (now - before) * u64::from(rate) / NS + 4;
                    assert!(reading >= value && reading - value <= most, "{period} ns, pass {pass}: {value} -> {reading}");
                }
                previous = Some((now, reading));
                reached.insert((reading as f64 / f64::from(rate) * (120_000.0 / 1001.0)) as u64);
            }
            assert!(reached.len() > 1000 && missed(&reached).is_empty(), "{period} ns: never reached {:?}", missed(&reached));
        }
    }

    #[test]
    fn a_panicking_mixer_plays_silence_and_fails_the_stream() {
        let (played, health) = (PlayClock::new(false), Health::default());
        let fill: Mutex<Fill> = Mutex::new(Box::new(|buf: &mut [f32], _| {
            buf.fill(0.5);
            panic!("mixer bug");
        }));
        let mut buf = [1.0_f32; 4];
        render(&fill, &mut buf, 2, &played, &health);
        assert_eq!(buf, [0.0; 4]);
        assert_eq!(played.frames(), 0);
        assert!(health.failed.load(Ordering::SeqCst));
        // later callbacks stay silent instead of re-entering the broken mixer
        buf = [1.0; 4];
        render(&fill, &mut buf, 2, &played, &health);
        assert_eq!(buf, [0.0; 4]);
    }
}
