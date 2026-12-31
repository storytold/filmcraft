//! cpal audio output: the playback master clock. Settings ▸ Audio Hardware picks the host
//! ("Device Class"), the output device, the I/O buffer size and the sample rate.
//!
//! Playback is mixed at the rate the settings ask for. A device that cannot open at it (WASAPI
//! shared mode opens only at its own mix rate) opens at its own, and the mix is converted to it
//! ([`at_device_rate`]); the clock is counted in mix frames either way.
//!
//! A stream the device drops while playing (an ALSA xrun the backend does not recover from, which
//! cpal reports as `poll() returned POLLERR`; an unplugged device) is restarted by
//! [`AudioOut::recover`], keeping the played-frame clock and the play-ahead mixer, so sound
//! resumes where it stopped instead of playback going silent (#840).
//!
//! The scrub grain plays on [`CpalScrubOut`], a second output owned by its own thread, because
//! opening a WASAPI stream can take 0.5-1 s and a playhead drag cannot wait for it (#2633).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use filmcraft_audio_dsp::resample::StreamResampler;
use filmcraft_engine::settings::AudioHardwarePrefs;
use filmcraft_ui_egui::scrub::ScrubOut;
use filmcraft_ui_egui::{AudioDevices, AudioOut};

/// The playback mixer callback handed to [`AudioOut::start`].
type Fill = Box<dyn FnMut(&mut [f32], usize) + Send>;

pub struct CpalOut {
    stream: Option<cpal::Stream>,
    /// The running playback's mixer, shared with the stream so a restarted stream continues it.
    fill: Option<Arc<Mutex<Fill>>>,
    played: Arc<AtomicU64>,
    health: Arc<Health>,
    watchdog: Watchdog,
    /// Time base for the watchdog.
    epoch: Instant,
    /// The mix rate: what `fill` is called for.
    rate: u32,
    /// The rate the device stream runs at; `rate` is converted to it when they differ.
    device_rate: u32,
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

/// The sample rate the settings ask playback to be mixed at; 0 = the device's own.
fn wanted_rate(hw: &AudioHardwarePrefs, document_rate: Option<u32>) -> u32 {
    hw.playback_rate(document_rate).unwrap_or(0)
}

/// The mix rate for the wanted one on a device running at `device_rate`.
fn mix_rate(want: u32, device_rate: u32) -> u32 {
    if want == 0 { device_rate } else { want }
}

/// `frames` counted at the device's rate, as frames of the mix.
fn mix_frames(frames: u64, mix_rate: u32, device_rate: u32) -> u64 {
    u64::try_from(u128::from(frames) * u128::from(mix_rate) / u128::from(device_rate.max(1))).unwrap_or(u64::MAX)
}

/// `fill`, which renders at `mix_rate`, as the callback of a device running at `device_rate`:
/// `fill` itself when the rates are equal, else converted by the band-limited resampler. `fill`
/// is then asked for consecutive blocks from its first frame on, a little ahead of the device.
/// Once the buffers have grown to the block size the callback does not allocate.
fn at_device_rate(mut fill: Fill, mix_rate: u32, device_rate: u32) -> Fill {
    if mix_rate == device_rate {
        return fill;
    }
    let mut resampler = StreamResampler::new(mix_rate, device_rate);
    let mut next = 0i64;
    Box::new(move |buf: &mut [f32], channels: usize| {
        let Some(frames) = buf.len().checked_div(channels) else {
            buf.fill(0.0);
            return;
        };
        resampler.process_interleaved(next, buf, channels, |start, block| {
            // the converter reads a little before the first frame: silence, `fill` not called
            let silent = usize::try_from(start.saturating_neg()).unwrap_or(0).saturating_mul(channels);
            if let Some(rest) = block.get_mut(silent..)
                && !rest.is_empty()
            {
                fill(rest, channels);
            }
        });
        next = next.saturating_add(frames as i64);
    })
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
    let want = wanted_rate(hw, document_rate);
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
    played: Arc<AtomicU64>,
    health: Arc<Health>,
) -> Result<cpal::Stream, String> {
    let channels = usize::from(config.channels);
    let stream = match format {
        cpal::SampleFormat::F32 => {
            let error_health = health.clone();
            dev.build_output_stream(
                *config,
                move |buf: &mut [f32], _| render(&fill, buf, channels, &played, &health),
                move |e| stream_error(&error_health, e),
                None,
            )
        }
        cpal::SampleFormat::I8 => converted_stream::<i8>(dev, config, fill, played, health),
        cpal::SampleFormat::I16 => converted_stream::<i16>(dev, config, fill, played, health),
        cpal::SampleFormat::I24 => converted_stream::<cpal::I24>(dev, config, fill, played, health),
        cpal::SampleFormat::I32 => converted_stream::<i32>(dev, config, fill, played, health),
        cpal::SampleFormat::I64 => converted_stream::<i64>(dev, config, fill, played, health),
        cpal::SampleFormat::U8 => converted_stream::<u8>(dev, config, fill, played, health),
        cpal::SampleFormat::U16 => converted_stream::<u16>(dev, config, fill, played, health),
        cpal::SampleFormat::U32 => converted_stream::<u32>(dev, config, fill, played, health),
        cpal::SampleFormat::U64 => converted_stream::<u64>(dev, config, fill, played, health),
        cpal::SampleFormat::F64 => converted_stream::<f64>(dev, config, fill, played, health),
        other => return Err(format!("unsupported sample format {other:?}")),
    };
    stream.map_err(|e| e.to_string())
}

fn converted_stream<T>(
    dev: &cpal::Device,
    config: &cpal::StreamConfig,
    fill: Arc<Mutex<Fill>>,
    played: Arc<AtomicU64>,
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
            render(&fill, &mut scratch, channels, &played, &health);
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
            played: Arc::new(AtomicU64::new(0)),
            health: Arc::new(Health::default()),
            watchdog: Watchdog::default(),
            epoch: Instant::now(),
            rate: cfg.as_ref().map_or(48_000, |c| c.sample_rate()),
            device_rate: cfg.as_ref().map_or(48_000, |c| c.sample_rate()),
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

    /// The configured output device and the stream configuration to open it with.
    fn device(&mut self) -> Result<(cpal::Device, cpal::SupportedStreamConfig), String> {
        let host = host(&self.hw.device_class);
        let DeviceChoice { device: dev, fallback } = output_device(&host, &self.hw.default_output, &self.fallback).ok_or("no output device")?;
        self.note = fallback;
        let cfg = self.config(&dev)?;
        if cfg.channels() == 0 || cfg.sample_rate() == 0 {
            return Err("the output device returned an invalid channel count or sample rate".into());
        }
        Ok((dev, cfg))
    }

    /// Open a stream on `dev` and play `fill`, which renders at `cfg`'s rate, on it.
    fn open(&mut self, dev: &cpal::Device, cfg: &cpal::SupportedStreamConfig, fill: Arc<Mutex<Fill>>) -> Result<(), String> {
        let mut config: cpal::StreamConfig = (*cfg).into();
        if let cpal::SupportedBufferSize::Range { min, max } = cfg.buffer_size()
            && (*min..=*max).contains(&self.hw.buffer_size)
        {
            config.buffer_size = cpal::BufferSize::Fixed(self.hw.buffer_size);
        }
        self.device_rate = cfg.sample_rate();
        self.channels = cfg.channels();
        let stream = stream_for(dev, &config, cfg.sample_format(), fill, self.played.clone(), self.health.clone())?;
        stream.play().map_err(|e| e.to_string())?;
        self.stream = Some(stream);
        Ok(())
    }

    /// Replace a dropped stream with a new one on the same mixer, clock and format.
    fn restart(&mut self) -> Result<(), String> {
        let fill = self.fill.clone().ok_or("nothing is playing")?;
        // the mixer (and its converter) was set up for this device rate and channel count
        let expect = (self.device_rate, self.channels);
        // The old stream (and its audio thread) goes first: only one stream ever runs the mixer.
        self.stream = None;
        self.health.clear_errors();
        let (dev, cfg) = self.device()?;
        if expect != (cfg.sample_rate(), cfg.channels()) {
            // A retry builds a fresh mixer from these values even if this mixer can no longer run.
            self.device_rate = cfg.sample_rate();
            self.rate = mix_rate(wanted_rate(&self.hw, self.document_rate), self.device_rate);
            self.channels = cfg.channels();
            return Err(format!("the output device now runs at {} Hz with {} channels", cfg.sample_rate(), cfg.channels()));
        }
        self.open(&dev, &cfg, fill)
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
fn render(fill: &Mutex<Fill>, buf: &mut [f32], channels: usize, played: &AtomicU64, health: &Health) {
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
    played.fetch_add((buf.len() / channels.max(1)) as u64, Ordering::SeqCst);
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
        self.played.store(0, Ordering::SeqCst);
        self.health = Arc::new(Health::default());
        self.watchdog.reset(self.epoch.elapsed());
        let (dev, cfg) = self.device()?;
        // the caller built `fill` for `sample_rate()`; the device may run at another rate
        let fill = Arc::new(Mutex::new(at_device_rate(fill, self.rate, cfg.sample_rate())));
        self.open(&dev, &cfg, fill.clone())?;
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
        match self.watchdog.check(self.epoch.elapsed(), self.played.load(Ordering::SeqCst), errored, lost) {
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
        // the callback counts device frames; the clock is read in mix frames
        self.stream
            .as_ref()
            .filter(|_| !self.health.failed.load(Ordering::SeqCst))
            .map(|_| mix_frames(self.played.load(Ordering::SeqCst), self.rate, self.device_rate))
    }
    fn devices(&self) -> AudioDevices {
        let h = host(&self.hw.device_class);
        let outputs = h.output_devices().map(|d| list_devices(d).into_iter().map(|l| l.label).collect()).unwrap_or_default();
        let inputs = h.input_devices().map(|d| list_devices(d).into_iter().map(|l| l.label).collect()).unwrap_or_default();
        let (output_channels, output_rate) = output_device(&h, &self.hw.default_output, &self.fallback).map_or((0, 0), |c| match self.config(&c.device) {
            Ok(cfg) => (cfg.channels(), cfg.sample_rate()),
            Err(e) => {
                log::debug!("output device configuration unavailable: {e}");
                (0, 0)
            }
        });
        let mix_rate = if output_rate == 0 { 0 } else { mix_rate(wanted_rate(&self.hw, self.document_rate), output_rate) };
        AudioDevices { hosts: cpal::available_hosts().iter().map(|h| h.name().to_string()).collect(), inputs, outputs, output_channels, output_rate, mix_rate }
    }
    fn configure(&mut self, hw: &AudioHardwarePrefs, document_rate: Option<u32>) {
        self.hw = hw.clone();
        self.document_rate = document_rate;
        // the rate playback mixes at must be known before `start`
        let want = wanted_rate(&self.hw, self.document_rate);
        self.rate = mix_rate(want, self.rate);
        let host = host(&self.hw.device_class);
        if let Some(choice) = output_device(&host, &self.hw.default_output, &self.fallback)
            && let Ok(cfg) = self.config(&choice.device)
        {
            self.device_rate = cfg.sample_rate();
            self.rate = mix_rate(want, self.device_rate);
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
    /// The grain's mixer and the rate it mixes at.
    Play(Fill, u32),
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
        open: impl FnMut(&AudioHardwarePrefs, Option<u32>, u32, Fill) -> Result<(S, Arc<Mutex<Fill>>, u32), String> + Send + 'static,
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
        self.send(ScrubCmd::Play(fill, self.rate));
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
    mut open: impl FnMut(&AudioHardwarePrefs, Option<u32>, u32, Fill) -> Result<(S, Arc<Mutex<Fill>>, u32), String>,
) {
    let mut stream: Option<S> = None;
    // the mixer the open stream's callback runs (a new grain swaps in the current one), and the
    // rate its device runs at
    let mut slot: Option<(Arc<Mutex<Fill>>, u32)> = None;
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
            ScrubCmd::Play(fill, rate) => match slot.as_ref() {
                // the stream is still warm: play this grain's mixer on it
                Some((slot, device_rate)) => {
                    let fill = at_device_rate(fill, rate, *device_rate);
                    *slot.lock().unwrap_or_else(PoisonError::into_inner) = fill;
                }
                None => match open(&hw, document_rate, rate, fill) {
                    Ok((s, f, device_rate)) => {
                        stream = Some(s);
                        slot = Some((f, device_rate));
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

/// The rate the scrub grain is mixed at: the settings', else the device's, read without opening
/// a stream.
fn scrub_rate(hw: &AudioHardwarePrefs, document_rate: Option<u32>) -> u32 {
    let want = wanted_rate(hw, document_rate);
    if want != 0 {
        return want;
    }
    let host = host(&hw.device_class);
    output_device(&host, &hw.default_output, &Mutex::new(None)).map_or(48_000, |c| match c.device.default_output_config() {
        Ok(cfg) => cfg.sample_rate(),
        Err(e) => {
            log::debug!("scrub stream configuration unavailable: {e}");
            48_000
        }
    })
}

/// Open a scrub stream playing `fill`, which mixes at `rate`; also returns the device's rate.
fn open_scrub(hw: &AudioHardwarePrefs, document_rate: Option<u32>, rate: u32, fill: Fill) -> Result<(cpal::Stream, Arc<Mutex<Fill>>, u32), String> {
    let host = host(&hw.device_class);
    let dev = output_device(&host, &hw.default_output, &Mutex::new(None)).ok_or("no output device")?.device;
    let cfg = stream_config(hw, document_rate, &dev)?;
    let mut config: cpal::StreamConfig = cfg.into();
    if let cpal::SupportedBufferSize::Range { min, max } = cfg.buffer_size()
        && (*min..=*max).contains(&hw.buffer_size)
    {
        config.buffer_size = cpal::BufferSize::Fixed(hw.buffer_size);
    }
    let device_rate = cfg.sample_rate();
    let fill = Arc::new(Mutex::new(at_device_rate(fill, rate, device_rate)));
    let stream = stream_for(&dev, &config, cfg.sample_format(), fill.clone(), Arc::new(AtomicU64::new(0)), Arc::new(Health::default()))?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, fill, device_rate))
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
        let open = move |_: &AudioHardwarePrefs, _: Option<u32>, rate: u32, fill: Fill| {
            let _ = gate.recv();
            let _ = log.send("opened");
            Ok((FakeStream(log.clone()), Arc::new(Mutex::new(fill)), rate))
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

    /// The level of a 15 kHz tone mixed as a stereo stream at `rate` from the mix's own position,
    /// as playback's mixer does.
    fn tone_fill(rate: u32) -> Fill {
        let mut cursor = 0u64;
        Box::new(move |buf: &mut [f32], ch: usize| {
            for frame in buf.chunks_mut(ch) {
                frame.fill(tone(cursor, rate));
                cursor += 1;
            }
        })
    }

    fn tone(frame: u64, rate: u32) -> f32 {
        (0.5 * (std::f64::consts::TAU * 15_000.0 * frame as f64 / f64::from(rate)).sin()) as f32
    }

    /// `frames` stereo frames from `fill`, asked for in callbacks of the sizes in `blocks`.
    fn callbacks(fill: &mut Fill, blocks: &[usize], frames: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for &n in blocks.iter().cycle() {
            if out.len() >= frames * 2 {
                break;
            }
            let mut buf = vec![9.0; n.min(frames - out.len() / 2) * 2];
            fill(&mut buf, 2);
            out.extend(buf);
        }
        out
    }

    /// A 48 kHz mix on a 44.1 kHz device plays the same tone, at its level and without delay,
    /// however large the callbacks are.
    #[test]
    fn a_mix_is_converted_to_the_device_rate() {
        let play = |blocks: &[usize]| callbacks(&mut at_device_rate(tone_fill(48_000), 48_000, 44_100), blocks, 8_000);
        let out = play(&[441]);
        assert_eq!(out, play(&[1, 512, 33, 1024]));
        // past the first 2 ms, where the filter also sees the silence before the mix
        for (n, frame) in out.chunks(2).enumerate().skip(100) {
            let want = tone(n as u64, 44_100);
            assert!(frame.iter().all(|x| (x - want).abs() < 2e-3), "frame {n}: {frame:?} vs {want}");
        }
        // no channels: nothing to write, and no panic
        let mut fill = at_device_rate(tone_fill(48_000), 48_000, 44_100);
        let mut buf = [1.0; 3];
        fill(&mut buf, 0);
        assert_eq!(buf, [0.0; 3]);
    }

    #[test]
    fn equal_rates_hand_the_callback_to_the_mixer_untouched() {
        let got = callbacks(&mut at_device_rate(tone_fill(48_000), 48_000, 48_000), &[64, 7], 300);
        assert_eq!(got, callbacks(&mut tone_fill(48_000), &[300], 300));
    }

    #[test]
    fn the_clock_is_read_in_mix_frames() {
        // one second of device frames is one second of the mix, and it never runs backwards
        assert_eq!(mix_frames(44_100, 48_000, 44_100), 48_000);
        assert_eq!(mix_frames(96_000, 44_100, 96_000), 44_100);
        let at: Vec<u64> = (0..2_000).map(|n| mix_frames(n, 48_000, 44_100)).collect();
        assert!(at.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] <= 2));
        assert!(mix_frames(u64::MAX, 384_000, 1) == u64::MAX);
    }

    #[test]
    fn the_settings_name_the_mix_rate_or_leave_it_to_the_device() {
        let mix = |sample_rate, force_document_rate, document| {
            let hw = AudioHardwarePrefs { sample_rate, force_document_rate, ..AudioHardwarePrefs::default() };
            mix_rate(wanted_rate(&hw, document), 44_100)
        };
        assert_eq!(mix(48_000, false, Some(96_000)), 48_000);
        assert_eq!(mix(48_000, true, Some(96_000)), 96_000, "the sequence's rate");
        assert_eq!(mix(48_000, true, None), 48_000, "no sequence");
        for nonsense in [0, 1, 7_999, 384_001, u32::MAX] {
            assert_eq!(mix(nonsense, false, None), 44_100, "{nonsense}: the device's own rate");
        }
    }

    /// A grain that swaps into a stream already open is converted like the one that opened it.
    #[test]
    fn grains_on_an_open_scrub_stream_are_converted() {
        let (slots, opened) = channel();
        let open = move |_: &AudioHardwarePrefs, _: Option<u32>, rate: u32, fill: Fill| {
            let fill = Arc::new(Mutex::new(at_device_rate(fill, rate, 44_100)));
            let _ = slots.send(fill.clone());
            Ok(((), fill, 44_100))
        };
        let mut out = CpalScrubOut::spawn(48_000, AudioHardwarePrefs::default(), None, open);
        out.play(silence());
        let slot = opened.recv_timeout(ms(5_000)).unwrap();
        let (asked, frames) = channel();
        out.play(Box::new(move |buf: &mut [f32], ch: usize| {
            let _ = asked.send(buf.len() / ch);
        }));
        out.release();
        let mut buf = vec![0.0; 441 * 2];
        (*slot.lock().unwrap())(&mut buf, 2);
        let asked = frames.try_recv().unwrap();
        assert!((480..700).contains(&asked), "441 device frames asked the 48 kHz grain for {asked}");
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
        let (played, health) = (AtomicU64::new(0), Health::default());
        let fill: Mutex<Fill> = Mutex::new(Box::new(|buf: &mut [f32], _| buf.fill(0.25)));
        let mut buf = [1.0_f32; 8];
        render(&fill, &mut buf, 2, &played, &health);
        assert_eq!((buf, played.load(Ordering::SeqCst)), ([0.25; 8], 4));
        // a mixer still held elsewhere plays silence without moving the clock
        {
            let _held = fill.lock().unwrap();
            render(&fill, &mut buf, 2, &played, &health);
        }
        assert_eq!((buf, played.load(Ordering::SeqCst)), ([0.0; 8], 4));
        // zero channels from a broken driver must not divide by zero
        render(&fill, &mut buf, 0, &played, &health);
        assert_eq!(played.load(Ordering::SeqCst), 12);
    }

    #[test]
    fn a_panicking_mixer_plays_silence_and_fails_the_stream() {
        let (played, health) = (AtomicU64::new(0), Health::default());
        let fill: Mutex<Fill> = Mutex::new(Box::new(|buf: &mut [f32], _| {
            buf.fill(0.5);
            panic!("mixer bug");
        }));
        let mut buf = [1.0_f32; 4];
        render(&fill, &mut buf, 2, &played, &health);
        assert_eq!(buf, [0.0; 4]);
        assert_eq!(played.load(Ordering::SeqCst), 0);
        assert!(health.failed.load(Ordering::SeqCst));
        // later callbacks stay silent instead of re-entering the broken mixer
        buf = [1.0; 4];
        render(&fill, &mut buf, 2, &played, &health);
        assert_eq!(buf, [0.0; 4]);
    }
}
