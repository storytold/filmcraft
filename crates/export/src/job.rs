//! Step-wise export of the encoded-video formats (H.264 MP4/MOV, ProRes / DNxHR / Motion-JPEG MOV).
//!
//! [`Exporter::step`] renders, encodes and muxes one batch of frames (plus the audio up to its
//! end) per call, so a host without threads (the web app) can run an export a slice at a time
//! between UI frames; [`crate::export`] simply loops it on a worker thread.
//!
//! Before the first batch, loudness normalization (when enabled) measures the export range. A
//! two-pass VBR H.264 export renders and analyses every frame once (first pass, nothing written),
//! then encodes for real with the first pass's statistics.
//!
//! When a source's bytes are not available yet (asynchronous web reads mark
//! [`filmcraft_media::pending`]), the video batch is rendered again on the next call: nothing is encoded
//! from frames with missing media. Known, pre-existing web issue (TODO, separate fix): the audio pull
//! has already advanced its position when it hits a pending source, so a retried group loses its audio.
//!
//! The file does not depend on how many frames a step renders (one per core natively, one on the
//! web): packets go to the muxer in fixed groups of [`INTERLEAVE`] output frames, each followed by
//! the audio up to its end, so the same project and settings give the same bytes on any machine.
//!
//! # Overlapping render and encode
//!
//! Rendering a batch is parallel (rayon); encoding, muxing and the audio are serial and own the
//! encoder, the container writer and the audio state. Run one after the other the wall time was
//! `render + encode + audio + mux`. A step now renders batch *k+1* on the rayon pool
//! ([`rayon::in_place_scope`] + `spawn`) while the *calling* thread encodes, muxes and mixes the
//! audio of batch *k*, and keeps the finished frames in `ahead` for the next step: the wall time
//! is about `max(render, encode + audio + mux)`. Design points:
//!
//! * **Bytes do not change.** Batches are cut exactly as before (`next .. next + batch`), frames
//!   are encoded in order, and the audio / mux interleave still follows [`INTERLEAVE`] groups, so
//!   the file is identical with or without overlap, on any core count and for any step size
//!   (`determinism_tests`).
//! * **The encode side stays on the thread that called [`Exporter::step`].** Encoders (hardware
//!   ones in particular) may be tied to a thread, and the exporter need not be `Send`; only the
//!   render of the next batch moves to the pool. It needs no `&mut` access to the exporter: it
//!   holds an `Arc<Pipeline>` and the source provider.
//! * **Pending media.** [`filmcraft_media::pending`] is a thread-local flag, set by web readers
//!   (whose export never overlaps: wasm has no threads, so [`Exporter::overlapping`] is false and
//!   every step is the sequential render-then-encode of before). The render of a batch takes the
//!   flag after every frame, on whatever thread drew it, and a batch that saw it is discarded:
//!   a prefetched batch that hit pending is dropped and rendered again by the next step, and
//!   nothing is ever encoded from it. The audio pull checks the flag on the encoding thread right
//!   after pulling, before a frame is encoded (the batch is then not encoded; its audio is not
//!   recovered, see the known issue above) and the prefetched batch is dropped too, because the step
//!   did not advance `next`.
//! * **Cancellation** is checked at the start of every step, which drops the prefetched frames;
//!   the prefetch is not started once it is set.
//! * **Panics.** The prefetch runs under `catch_unwind` and becomes an [`ExportError`]; a panic of
//!   the encode side unwinds the calling thread as before (the job guard turns it into an error).
//! * **Memory.** Two batches are in flight instead of one, so the batch is capped by
//!   [`IN_FLIGHT_BUDGET`]: `2 * batch * frame_bytes <= budget`, at least one frame
//!   ([`overlap_batch`]). A batch never grows over what it was without overlap, so the peak is the
//!   old peak plus at most the finished frames of the batch being encoded (half the budget,
//!   256 MiB); a 4K HDR export (100 MB a frame) runs 2-frame batches and 4K SDR 8-frame ones instead of 16. Frames are
//!   dropped as soon as they are encoded.
//! * **Two-pass** exports overlap in the analysis pass (encode only) and in the real pass; the
//!   prefetch never runs past the end of a pass.
//! * **Timers.** `Render` and `Encode` are wall times of work that now runs at the same time, so
//!   their sum may exceed the export's wall time; `Wait` is the time the encoding side then spent
//!   waiting for the render (large: render-bound; near zero: encode-bound).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use craft_media::matroska::{LacingMode, MkvWriter, MuxOptions, TrackKind, TrackSpec};
use filmcraft_isobmff::{Brand, Mp4Writer, PcmConfig, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_time::FrameRate;
use rayon::prelude::*;

use crate::audio_out::AudioOut;
use crate::mkv_out::{EncodedAudio, MkvMux};
use crate::mxf_out::{MxfMux, MxfSetup};
use crate::pipeline::{Frame, Pipeline};
use crate::settings::{AudioCodec, BitrateMode, HardwareEncoding};
use crate::stats::note_hw_resident_frame;
use crate::{
    AudioEncoder, ColorSignal, EncodedPacket, EncoderFactory, EncoderFrame, ExportError, ExportSettings, Format, H264Pass, HwEncodeWalk, Out, PrepareAhead,
    Progress, Report, Result, Stage, VideoEncoder, audio_factories, export_range, frame_span, note_stage, sound_span, timed, video_factories,
};

/// Output frames per interleaved group: the video packets of these frames, then the audio up to
/// their end, form one chunk of each track. Fixed (not the batch size, which follows the core
/// count) so the file layout is the same on every machine.
pub const INTERLEAVE: i64 = 16;

/// Opus runs at 48 kHz in a WebM file, in 20 ms frames.
const OPUS_RATE: u32 = 48_000;
const OPUS_FRAME_SAMPLES: usize = 960;

/// Most bytes of rendered frames an overlapped export keeps in flight (the batch being encoded and
/// the one being rendered), see [`overlap_batch`].
pub const IN_FLIGHT_BUDGET: u64 = 1 << 29;

/// Bytes of one [`Frame`] of a `w` x `h` export: RGBA8 (4 per pixel), three f32 per pixel for float
/// frames, or both (16) for a float frame that also keeps its RGBA8 ([`Pipeline::keeps_rgba_with_floats`]).
pub(crate) fn frame_bytes(w: u32, h: u32, float: bool, keeps_rgba: bool) -> u64 {
    let per_pixel = match (float, keeps_rgba) {
        (false, _) => 4,
        (true, false) => 12,
        (true, true) => 16,
    };
    u64::from(w).saturating_mul(u64::from(h)).saturating_mul(per_pixel)
}

/// Frames per batch when two batches are in flight: `batch` (what a sequential export would use),
/// lowered so that `2 * frames * frame_bytes` stays within `budget`, but never below one frame.
pub(crate) fn overlap_batch(batch: i64, frame_bytes: u64, budget: u64) -> i64 {
    let want = u64::try_from(batch.max(1)).unwrap_or(1);
    let fit = (budget / 2) / frame_bytes.max(1);
    i64::try_from(fit.min(want)).unwrap_or(1).max(1)
}

/// A batch rendered while the previous one was being encoded.
struct Ahead {
    /// First frame.
    first: i64,
    frames: Vec<Frame>,
}

/// Render frames `f..end` in parallel. `None` when a source was not ready for one of them (the
/// pending flag, taken after every frame because it is per thread): the batch is incomplete and
/// must be rendered again.
/// `prepare` (the encoder's [`VideoEncoder::prepare_ahead`]) then works on each frame that is
/// host pixels, numbered from `f0` like [`EncoderFrame::index`]; a frame that stays resident on
/// the GPU skips it.
fn render_batch(
    pipe: &Pipeline,
    f: i64,
    end: i64,
    sources: &dyn SourceProvider,
    prepare: Option<&PrepareAhead>,
    f0: i64,
    accepts_gpu: bool,
) -> Option<Vec<Frame>> {
    let pending = AtomicBool::new(false);
    let frames: Vec<Frame> = (f..end)
        .into_par_iter()
        .map(|fi| {
            let frame = pipe.frame_for_encoder(fi, sources, accepts_gpu);
            if filmcraft_media::pending::take() {
                pending.store(true, Ordering::Relaxed);
            }
            if let (Some(prepare), Frame::Pixels(rgba, hdr)) = (prepare, &frame) {
                let index = u64::try_from(fi - f0).unwrap_or(u64::MAX);
                prepare(&EncoderFrame { width: pipe.w, height: pipe.h, rgba, hdr: pipe.float_frames.then_some(hdr.as_slice()), index });
            }
            frame
        })
        .collect();
    (!pending.load(Ordering::Relaxed)).then_some(frames)
}

/// What encoding a batch came to.
enum Encoded {
    Done,
    /// Audio media was not ready: nothing was encoded, run the batch again.
    Pending,
}

/// What one [`Exporter::step`] did.
#[derive(Debug)]
pub enum Step {
    /// A batch was encoded; call again.
    Progress,
    /// Media bytes are still loading: nothing was encoded, call again later.
    Pending,
    /// The file is complete.
    Done(Report),
}

/// One encoded WebM block waiting for its turn in timestamp order ([`Exporter::flush_webm`]).
struct WebmPacket {
    track: usize,
    pts_ns: i64,
    key: bool,
    data: Vec<u8>,
    duration_ns: Option<u64>,
    discard_padding_ns: i64,
}

/// An export of an encoded-video format, advanced one batch at a time.
pub struct Exporter {
    pipe: Arc<Pipeline>,
    settings: ExportSettings,
    f0: i64,
    f1: i64,
    /// Next frame to encode.
    next: i64,
    batch: i64,
    /// Render the next batch while this one is encoded (see the module docs).
    overlap: bool,
    /// Bytes of frames the overlap may keep in flight ([`IN_FLIGHT_BUDGET`]; tests lower it).
    budget: u64,
    /// The batch starting at `next`, already rendered.
    ahead: Option<Ahead>,
    /// Steps that rendered a batch alongside the encoding of the previous one.
    overlapped_steps: u64,
    brand: Brand,
    venc: Box<dyn VideoEncoder>,
    aenc: Option<Box<dyn AudioEncoder>>,
    audio: Option<AudioOut>,
    /// The loudness pass ran (or is not needed).
    measured: bool,
    /// The first pass of a two-pass encode is running.
    first_pass: bool,
    /// For the report: the software encoder ran where a hardware one was asked for ([`software_fallback`]).
    warnings: Vec<String>,
    /// Encoded video packets not written yet (the current [`INTERLEAVE`] group).
    queued: Vec<EncodedPacket>,
    /// Created after the first group was encoded (encoders may finalise their codec config then).
    mux: Option<Mp4Writer<Out>>,
    /// The video track was opened before the encoder knew its codec headers: replace its sample
    /// entry once they exist (the `moov` is written at the end, [`Mp4Writer::set_sample_entry`]).
    mux_entry_pending: bool,
    /// MXF exports write through this instead of `mux`.
    mxf: Option<MxfMux>,
    /// Matroska exports write through this instead of `mux`.
    mkv: Option<MkvMux>,
    /// WebM exports write through this muxer (AV1 video + Opus audio).
    webm: Option<MkvWriter<Out>>,
    /// Video ticks written to the WebM track so far.
    webm_video_ticks: u64,
    /// The Opus encoder of a WebM export, created with its muxer.
    opus_encoder: Option<Box<craft_audio::opus::Encoder>>,
    /// Opus samples encoded so far (for their timestamps).
    opus_sample_pos: u64,
    /// PCM left over from the last batch: less than one Opus frame.
    opus_pcm_leftover: Vec<f32>,
    /// Encoded WebM blocks of this step, written in timestamp order by [`Exporter::flush_webm`].
    webm_queue: Vec<WebmPacket>,
    seq: ItemId,
    project: Arc<Project>,
    vt: usize,
    at: Option<usize>,
    t0: web_time::Instant,
}

/// Whether [`Exporter`] handles a format.
pub fn stepped(format: Format) -> bool {
    matches!(
        format,
        Format::H264
            | Format::Hevc
            | Format::Av1
            | Format::ProRes
            | Format::DnxHr
            | Format::Apv
            | Format::Mjpeg
            | Format::MxfOp1a
            | Format::MxfOpAtom
            | Format::WebmAv1
            | Format::Uncompressed
    )
}

/// The sample description of a timecode track at `rate` (QuickTime File Format `tmcd`: flag 1
/// drop frame, flag 2 wraps at 24 hours), carrying `reel` as its source name. `None` for a rate
/// it can't describe.
/// Whether a QuickTime timecode track can count frames at `rate`: its frames-per-second field is
/// one byte, so rates above 255 fps have none.
pub fn timecode_track_supported(rate: FrameRate) -> bool {
    timecode_config(rate, false, "").is_some()
}

fn timecode_config(rate: FrameRate, drop_frame: bool, reel: &str) -> Option<filmcraft_isobmff::TimecodeConfig> {
    let rate = rate.sane();
    Some(filmcraft_isobmff::TimecodeConfig {
        flags: u32::from(drop_frame) | 2,
        timescale: u32::try_from(rate.num).ok().filter(|n| *n > 0)?,
        frame_duration: u32::try_from(rate.den).ok().filter(|d| *d > 0)?,
        frames_per_second: u8::try_from(rate.timecode_base()).ok()?,
        start_frame: None,
        name: (!reel.is_empty()).then(|| reel.to_string()),
    })
}

/// Whether an export is HDR: an HDR working space, SDR not asked for, and a format whose encoder
/// writes HDR (`hdr_available` says so for H.265 and AV1, which have no built-in encoder).
pub(crate) fn hdr_output(working_hdr: bool, sdr: bool, format: Format, hdr_available: impl Fn(Format) -> bool) -> bool {
    working_hdr
        && !sdr
        && match format {
            Format::H264 | Format::ProRes | Format::DnxHr | Format::Apv => true,
            Format::Hevc | Format::Av1 => hdr_available(format),
            _ => false,
        }
}

fn make_venc(settings: &ExportSettings, w: u32, h: u32, rate: FrameRate) -> Result<(Box<dyn VideoEncoder>, Option<String>)> {
    pick_encoder(&video_factories().read().unwrap_or_else(|e| e.into_inner()).clone(), settings.video_format(), w, h, rate, settings)
}

/// What the report says when FilmCraft's own encoder runs where a hardware one was asked for (H.264
/// with Hardware encoding Auto) or declined the export (`declined`: which one and why). `None` when
/// a hardware encoder runs, or none was asked for.
fn software_fallback(settings: &ExportSettings, venc: &dyn VideoEncoder, declined: Option<String>) -> Option<String> {
    if venc.hardware().is_some() {
        return None;
    }
    let format = settings.video_format();
    match declined {
        Some(why) => Some(format!("hardware encoding declined ({why}); the software {} encoder ran", format.label())),
        None if format == Format::H264 && settings.hardware_encoding == HardwareEncoding::Auto => {
            Some("hardware encoding is Auto, but no hardware H.264 encoder is available here; the software encoder ran".into())
        }
        None => None,
    }
}

/// Pick the encoder for an export: the first registered factory that takes it, and which hardware
/// encoder declined the export before it and why, if one did ([`crate::note_hw_encode_declined_by`]).
///
/// A factory answers in one of three ways: it takes the export (`Some(Ok(..))`), it is not its
/// job (`None`), or it is its job and it failed (`Some(Err(..))`). **A failure must not stop the
/// walk.** For H.264 the software encoder is the documented fallback ("Hardware encoding: Auto …
/// otherwise the software encoder"), and for H.265 there is no software encoder at all, so the
/// next factory may be the only one that can take the export. When no factory takes it, the
/// first failure is what the user is told — the same message as before.
fn pick_encoder(
    factories: &[EncoderFactory],
    format: Format,
    w: u32,
    h: u32,
    rate: FrameRate,
    settings: &ExportSettings,
) -> Result<(Box<dyn VideoEncoder>, Option<String>)> {
    let mut walk = HwEncodeWalk::begin();
    let mut first_failure: Option<ExportError> = None;
    for fac in factories {
        match fac(format, w, h, rate, settings) {
            Some(Ok(enc)) => {
                if enc.hardware().is_some() {
                    // A hardware encoder earlier in the walk declined, but this one took the
                    // export: that was not a request that ended in software.
                    walk.took_hardware();
                    return Ok((enc, None));
                }
                return Ok((enc, walk.finish()));
            }
            Some(Err(e)) if first_failure.is_none() => first_failure = Some(e),
            Some(Err(_)) => {}
            None => {}
        }
    }
    // no hardware encoder took it: the declines are requests that ended without one
    walk.finish();
    Err(first_failure.unwrap_or_else(|| ExportError::Unsupported(format!("{} encoder not available yet", format.label()))))
}

impl Exporter {
    /// Set up an export (encoder, output size, colour signalling); sets `progress.total`.
    pub fn new(project: Arc<Project>, seq: ItemId, settings: &ExportSettings, progress: &Progress) -> Result<Self> {
        timed(Stage::Setup, || Self::set_up(project, seq, settings, progress))
    }

    fn set_up(project: Arc<Project>, seq: ItemId, settings: &ExportSettings, progress: &Progress) -> Result<Self> {
        if !stepped(settings.format) {
            return Err(ExportError::Unsupported(format!("{} is not a stepped export", settings.format.label())));
        }
        settings.validate()?;
        let q = project.sequence(seq).ok_or(ExportError::NoSequence)?;
        // HDR sequences export HDR (H.264 / ProRes / DNxHR / APV, and H.265 where a registered encoder
        // writes Main 10) unless SDR is asked for; elsewhere H.265 is tone-mapped 8-bit SDR
        let pipe = q.settings.color;
        let hdr_out = hdr_output(pipe.working.is_hdr(), settings.sdr, settings.video_format(), crate::hdr_available);
        let mut settings = settings.clone();
        // The WebM audio track is Opus at 48 kHz, mono or stereo: `resolve` derives that rate and
        // layout (downmixing a wider mix to stereo) without the saved settings being rewritten.
        settings.signal = match (hdr_out, pipe.working) {
            (true, filmcraft_color::WorkingSpace::Rec2100Pq) => ColorSignal::PQ,
            (true, _) => ColorSignal::HLG,
            _ => ColorSignal::default(),
        };
        // bake the derived bitrate / keyframe values in for the encoder factories
        let r = settings.resolve(q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.sample_rate);
        settings.bitrate_kbps = r.target_kbps;
        settings.max_bitrate_kbps = Some(r.max_kbps);
        settings.keyframe_distance = Some(r.keyint);
        settings.adaptive_bitrate = None;
        let two_pass = settings.video_format() == Format::H264 && settings.bitrate_mode == BitrateMode::Vbr2Pass;
        settings.h264_pass = if two_pass { H264Pass::First } else { H264Pass::Single };
        let range = export_range(&project, seq, &settings)?;
        let pipe = Arc::new(Pipeline::new(project.clone(), seq, &settings, hdr_out)?);
        let (f0, f1) = frame_span(pipe.rate, range);
        let nframes = (f1 - f0) as u64;
        if !settings.part_of_batch {
            progress.total.store(nframes * if two_pass { 2 } else { 1 }, Ordering::Relaxed);
            progress.set_status(format!("Exporting {} frames ({})", nframes, settings.format.label()));
        }
        let (venc, declined) = make_venc(&settings, pipe.w, pipe.h, pipe.rate)?;
        log::info!("{} export: {} encoder", settings.video_format().label(), venc.hardware().unwrap_or("software"));
        let warnings: Vec<String> = software_fallback(&settings, venc.as_ref(), declined).into_iter().collect();
        for w in &warnings {
            log::warn!("{w}");
        }
        let brand = if settings.format.is_mp4_with(settings.effective_multiplexer()) { Brand::Mp4 } else { Brand::Mov };
        // the sound starts with the first frame's picture, not at a range start inside that frame
        let audio = if settings.has_audio() { Some(AudioOut::new(project.clone(), seq, &settings, sound_span(pipe.rate, range))?) } else { None };
        let aenc: Option<Box<dyn AudioEncoder>> = match (&audio, settings.audio_codec()) {
            (Some(a), AudioCodec::Aac) => {
                let found =
                    audio_factories().read().unwrap_or_else(|e| e.into_inner()).iter().find_map(|f| f(settings.format, a.sr, a.channels as u32, &settings));
                Some(found.ok_or_else(|| ExportError::Unsupported("AAC encoder not available".into()))??)
            }
            (Some(a), AudioCodec::Flac) => Some(Box::new(crate::FlacAudio::new(a.sr, a.channels as u32, &settings)?)),
            _ => None,
        };
        let measured = !settings.effects.loudness.enabled || audio.is_none();
        Ok(Self {
            pipe,
            f0,
            f1,
            next: f0,
            batch: rayon::current_num_threads().clamp(2, 16) as i64,
            overlap: true,
            budget: IN_FLIGHT_BUDGET,
            ahead: None,
            overlapped_steps: 0,
            brand,
            venc,
            aenc,
            audio,
            measured,
            first_pass: two_pass,
            warnings,
            queued: Vec::new(),
            mux: None,
            mux_entry_pending: false,
            mxf: None,
            mkv: None,
            webm: None,
            webm_video_ticks: 0,
            opus_encoder: None,
            opus_sample_pos: 0,
            opus_pcm_leftover: Vec::new(),
            webm_queue: Vec::new(),
            seq,
            project: project.clone(),
            vt: 0,
            at: None,
            t0: web_time::Instant::now(),
            settings,
        })
    }

    /// Frames in the export.
    pub fn frames(&self) -> u64 {
        (self.f1 - self.f0).max(0) as u64
    }

    /// Requested frames per [`Self::step`] (default: one per core), capped by GPU renderer
    /// capacity and the overlap memory budget. 1 keeps web UI frames short.
    pub fn set_batch(&mut self, n: i64) {
        self.batch = n.max(1);
    }

    /// Render the next batch while encoding the current one (the default natively; the web, with
    /// no threads, never does). Off gives the sequential render-then-encode; the file is the same.
    pub fn set_overlap(&mut self, on: bool) {
        self.overlap = on;
        if !on {
            self.ahead = None;
        }
    }

    /// Lower the in-flight byte budget (tests make small frames hit the cap).
    #[cfg(test)]
    pub(crate) fn set_budget(&mut self, bytes: u64) {
        self.budget = bytes;
    }

    /// Whether steps overlap rendering with encoding now: switched on, a pool with more than one
    /// thread, and not on wasm.
    pub fn overlapping(&self) -> bool {
        self.overlap && !cfg!(target_arch = "wasm32") && rayon::current_num_threads() > 1
    }

    /// Steps so far that rendered the next batch alongside the encoding of the current one.
    pub fn overlapped_steps(&self) -> u64 {
        self.overlapped_steps
    }

    /// Frames rendered ahead of the encoder now (memory held by the overlap).
    pub fn frames_ahead(&self) -> usize {
        self.ahead.as_ref().map_or(0, |a| a.frames.len())
    }

    /// Frames in the next batch, bounded before Rayon can steal nested frame tasks.
    fn batch_len(&self) -> i64 {
        let batch = self.pipe.render_batch_limit(self.batch);
        if self.overlapping() {
            overlap_batch(batch, frame_bytes(self.pipe.w, self.pipe.h, self.pipe.float_frames, self.pipe.keeps_rgba_with_floats()), self.budget)
        } else {
            batch
        }
    }

    fn sample_at_frame(&self, f: i64, sr: u32) -> i64 {
        self.pipe.rate.tick_of(f).to_units_floor(sr as i64)
    }

    fn write_audio(&mut self, planar: Option<Vec<Vec<f32>>>) -> Result<()> {
        if let Some(m) = self.mkv.as_mut() {
            let Some(buf) = planar else { return Ok(()) };
            return match self.aenc.as_mut() {
                Some(enc) => {
                    let n = enc.frame_size();
                    let aus: Vec<(Vec<u8>, u32)> = enc.encode(&buf)?.into_iter().map(|au| (au, n)).collect();
                    m.write_encoded_audio(&aus)
                }
                None => m.write_audio(&buf),
            };
        }
        if let Some(m) = self.mxf.as_mut() {
            return match planar {
                Some(buf) => m.write_audio(&buf),
                None => Ok(()),
            };
        }
        if self.webm.is_some() {
            let Some(buf) = planar else { return Ok(()) };
            if buf.is_empty() {
                return Ok(());
            }
            // Opus takes interleaved samples; the mix is planar.
            let ch = self.audio.as_ref().map_or(1, |a| a.channels);
            let frames = buf.iter().map(Vec::len).max().unwrap_or(0);
            let mut interleaved = Vec::with_capacity(frames * ch);
            for i in 0..frames {
                for channel in &buf {
                    interleaved.push(channel.get(i).copied().unwrap_or(0.0));
                }
            }
            self.opus_pcm_leftover.extend_from_slice(&interleaved);
            self.encode_opus_frames()?;
            return Ok(());
        }
        let (Some(at), Some(buf)) = (self.at, planar) else { return Ok(()) };
        let n = buf.first().map_or(0, Vec::len);
        if n == 0 {
            return Ok(());
        }
        let mux = self.mux.as_mut().ok_or_else(|| ExportError::Encode("internal: the container writer was not created".into()))?;
        match self.aenc.as_mut() {
            Some(a) => {
                for au in a.encode(&buf)? {
                    mux.write_sample(at, WriteSample { data: &au, duration: a.frame_size(), composition_offset: 0, is_sync: true })
                        .map_err(|e| ExportError::Io(e.to_string()))?;
                }
            }
            None => {
                // little-endian, like the track's `lpcm` / `sowt` description says
                let mut pcm = Vec::new();
                crate::pcm::encode(crate::pcm::PcmContainer::Wav, &crate::audio_out::interleave(&buf), self.settings.audio.sample_format(), &mut pcm);
                mux.write_sample(at, WriteSample { data: &pcm, duration: n as u32, composition_offset: 0, is_sync: true })
                    .map_err(|e| ExportError::Io(e.to_string()))?;
            }
        }
        Ok(())
    }

    fn write_video(&mut self, packets: Vec<EncodedPacket>) -> Result<()> {
        if let Some(m) = self.mkv.as_mut() {
            return m.write_video(packets);
        }
        if let Some(m) = self.mxf.as_mut() {
            return m.write_video(packets);
        }
        if self.webm.is_some() {
            let scale = u128::from(self.venc.timescale().max(1));
            let ns = |ticks: u64| u128::from(ticks) * 1_000_000_000 / scale;
            for p in packets {
                let end = self.webm_video_ticks.saturating_add(u64::from(p.duration));
                let pts = i64::try_from(ns(self.webm_video_ticks)).map_err(|_| ExportError::Encode("WebM timestamp out of range".into()))?;
                let duration =
                    u64::try_from(ns(end).saturating_sub(ns(self.webm_video_ticks))).map_err(|_| ExportError::Encode("WebM duration out of range".into()))?;
                self.webm_queue.push(WebmPacket { track: 0, pts_ns: pts, key: p.key, data: p.data, duration_ns: Some(duration), discard_padding_ns: 0 });
                self.webm_video_ticks = end;
            }
            return Ok(());
        }
        let mux = self.mux.as_mut().ok_or_else(|| ExportError::Encode("internal: the container writer was not created".into()))?;
        for p in packets {
            mux.write_sample(self.vt, WriteSample { data: &p.data, duration: p.duration, composition_offset: p.composition_offset, is_sync: p.key })
                .map_err(|e| ExportError::Io(e.to_string()))?;
        }
        Ok(())
    }

    /// Start timecode of the first exported frame, at the output rate, and whether the sequence
    /// counts it drop-frame.
    fn start_timecode(&self) -> Result<(i64, bool)> {
        let q = self.project.sequence(self.seq).ok_or(ExportError::NoSequence)?;
        let start = self.pipe.rate.frame_at(q.settings.frame_rate.tick_of(q.start_timecode)).saturating_add(self.f0);
        Ok((start, q.settings.drop_frame))
    }

    /// Create the muxer and its tracks (after the first batch was encoded).
    fn open_mux(&mut self) -> Result<()> {
        if self.settings.effective_multiplexer() == crate::Multiplexer::Mkv {
            // the codec configuration is in the header, which cannot be replaced after the flush
            if !self.venc.sample_entry_ready() {
                return Err(ExportError::Encode(
                    "the video encoder has not produced its codec headers yet, and a Matroska file needs them before its first picture: choose the MP4 multiplexer"
                        .into(),
                ));
            }
            let name = self.project.item(self.seq).map(|i| i.name.clone()).unwrap_or_default();
            let audio_entry = self.aenc.as_ref().map(|a| a.sample_entry());
            let encoded = match (self.aenc.as_deref(), audio_entry.as_ref()) {
                (Some(enc), Some(entry)) => Some(EncodedAudio { entry, frame_size: enc.frame_size(), priming: enc.priming() }),
                _ => None,
            };
            self.mkv = Some(MkvMux::new(
                &self.settings,
                &name,
                self.pipe.w,
                self.pipe.h,
                self.pipe.rate,
                &self.venc.sample_entry(),
                self.audio.as_ref().map(|a| (a.sr, a.channels as u32)),
                encoded,
                self.venc.media_start().unwrap_or(0),
            )?);
            return Ok(());
        }
        if self.settings.format.is_mxf() {
            let name = self.project.item(self.seq).map(|i| i.name.clone()).unwrap_or_default();
            self.mxf = Some(MxfMux::new(MxfSetup {
                settings: &self.settings,
                name,
                width: self.pipe.w,
                height: self.pipe.h,
                rate: self.pipe.rate,
                audio: self.audio.as_ref().map(|a| (a.sr, a.channels)),
                timecode: self.start_timecode()?,
            })?);
            return Ok(());
        }
        if self.settings.format == Format::WebmAv1 {
            // WebM: AV1 video and (when the export has audio) Opus, through the Matroska muxer.
            let file = Out::create(&self.settings)?;
            let mut tracks = Vec::with_capacity(2);
            let mut video = TrackSpec::new(TrackKind::Video, "V_AV1");
            video.codec_private = self.venc.codec_private().unwrap_or_default();
            video.video_size = Some((self.pipe.w, self.pipe.h));
            video.default_duration_ns = Some(frame_duration_ns(self.pipe.rate));
            tracks.push(video);
            if let Some(a) = &self.audio {
                let bitrate_bps = self.settings.audio.bitrate_kbps.clamp(6, 510) * 1000;
                let enc = craft_audio::opus::Encoder::new(a.channels as u8, bitrate_bps).map_err(|e| ExportError::Encode(format!("opus init: {e}")))?;
                let mut track = TrackSpec::new(TrackKind::Audio, "A_OPUS");
                track.codec_private = enc.opus_head();
                track.default_duration_ns = Some(20_000_000);
                track.audio = Some((f64::from(OPUS_RATE), a.channels as u64, None));
                track.codec_delay_ns = u64::from(enc.pre_skip()) * 1_000_000_000 / u64::from(OPUS_RATE);
                track.seek_pre_roll_ns = 80_000_000;
                self.opus_encoder = Some(Box::new(enc));
                tracks.push(track);
            }
            let opts = MuxOptions {
                doc_type: "webm".to_string(),
                timestamp_scale: 1_000_000,
                cluster_duration_ns: 2_000_000_000,
                lacing: LacingMode::None,
                max_lace_frames: 1,
                title: None,
                writing_app: "FilmCraft".to_string(),
            };
            self.webm = Some(MkvWriter::new(file, tracks, opts).map_err(|e| ExportError::Encode(format!("webm header: {e}")))?);
            return Ok(());
        }
        if !self.venc.sample_entry_ready() {
            // A hardware encoder may hold its first packet until it is flushed: the track is
            // opened with what is known now, and its sample entry is replaced after the flush.
            self.mux_entry_pending = true;
        }
        let file = Out::create(&self.settings)?;
        let mut opts = WriterOptions::new(self.brand);
        opts.metadata = self.settings.metadata.udta();
        let mut mux = Mp4Writer::new(file, opts).map_err(|e| ExportError::Io(e.to_string()))?;
        let mut vcfg = TrackConfig::new(self.venc.sample_entry(), self.venc.timescale());
        vcfg.media_start = self.venc.media_start();
        self.vt = mux.add_track(vcfg).map_err(|e| ExportError::Io(e.to_string()))?;
        if self.settings.timecode_track {
            let (start, drop) = self.start_timecode()?;
            let rate = self.pipe.rate;
            let tc = timecode_config(rate, drop && rate.supports_drop_frame(), &self.settings.reel_name)
                .ok_or_else(|| ExportError::Unsupported(format!("a timecode track can't describe {}/{} fps", rate.num, rate.den)))?;
            let start = u32::try_from(start).map_err(|_| ExportError::Unsupported(format!("start timecode frame {start} doesn't fit a timecode track")))?;
            mux.add_timecode_track(self.vt, tc, start).map_err(|e| ExportError::Io(e.to_string()))?;
        }
        self.at = match (&self.audio, &self.aenc) {
            (None, _) => None,
            (Some(a), Some(enc)) => {
                let mut c = TrackConfig::new(enc.sample_entry(), a.sr);
                c.media_start = Some(enc.priming() as i64);
                Some(mux.add_track(c).map_err(|e| ExportError::Io(e.to_string()))?)
            }
            (Some(a), None) => {
                let f = self.settings.audio.sample_format();
                let pcm = PcmConfig {
                    bits: f.bits() as _,
                    float: f.is_float(),
                    big_endian: false,
                    signed: true,
                    channels: a.channels as _,
                    sample_rate: a.sr as f64,
                };
                Some(mux.add_track(TrackConfig::new(SampleEntry::pcm(pcm), a.sr)).map_err(|e| ExportError::Io(e.to_string()))?)
            }
        };
        self.mux = Some(mux);
        Ok(())
    }

    /// Render, encode and mux the next batch (or finish the file).
    pub fn step(&mut self, sources: &dyn SourceProvider, progress: &Progress) -> Result<Step> {
        if progress.cancel.load(Ordering::Relaxed) {
            self.ahead = None;
            return Err(ExportError::Cancelled);
        }
        let _ = filmcraft_media::pending::take();
        if !self.measured {
            if !self.settings.part_of_batch {
                progress.set_status("Measuring loudness");
            }
            let a = self.audio.as_mut().ok_or_else(|| ExportError::Encode("internal: the audio pipeline was not created".into()))?;
            let settings = &self.settings;
            timed(Stage::Loudness, || a.measure(settings, sources, &|| progress.cancel.load(Ordering::Relaxed)))?;
            if filmcraft_media::pending::take() {
                return Ok(Step::Pending);
            }
            *progress.loudness.lock().unwrap_or_else(|e| e.into_inner()) = a.loudness;
            self.measured = true;
            if !self.settings.part_of_batch {
                progress.set_status(format!("Exporting {} frames ({})", self.frames(), self.settings.format.label()));
            }
            return Ok(Step::Progress);
        }
        if self.next < self.f1 {
            return self.step_batch(sources, progress);
        }
        self.ahead = None;
        if self.first_pass {
            // end of the analysis pass: encode for real with its statistics
            let _ = self.venc.flush()?;
            let stats = self.venc.pass_stats().ok_or_else(|| ExportError::Encode("two-pass statistics missing".into()))?;
            self.settings.h264_pass = H264Pass::Second(stats);
            // the same request as the analysis pass's: a hardware encoder declines it again, already reported
            self.venc = make_venc(&self.settings, self.pipe.w, self.pipe.h, self.pipe.rate)?.0;

            self.first_pass = false;
            self.next = self.f0;
            return Ok(Step::Progress);
        }
        let finishing = web_time::Instant::now();
        let mixed = self.audio.as_mut().and_then(|a| a.rest(sources));
        if filmcraft_media::pending::take() {
            return Ok(Step::Pending);
        }
        let unopened = self.mux.is_none() && self.mxf.is_none() && self.mkv.is_none() && self.webm.is_none();
        // An encoder that has no codec headers yet is flushed before the container is created: a
        // short export then opens with the real sample entry, and a failed flush writes no file.
        let flush_first = unopened && !self.venc.sample_entry_ready();
        let mut tail = std::mem::take(&mut self.queued);
        if flush_first {
            tail.extend(self.venc.flush()?);
        }
        if unopened {
            self.open_mux()?;
        }
        if !flush_first {
            tail.extend(self.venc.flush()?);
        }
        if self.mux_entry_pending {
            // The encoder has its codec headers now (a QSV one errors in flush when it never
            // had any): the track opened before them gets the real sample entry.
            let entry = self.venc.sample_entry();
            if let Some(mux) = self.mux.as_mut() {
                mux.set_sample_entry(self.vt, entry).map_err(|e| ExportError::Io(e.to_string()))?;
            }
            self.mux_entry_pending = false;
        }
        self.write_video(tail)?;
        self.write_audio(mixed)?;
        if self.webm.is_some() {
            self.finish_webm_audio()?;
            self.flush_webm()?;
        }
        if let Some(m) = self.mkv.as_mut()
            && let Some(a) = self.aenc.as_mut()
        {
            let aus = a.flush_timed()?;
            m.write_encoded_audio(&aus)?;
        }
        if let (Some(at), Some(a)) = (self.at, self.aenc.as_mut()) {
            let mux = self.mux.as_mut().ok_or_else(|| ExportError::Encode("internal: the container writer was not created".into()))?;
            for (au, duration) in a.flush_timed()? {
                mux.write_sample(at, WriteSample { data: &au, duration, composition_offset: 0, is_sync: true }).map_err(|e| ExportError::Io(e.to_string()))?;
            }
            if let Some(entry) = a.final_sample_entry() {
                mux.set_sample_entry(at, entry).map_err(|e| ExportError::Io(e.to_string()))?;
            }
        }
        let (bytes, extra_files) = match self.mkv.take() {
            Some(m) => m.finish(&self.settings)?,
            None if self.webm.is_some() => {
                let m = self.webm.take().ok_or_else(|| ExportError::Encode("internal: the container writer was not created".into()))?;
                let out = m.finish().map_err(|e| ExportError::Io(e.to_string()))?;
                (out.finish(&self.settings)?, Vec::new())
            }
            None => match self.mxf.take() {
                Some(m) => m.finish(&self.settings)?,
                None => {
                    let mux = self.mux.take().ok_or_else(|| ExportError::Encode("internal: the container writer was not created".into()))?;
                    // Upload services and progressive players need the MP4 metadata before media.
                    // The muxer relocates data in bounded chunks and adjusts every sample offset.
                    let w = if self.brand == Brand::Mp4 { mux.finish_faststart() } else { mux.finish() }.map_err(|e| ExportError::Io(e.to_string()))?;
                    (w.finish(&self.settings)?, Vec::new())
                }
            },
        };
        note_stage(Stage::Finish, finishing.elapsed());
        let secs = self.t0.elapsed().as_secs_f64();
        let nframes = self.frames();
        if !self.settings.part_of_batch {
            progress.finished.store(true, Ordering::Relaxed);
            // The status says which encoder wrote the file: a hardware encoder that declined leaves the
            // software encoder to write it, and the reason belongs in the line the user reads.
            let encoder = format!("{} {}", self.venc.hardware().unwrap_or("software"), self.settings.video_format().label());
            progress.set_status(match self.warnings.first() {
                Some(why) => format!("Done in {secs:.1}s ({encoder} - {why})"),
                None => format!("Done in {secs:.1}s ({encoder})"),
            });
        }
        Ok(Step::Done(Report {
            path: self.settings.path.clone(),
            frames: nframes,
            seconds: secs,
            bytes,
            render_fps: nframes as f64 / secs.max(1e-6),
            extra_files,
            encoder: Some(self.venc.hardware().unwrap_or("software").to_string()),
            encoder_id: self.venc.id().to_string(),
            warnings: std::mem::take(&mut self.warnings),
        }))
    }

    /// Encode (and mux) the batch starting at `self.next`, rendering the one after it meanwhile.
    fn step_batch(&mut self, sources: &dyn SourceProvider, progress: &Progress) -> Result<Step> {
        let prepare = self.venc.prepare_ahead();
        let accepts_gpu = self.venc.accepts_gpu_rgba8();
        let f0 = self.f0;
        let (f, frames) = match self.ahead.take() {
            Some(a) if a.first == self.next => (a.first, a.frames),
            _ => {
                let (f, end) = (self.next, self.next.saturating_add(self.batch_len()).min(self.f1));
                let pipe = &self.pipe;
                match timed(Stage::Render, || render_batch(pipe, f, end, sources, prepare.as_ref(), f0, accepts_gpu)) {
                    Some(frames) => (f, frames),
                    None => return Ok(Step::Pending),
                }
            }
        };
        let end = f.saturating_add(i64::try_from(frames.len()).unwrap_or(0));
        if end <= f {
            return Err(ExportError::Encode("internal: an empty batch was rendered".into()));
        }
        // the batch after this one, when the pool can render it while this one is encoded
        let plan =
            (end < self.f1 && self.overlapping() && !progress.cancel.load(Ordering::Relaxed)).then(|| (end, end.saturating_add(self.batch_len()).min(self.f1)));
        let Some((a, b)) = plan else {
            return match self.encode_batch(f, frames, sources)? {
                Encoded::Pending => Ok(Step::Pending),
                Encoded::Done => {
                    progress.done.fetch_add((end - f) as u64, Ordering::Relaxed);
                    self.next = end;
                    Ok(Step::Progress)
                }
            };
        };
        let pipe = self.pipe.clone();
        let mut slot: Option<std::thread::Result<Option<Vec<Frame>>>> = None;
        let mut encode_done: Option<web_time::Instant> = None;
        let encoded = rayon::in_place_scope(|s| {
            s.spawn(|_| {
                slot = Some(catch_unwind(AssertUnwindSafe(|| timed(Stage::Render, || render_batch(&pipe, a, b, sources, prepare.as_ref(), f0, accepts_gpu)))));
            });
            let r = self.encode_batch(f, frames, sources);
            encode_done = Some(web_time::Instant::now());
            r
        });
        // the scope returned only now: what is left since the encoding ended is waiting for the render
        if let Some(t) = encode_done {
            note_stage(Stage::Wait, t.elapsed());
        }
        match encoded? {
            Encoded::Pending => Ok(Step::Pending),
            Encoded::Done => {
                self.overlapped_steps += 1;
                progress.done.fetch_add((end - f) as u64, Ordering::Relaxed);
                self.next = end;
                match slot {
                    Some(Ok(Some(frames))) => self.ahead = Some(Ahead { first: a, frames }),
                    // a source was not ready: the next step renders this batch again
                    Some(Ok(None)) | None => {}
                    Some(Err(_)) => return Err(ExportError::Encode("internal error while rendering a frame (the panic was logged by the panic hook)".into())),
                }
                Ok(Step::Progress)
            }
        }
    }

    /// Encode the rendered frames `f..` (the analysis pass of a two-pass export only encodes), mux
    /// them with their audio, and drop each frame as soon as it is encoded.
    fn encode_batch(&mut self, f: i64, frames: Vec<Frame>, sources: &dyn SourceProvider) -> Result<Encoded> {
        if self.first_pass {
            for (k, frame) in frames.into_iter().enumerate() {
                timed(Stage::Encode, || self.encode(frame, f + k as i64, sources))?;
            }
            return Ok(Encoded::Done);
        }
        let end = f.saturating_add(i64::try_from(frames.len()).unwrap_or(0));
        // the audio of every interleave group that ends in this batch, mixed before encoding so a
        // pending source stops the step before any frame of the batch is encoded (the audio position has
        // already moved though: known web issue, see the module docs)
        let cuts: Vec<i64> = (f + 1..=end).filter(|&g| (g - self.f0) % INTERLEAVE == 0).collect();
        let mut mixed = Vec::with_capacity(cuts.len());
        if let Some(sr) = self.audio.as_ref().map(|a| a.sr) {
            let t = web_time::Instant::now();
            for &g in &cuts {
                let until = self.sample_at_frame(g, sr);
                mixed.push(self.audio.as_mut().and_then(|a| a.pull(until, sources)));
            }
            note_stage(Stage::Audio, t.elapsed());
        }
        // taken right here, on the thread that pulled, before other work can touch the flag
        if filmcraft_media::pending::take() {
            return Ok(Encoded::Pending);
        }
        let mut mixed = mixed.into_iter();
        for (k, frame) in frames.into_iter().enumerate() {
            let fi = f + k as i64;
            let packets = timed(Stage::Encode, || self.encode(frame, fi, sources))?;
            self.queued.extend(packets);
            if cuts.contains(&(fi + 1)) {
                timed(Stage::Mux, || -> Result<()> {
                    if self.mux.is_none() && self.mxf.is_none() && self.mkv.is_none() && self.webm.is_none() {
                        self.open_mux()?;
                    }
                    let packets = std::mem::take(&mut self.queued);
                    self.write_video(packets)
                })?;
                let pcm = mixed.next().flatten();
                timed(Stage::Audio, || self.write_audio(pcm))?;
            }
        }
        self.flush_webm()?;
        Ok(Encoded::Done)
    }

    fn encode(&mut self, frame: Frame, f: i64, sources: &dyn SourceProvider) -> Result<Vec<EncodedPacket>> {
        let index = (f - self.f0) as u64;
        let (rgba, hdr) = match frame {
            Frame::Pixels(rgba, hdr) => (rgba, hdr),
            Frame::Resident(frame) => {
                if let Some(result) = self.venc.encode_gpu_rgba8(frame.encoder_input(), index) {
                    let packets = result?;
                    note_hw_resident_frame();
                    crate::note_gpu_frame();
                    return Ok(packets);
                }
                let expected = frame_bytes(self.pipe.w, self.pipe.h, false, false);
                if let Some(rgba) = frame.read_rgba8().filter(|rgba| rgba.len() as u64 == expected) {
                    crate::note_gpu_frame();
                    (rgba, Vec::new())
                } else {
                    // A device failure can prevent readback too. The usual pipeline can still
                    // render the picture on the CPU. Don't encode a pending source as a blank.
                    let pixels = self.pipe.cpu_frame(f, sources);
                    if filmcraft_media::pending::take() {
                        return Err(ExportError::Encode("source not ready after GPU readback failed".into()));
                    }
                    pixels
                }
            }
        };
        self.venc.encode(&EncoderFrame { width: self.pipe.w, height: self.pipe.h, rgba: &rgba, hdr: self.pipe.float_frames.then_some(hdr.as_slice()), index })
    }

    /// Encode whole Opus frames from the leftover PCM into the WebM audio track.
    fn encode_opus_frames(&mut self) -> Result<()> {
        if self.webm.is_none() {
            return Ok(());
        }
        let ch = self.audio.as_ref().map_or(1, |a| a.channels);
        let frame_floats = OPUS_FRAME_SAMPLES * ch;
        let enc = self.opus_encoder.as_mut().ok_or_else(|| ExportError::Encode("internal: the Opus encoder was not created".into()))?;
        // The muxer adds the track's CodecDelay to every stored timestamp: with the delay taken off
        // here the first packet lands at 0, and a player adds it back for presentation.
        let delay_ns = i64::from(enc.pre_skip()) * 1_000_000_000 / i64::from(OPUS_RATE);
        while self.opus_pcm_leftover.len() >= frame_floats {
            let packet = enc.encode_float(&self.opus_pcm_leftover[..frame_floats]).map_err(|e| ExportError::Encode(format!("opus encode: {e}")))?;
            let pts_ns = i64::try_from(u128::from(self.opus_sample_pos) * 1_000_000_000 / u128::from(OPUS_RATE)).unwrap_or(i64::MAX).saturating_sub(delay_ns);
            self.webm_queue.push(WebmPacket { track: 1, pts_ns, key: true, data: packet, duration_ns: Some(20_000_000), discard_padding_ns: 0 });
            self.opus_pcm_leftover.drain(..frame_floats);
            self.opus_sample_pos += OPUS_FRAME_SAMPLES as u64;
        }
        Ok(())
    }

    /// Write this step's WebM blocks in timestamp order: video and audio are encoded in separate
    /// passes, and a block written after a later one would start a cluster backwards in time.
    fn flush_webm(&mut self) -> Result<()> {
        let Some(m) = self.webm.as_mut() else { return Ok(()) };
        let delay_ns = self.opus_encoder.as_ref().map_or(0, |e| (u64::from(e.pre_skip()) * 1_000_000_000 / u64::from(OPUS_RATE)) as i64);
        self.webm_queue.sort_by_key(|p| if p.track == 1 { p.pts_ns.saturating_add(delay_ns) } else { p.pts_ns });
        for p in self.webm_queue.drain(..) {
            if p.discard_padding_ns != 0 {
                m.write_frame_with_discard_padding(p.track, p.pts_ns, p.key, &p.data, p.duration_ns, p.discard_padding_ns)
                    .map_err(|e| ExportError::Io(e.to_string()))?;
            } else {
                m.write_frame(p.track, p.pts_ns, p.key, &p.data, p.duration_ns).map_err(|e| ExportError::Io(e.to_string()))?;
            }
        }
        Ok(())
    }

    /// Push the encoder's lookahead out at the end of a WebM export: the last source samples are
    /// still inside it, so add `pre_skip` silence and encode every remaining frame.
    fn finish_webm_audio(&mut self) -> Result<()> {
        if self.opus_encoder.is_none() {
            return Ok(());
        }
        if self.opus_sample_pos == 0 && self.opus_pcm_leftover.is_empty() {
            // No audio was written at all (an empty range): there is no tail to push out.
            return Ok(());
        }
        let ch = self.audio.as_ref().map_or(1, |a| a.channels);
        let pre_skip = match self.opus_encoder.as_ref() {
            Some(enc) => usize::from(enc.pre_skip()) * ch,
            None => 0,
        };
        self.opus_pcm_leftover.resize(self.opus_pcm_leftover.len() + pre_skip, 0.0);
        self.encode_opus_frames()?;
        if !self.opus_pcm_leftover.is_empty() {
            // The last frame is padded with silence: its block duration says how much of it is
            // real audio, and its DiscardPadding carries the rest, so a player stops at the
            // last source sample instead of emitting the padding.
            let real = self.opus_pcm_leftover.len() / ch;
            self.opus_pcm_leftover.resize(OPUS_FRAME_SAMPLES * ch, 0.0);
            self.encode_opus_frames()?;
            if let Some(last) = self.webm_queue.last_mut() {
                last.duration_ns = Some(real as u64 * 1_000_000_000 / u64::from(OPUS_RATE));
                last.discard_padding_ns = (OPUS_FRAME_SAMPLES - real) as i64 * 1_000_000_000 / i64::from(OPUS_RATE);
            }
        }
        Ok(())
    }
}

/// Nanoseconds per frame of `rate`.
fn frame_duration_ns(rate: FrameRate) -> u64 {
    let num = rate.num.max(1) as u64;
    let den = rate.den.max(1) as u64;
    (1_000_000_000u128 * u128::from(den) / u128::from(num)) as u64
}

#[cfg(test)]
pub(crate) use tests::{a_frame_the_renderer_already_drew_on_the_cpu_is_not_rendered_again, a_resident_picture_reads_back_only_when_the_encoder_declines_it};

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn a_resident_picture_reads_back_only_when_the_encoder_declines_it() {
        use std::sync::atomic::AtomicUsize;

        use filmcraft_time::Tick;

        struct Picture {
            pixels: Option<Vec<u8>>,
            readbacks: Arc<AtomicUsize>,
        }

        impl crate::GpuRgba8Frame for Picture {
            fn dimensions(&self) -> (u32, u32) {
                (320, 180)
            }
            fn encoder_input(&self) -> &dyn std::any::Any {
                &self.pixels
            }
            fn read_rgba8(&self) -> Option<Vec<u8>> {
                self.readbacks.fetch_add(1, Ordering::Relaxed);
                self.pixels.clone()
            }
        }

        struct Encoder(Option<bool>, Vec<u8>);

        impl VideoEncoder for Encoder {
            fn sample_entry(&self) -> SampleEntry {
                Dummy(None).sample_entry()
            }
            fn timescale(&self) -> u32 {
                24
            }
            fn encode(&mut self, frame: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
                assert_eq!((frame.width, frame.height, frame.index), (320, 180, 3));
                assert_eq!(frame.rgba, self.1);
                Ok(Vec::new())
            }
            fn encode_gpu_rgba8(&mut self, frame: &dyn std::any::Any, index: u64) -> Option<Result<Vec<EncodedPacket>>> {
                assert_eq!(index, 3);
                assert!(frame.is::<Option<Vec<u8>>>());
                self.0.map(|success| if success { Ok(Vec::new()) } else { Err(ExportError::Encode("driver submit failed".into())) })
            }
            fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
                Ok(Vec::new())
            }
        }

        let (project, seq, sources) = crate::tests::project();
        let settings = ExportSettings { format: Format::H264, include_audio: false, gpu_rendering: crate::GpuRendering::Off, ..Default::default() };
        let mut job = Exporter::new(project, seq, &settings, &Progress::default()).unwrap();
        let readbacks = Arc::new(AtomicUsize::new(0));
        let rgba = [19, 53, 221, 255].repeat(320 * 180);
        for (decision, expected_readbacks) in [(Some(true), 0), (Some(false), 0), (None, 1)] {
            job.venc = Box::new(Encoder(decision, rgba.clone()));
            let frame = Frame::Resident(Box::new(Picture { pixels: Some(rgba.clone()), readbacks: readbacks.clone() }));
            let result = job.encode(frame, job.f0 + 3, &sources);
            assert_eq!(result.is_err(), decision == Some(false));
            assert_eq!(readbacks.load(Ordering::Relaxed), expected_readbacks);
        }

        struct WrongPicture;
        impl crate::FrameRenderer for WrongPicture {
            fn caps(&self) -> filmcraft_render::plan::DeviceCaps {
                filmcraft_render::plan::DeviceCaps::ALL
            }

            fn render(
                &mut self,
                _: &Project,
                _: ItemId,
                _: Tick,
                _: filmcraft_render::RenderOptions,
                _: &dyn SourceProvider,
            ) -> Option<filmcraft_render::Image> {
                Some(filmcraft_render::Image { w: 320, h: 180, px: [1.0, 0.0, 1.0, 1.0].repeat(320 * 180) })
            }
        }
        let expected = job.pipe.frame(job.f0 + 3, &sources).0;
        crate::reset_frame_renderers_for_tests();
        crate::register_frame_renderer(|| Some(Box::new(WrongPicture)));
        let settings = ExportSettings { gpu_rendering: crate::GpuRendering::Auto, ..settings };
        let mut job = Exporter::new(job.pipe.project.clone(), seq, &settings, &Progress::default()).unwrap();
        assert_ne!(job.pipe.frame(job.f0 + 3, &sources).0, expected, "the mock GPU renderer is active");
        job.venc = Box::new(Encoder(None, expected));
        let frame = Frame::Resident(Box::new(Picture { pixels: None, readbacks: readbacks.clone() }));
        job.encode(frame, job.f0 + 3, &sources).unwrap();
        assert_eq!(readbacks.load(Ordering::Relaxed), 2);
    }

    /// A renderer whose plan fell back to one CPU image hands that picture over with its decline,
    /// and the export uses it: the frame is drawn once, not again by the host path.
    pub(crate) fn a_frame_the_renderer_already_drew_on_the_cpu_is_not_rendered_again() {
        use std::sync::atomic::AtomicUsize;

        use filmcraft_time::Tick;

        static HANDED_OVER: AtomicUsize = AtomicUsize::new(0);
        static DRAWN_AGAIN: AtomicUsize = AtomicUsize::new(0);
        const PIXEL: [u8; 4] = [19, 53, 221, 255];

        struct PlansOneImage;
        impl crate::FrameRenderer for PlansOneImage {
            fn caps(&self) -> filmcraft_render::plan::DeviceCaps {
                filmcraft_render::plan::DeviceCaps::ALL
            }

            fn render(
                &mut self,
                _: &Project,
                _: ItemId,
                _: Tick,
                _: filmcraft_render::RenderOptions,
                _: &dyn SourceProvider,
            ) -> Option<filmcraft_render::Image> {
                DRAWN_AGAIN.fetch_add(1, Ordering::Relaxed);
                None
            }

            fn render_rgba8(
                &mut self,
                _: &Project,
                _: ItemId,
                _: Tick,
                _: filmcraft_render::RenderOptions,
                _: &dyn SourceProvider,
            ) -> Option<(usize, usize, Vec<u8>)> {
                DRAWN_AGAIN.fetch_add(1, Ordering::Relaxed);
                None
            }

            fn render_gpu_rgba8(
                &mut self,
                _: &Project,
                _: ItemId,
                _: Tick,
                _: filmcraft_render::RenderOptions,
                _: &dyn SourceProvider,
            ) -> Option<crate::GpuRgba8Render> {
                HANDED_OVER.fetch_add(1, Ordering::Relaxed);
                Some(crate::GpuRgba8Render::Host(320, 180, PIXEL.repeat(320 * 180)))
            }
        }

        let (project, seq, sources) = crate::tests::project();
        crate::reset_frame_renderers_for_tests();
        crate::register_frame_renderer(|| Some(Box::new(PlansOneImage)));
        let settings = ExportSettings { format: Format::H264, include_audio: false, gpu_rendering: crate::GpuRendering::Auto, ..Default::default() };
        let job = Exporter::new(project, seq, &settings, &Progress::default()).unwrap();
        match job.pipe.frame_for_encoder(job.f0 + 3, &sources, true) {
            Frame::Pixels(rgba, hdr) => {
                assert_eq!(rgba, PIXEL.repeat(320 * 180), "the renderer's picture is the one encoded");
                assert!(hdr.is_empty());
            }
            Frame::Resident(_) => panic!("a CPU picture is not resident"),
        }
        assert_eq!(HANDED_OVER.load(Ordering::Relaxed), 1);
        assert_eq!(DRAWN_AGAIN.load(Ordering::Relaxed), 0, "the host path must not render the frame again");
    }

    const MIB: u64 = 1 << 20;

    /// A factory that answers as it is told, so the walk can be exercised without a driver.
    fn factory(answer: fn(Format, u32, u32, FrameRate, &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>>) -> EncoderFactory {
        answer
    }

    fn never(_: Format, _: u32, _: u32, _: FrameRate, _: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
        None
    }

    fn fails(_: Format, _: u32, _: u32, _: FrameRate, _: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
        Some(Err(ExportError::Unsupported("the driver said no".into())))
    }

    fn fails_other(_: Format, _: u32, _: u32, _: FrameRate, _: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
        Some(Err(ExportError::Unsupported("the other driver said no".into())))
    }

    fn takes(_: Format, _: u32, _: u32, _: FrameRate, _: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
        Some(Ok(Box::new(Dummy(None))))
    }

    fn takes_in_hardware(_: Format, _: u32, _: u32, _: FrameRate, _: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
        Some(Ok(Box::new(Dummy(Some("NVENC")))))
    }

    /// A hardware encoder that does not take the export, as NVENC declines a two-pass one.
    fn declines(_: Format, _: u32, _: u32, _: FrameRate, _: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
        crate::note_hw_encode_declined_by("NVENC", "two-pass VBR");
        None
    }

    /// A decline with a reason different from `declines`' own, so a nested-walk test using it
    /// can tell the inner walk's reason from the outer one's.
    fn declines_inner(_: Format, _: u32, _: u32, _: FrameRate, _: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
        crate::note_hw_encode_declined_by("Intel Quick Sync", "inner reason");
        None
    }

    /// A factory that declines in the enclosing walk, then runs a walk of its own (as a factory
    /// making another export request would), and still does not take the export. The inner
    /// walk declines for its own distinct reason, so the test below fails if the enclosing
    /// walk's reason is not restored when the inner walk ends.
    fn nested_walk(_: Format, _: u32, _: u32, _: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
        crate::note_hw_encode_declined_by("NVENC", "two-pass VBR");
        let _ = pick_encoder(&[factory(declines_inner), factory(takes)], Format::H264, 64, 64, FrameRate::FPS_24, s);
        None
    }

    /// `hw_encode_stats` counts in process-wide atomics: the tests that read it take turns.
    static DECLINE_COUNT: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn count_declines_alone() -> std::sync::MutexGuard<'static, ()> {
        DECLINE_COUNT.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// An encoder that writes nothing; the walk only needs something that can be handed back. It
    /// says it is the hardware encoder it names, if any.
    struct Dummy(Option<&'static str>);

    impl VideoEncoder for Dummy {
        fn sample_entry(&self) -> SampleEntry {
            SampleEntry::avc(filmcraft_isobmff::AvcConfig::default(), 0, 0)
        }
        fn timescale(&self) -> u32 {
            1
        }
        fn encode(&mut self, _frame: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
            Ok(Vec::new())
        }
        fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
            Ok(Vec::new())
        }
        fn hardware(&self) -> Option<&'static str> {
            self.0
        }
    }

    /// The encoder a walk took, and the decline it reported.
    fn taken(r: Result<(Box<dyn VideoEncoder>, Option<String>)>) -> (Box<dyn VideoEncoder>, Option<String>) {
        match r {
            Ok(t) => t,
            Err(e) => panic!("the walk took no encoder: {e}"),
        }
    }

    /// The error of a walk that took no encoder. `Box<dyn VideoEncoder>` is not `Debug`, so this
    /// is not `expect_err`.
    fn error_of(r: Result<(Box<dyn VideoEncoder>, Option<String>)>) -> ExportError {
        match r {
            Ok(_) => panic!("the walk took an encoder"),
            Err(e) => e,
        }
    }

    /// A factory that *fails* must not stop the walk: the next factory may be the one that can
    /// take the export. For H.264 that is FilmCraft's own encoder, and for H.265 it is a second
    /// hardware encoder, because there is no software H.265 encoder at all.
    #[test]
    fn a_failing_factory_does_not_stop_the_walk() {
        let s = ExportSettings { format: Format::Hevc, ..Default::default() };
        // the failing factory is asked first, the one that takes it second
        let taken = pick_encoder(&[factory(fails), factory(takes)], Format::Hevc, 64, 64, FrameRate::FPS_24, &s);
        assert!(taken.is_ok(), "the second factory takes it");
    }

    /// Nothing took the export: the first failure is what the user is told, and a factory that
    /// merely declined is not a failure.
    #[test]
    fn the_first_failure_is_reported_when_nothing_takes_the_export() {
        let s = ExportSettings { format: Format::Hevc, ..Default::default() };
        let e = error_of(pick_encoder(&[factory(fails), factory(fails_other)], Format::Hevc, 64, 64, FrameRate::FPS_24, &s));
        assert!(e.to_string().contains("the driver said no"), "{e}");
        assert!(!e.to_string().contains("the other driver said no"), "the first failure is the one reported: {e}");
        // a factory that declined is not a failure: the message is the "not available" one
        let e = error_of(pick_encoder(&[factory(never), factory(never)], Format::Hevc, 64, 64, FrameRate::FPS_24, &s));
        assert!(e.to_string().contains("encoder not available yet"), "{e}");
    }

    /// NVENC declined a two-pass H.264 export with Hardware encoding Auto and the software encoder
    /// took it: the export said nothing, so its file read as NVENC's. Now the walk hands back the
    /// reason, once, and the report says the software encoder ran and why.
    #[test]
    fn a_hardware_encoder_that_declines_is_reported_with_its_reason() {
        let _guard = count_declines_alone();
        let auto = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
        let (venc, declined) = taken(pick_encoder(&[factory(declines), factory(takes)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        assert_eq!(venc.hardware(), None, "the software encoder took it");
        assert_eq!(declined.as_deref(), Some("NVENC: two-pass VBR"));
        let warning = software_fallback(&auto, venc.as_ref(), declined);
        assert_eq!(warning.as_deref(), Some("hardware encoding declined (NVENC: two-pass VBR); the software H.264 encoder ran"));
        // the reason belonged to that walk: the next one starts without it
        let (venc, declined) = taken(pick_encoder(&[factory(takes)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        assert_eq!(declined, None);
        // and with no hardware encoder at all (no driver), Auto still says the software encoder ran
        let warning = software_fallback(&auto, venc.as_ref(), declined);
        assert_eq!(warning.as_deref(), Some("hardware encoding is Auto, but no hardware H.264 encoder is available here; the software encoder ran"));
    }

    /// A hardware encoder that runs, or an export that asked for none, has nothing to warn about.
    #[test]
    fn no_warning_when_hardware_runs_or_was_not_asked_for() {
        let auto = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
        let (venc, declined) = taken(pick_encoder(&[factory(takes_in_hardware), factory(takes)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        assert_eq!(venc.hardware(), Some("NVENC"));
        assert_eq!(software_fallback(&auto, venc.as_ref(), declined), None);
        // Hardware encoding Off (the default), or Auto on a format no hardware encoder takes
        let (venc, _) = taken(pick_encoder(&[factory(takes)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        let off = ExportSettings { format: Format::H264, ..Default::default() };
        let prores = ExportSettings { format: Format::ProRes, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
        assert_eq!(software_fallback(&off, venc.as_ref(), None), None);
        assert_eq!(software_fallback(&prores, venc.as_ref(), None), None);
    }

    /// Registration prepends, so the AMF/NVENC order puts QSV last: an H.264 export QSV encodes
    /// may first see NVENC decline. That is not a request that ended in software, and counting it
    /// made the hardware stats say an export fell back when it did not. A decline the software
    /// encoder then takes *is* counted.
    #[test]
    fn a_decline_is_counted_only_when_no_hardware_encoder_takes_the_export() {
        let _guard = count_declines_alone();
        let auto = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
        let before = crate::hw_encode_stats().declined;
        let (venc, declined) = taken(pick_encoder(&[factory(declines), factory(takes_in_hardware)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        assert_eq!((venc.hardware(), declined.as_deref()), (Some("NVENC"), None));
        assert_eq!(crate::hw_encode_stats().declined, before, "the decline before the hardware encoder that ran is not counted");
        let (venc, declined) = taken(pick_encoder(&[factory(declines), factory(takes)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        assert_eq!((venc.hardware(), declined.as_deref()), (None, Some("NVENC: two-pass VBR")));
        assert_eq!(crate::hw_encode_stats().declined, before + 1, "a decline the software encoder takes is counted once");
    }

    /// Two hardware encoders declining the same request (NVENC, then QSV behind it) is one
    /// request the software encoder took, not two: the counter counts it once per walk.
    #[test]
    fn two_hardware_declines_in_one_walk_count_once_for_the_export() {
        let _guard = count_declines_alone();
        let auto = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
        let before = crate::hw_encode_stats().declined;
        let (venc, declined) = taken(pick_encoder(&[factory(declines), factory(declines), factory(takes)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        assert_eq!((venc.hardware(), declined.as_deref()), (None, Some("NVENC: two-pass VBR")));
        assert_eq!(crate::hw_encode_stats().declined, before + 1, "one software-taken request counts once, however many factories declined it");
    }

    /// A walk inside a walk is a second request of its own: it counts its decline, and the
    /// enclosing walk keeps its own pending decline and reason afterwards.
    #[test]
    fn a_nested_walk_counts_its_own_decline_and_keeps_the_outers_reason() {
        let _guard = count_declines_alone();
        let auto = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
        let before = crate::hw_encode_stats().declined;
        let (venc, declined) = taken(pick_encoder(&[factory(nested_walk), factory(takes)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        assert_eq!((venc.hardware(), declined.as_deref()), (None, Some("NVENC: two-pass VBR")));
        assert_eq!(crate::hw_encode_stats().declined, before + 2, "the nested request and the outer request each count once");
    }

    /// A factory called directly (outside a walk), as tests and other callers do, counts its
    /// decline at once: no walk ends later to count it, and a walk that takes a hardware encoder
    /// must not take it back.
    #[test]
    fn a_factory_called_directly_counts_its_decline_at_once() {
        let _guard = count_declines_alone();
        let auto = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
        let before = crate::hw_encode_stats().declined;
        assert!(declines(Format::H264, 64, 64, FrameRate::FPS_24, &auto).is_none());
        assert_eq!(crate::hw_encode_stats().declined, before + 1, "a direct factory call is counted at once");
        let (venc, _) = taken(pick_encoder(&[factory(declines), factory(takes_in_hardware)], Format::H264, 64, 64, FrameRate::FPS_24, &auto));
        assert_eq!(venc.hardware(), Some("NVENC"));
        assert_eq!(crate::hw_encode_stats().declined, before + 1, "the walk that took hardware does not take it back");
    }

    #[test]
    fn frame_bytes_by_format() {
        // (what, width, height, float frames, RGBA8 kept next to the floats, bytes)
        let cases: [(&str, u32, u32, bool, bool, u64); 6] = [
            ("RGBA8", 1920, 1080, false, false, 1920 * 1080 * 4),
            ("RGBA8 ignores the RGBA8 flag", 1920, 1080, false, true, 1920 * 1080 * 4),
            ("floats", 3840, 2160, true, false, 3840 * 2160 * 12),
            ("floats and RGBA8 for alpha", 1920, 1080, true, true, 1920 * 1080 * 16),
            ("saturates", u32::MAX, u32::MAX, true, true, u64::MAX),
            ("empty", 0, 1080, false, false, 0),
        ];
        for (what, w, h, float, rgba, bytes) in cases {
            assert_eq!(frame_bytes(w, h, float, rgba), bytes, "{what}");
        }
    }

    #[test]
    fn the_overlap_batch_fits_the_memory_budget() {
        let budget = IN_FLIGHT_BUDGET;
        // 1080p keeps the full 16 frames, 4K SDR (33 MB a frame) 8 + 8 in flight (2 x 8 x 33 MB = 512 MiB)
        assert_eq!(overlap_batch(16, frame_bytes(1920, 1080, false, false), budget), 16);
        assert_eq!(overlap_batch(16, frame_bytes(3840, 2160, false, false), budget), 8);
        // 4K HDR (100 MB a frame): 256 MiB per batch is 2 frames, not 16; 1080p ProRes 4444 with alpha
        // (floats and RGBA8, 33 MB a frame) 8, not the 10 the floats alone would allow
        for (what, bytes, frames) in [("4K HDR", frame_bytes(3840, 2160, true, false), 2), ("1080p alpha", frame_bytes(1920, 1080, true, true), 8)] {
            let n = overlap_batch(16, bytes, budget);
            assert_eq!(n, frames, "{what}");
            assert!(2 * n as u64 * bytes <= budget, "{what}");
        }
        // 8K HDR: one frame at a time, even though two do not fit (never fewer than one)
        assert_eq!(overlap_batch(16, frame_bytes(7680, 4320, true, false), budget), 1);
        // a smaller batch (web: 1) is never raised, a degenerate one is one frame
        assert_eq!(overlap_batch(1, 4, budget), 1);
        assert_eq!(overlap_batch(0, 4, budget), 1);
        assert_eq!(overlap_batch(-3, 4, budget), 1);
        assert_eq!(overlap_batch(8, 0, budget), 8, "no division by zero");
        assert_eq!(overlap_batch(8, u64::MAX, budget), 1);
        assert_eq!(overlap_batch(8, 100 * MIB, 0), 1);
        // two batches in flight never exceed the budget unless a single frame alone does
        for batch in 1..=16 {
            for fb in [MIB, 8 * MIB, 33 * MIB, 100 * MIB, 400 * MIB, 700 * MIB] {
                let n = overlap_batch(batch, fb, budget) as u64;
                assert!(n >= 1 && n <= batch as u64);
                assert!(n == 1 || 2 * n * fb <= budget, "batch {batch}, frame {fb}: {n}");
            }
        }
    }

    struct NoSources;
    impl SourceProvider for NoSources {
        fn source(&self, _: ItemId) -> Option<Arc<dyn filmcraft_media::MediaSource>> {
            None
        }
    }

    /// A three-frame AV1 WebM export end to end, through the stepped exporter.
    #[test]
    fn av1_webm_export_produces_valid_ebml_with_av1_track() {
        use filmcraft_project::SequenceSettings;
        use filmcraft_time::{Tick, TimeRange};

        let mut project = Project::default();
        let ss = SequenceSettings { width: 64, height: 64, frame_rate: FrameRate::new(24, 1), ..Default::default() };
        let seq_id = project.new_sequence("seq", ss, 1, 0, None);
        let project = Arc::new(project);

        let path = std::env::temp_dir().join(format!("filmcraft_av1_test_{}.webm", std::process::id()));
        let settings = ExportSettings {
            format: Format::WebmAv1,
            path: path.to_string_lossy().into_owned(),
            include_audio: false,
            range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(24, 1).tick_of(3))),
            ..Default::default()
        };

        let progress = Progress::default();
        let report = crate::export(&project, seq_id, &settings, &NoSources, &progress).expect("export webm av1");
        assert!(report.bytes > 0);
        assert_eq!(report.frames, 3);

        let bytes = std::fs::read(&path).expect("read webm");
        assert!(bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]), "missing EBML header");

        let file = std::fs::File::open(&path).expect("open webm");
        let mkv = craft_media::matroska::open(file).expect("demux webm");
        let vtrack = mkv.tracks.iter().find(|t| t.codec_id == "V_AV1").expect("missing V_AV1 track");
        assert!(!vtrack.codec_private.is_empty(), "missing av1C CodecPrivate");
        let clusters: Vec<u64> = mkv.clusters.iter().map(|c| c.timestamp).collect();
        assert!(clusters.windows(2).all(|w| w[0] <= w[1]), "clusters go backwards: {clusters:?}");

        let _ = std::fs::remove_file(&path);
    }

    /// Decode a WebM file's audio track (pre-skip trimmed) and report the sample count and the
    /// last packet's `DiscardPadding` in nanoseconds.
    fn decoded_audio_and_discard(bytes: &[u8], track: usize, codec_private: &[u8]) -> (usize, i64) {
        let mut dec = craft_audio::opus::Decoder::new(codec_private).unwrap();
        dec.set_trim_pre_skip(true);
        let (mut decoded, mut discard) = (0usize, None);
        for packet in craft_media::matroska::Demuxer::from_slice(bytes).unwrap() {
            let packet = packet.unwrap();
            if packet.track == track {
                decoded += dec.decode(Some(&packet.data)).unwrap()[0].len();
                discard = packet.discard_padding_ns;
            }
        }
        (decoded, discard.expect("the last audio packet carries DiscardPadding"))
    }

    fn discard_samples(ns: i64) -> usize {
        assert!(ns >= 0, "the final packet's padding is positive, got {ns}");
        ((ns as u64 * 48_000 + 500_000_000) / 1_000_000_000) as usize
    }

    /// The same with audio, from a saved 5.1 / 44.1 kHz setting: WebM writes stereo Opus at
    /// 48 kHz (not refused), and the caller's settings keep what another format asked for.
    #[test]
    fn av1_webm_export_with_audio_produces_av1_and_opus_tracks() {
        use filmcraft_project::SequenceSettings;
        use filmcraft_time::{Tick, TimeRange};

        let mut project = Project::default();
        let ss = SequenceSettings { width: 64, height: 64, frame_rate: FrameRate::new(24, 1), ..Default::default() };
        let seq_id = project.new_sequence("seq", ss, 1, 1, None);
        let project = Arc::new(project);

        let path = std::env::temp_dir().join(format!("filmcraft_av1_audio_test_{}.webm", std::process::id()));
        let settings = ExportSettings {
            format: Format::WebmAv1,
            path: path.to_string_lossy().into_owned(),
            include_audio: true,
            range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(24, 1).tick_of(3))),
            audio: crate::AudioSettings { sample_rate: Some(44_100), channels: 6, ..Default::default() },
            ..Default::default()
        };

        let progress = Progress::default();
        let report = crate::export(&project, seq_id, &settings, &NoSources, &progress).expect("export webm av1 with audio");
        assert!(report.bytes > 0);
        assert_eq!(report.frames, 3);
        assert_eq!((settings.audio.sample_rate, settings.audio.channels), (Some(44_100), 6), "the saved settings are not narrowed");

        let file = std::fs::File::open(&path).expect("open webm");
        let mkv = craft_media::matroska::open(file).expect("demux webm");
        assert!(mkv.tracks.iter().any(|t| t.codec_id == "V_AV1"), "missing V_AV1 track");
        assert!(mkv.tracks.iter().any(|t| t.codec_id == "A_OPUS"), "missing A_OPUS track");
        // Blocks are written in timestamp order and Opus's CodecDelay is taken off the pts: the
        // first packet is stored at 0 (the demuxer subtracts the delay again).
        let audio = mkv.tracks.iter().find(|t| t.codec_id == "A_OPUS").expect("A_OPUS track");
        let info = audio.audio.as_ref().expect("the Opus track describes its audio");
        assert_eq!(info.channels, 2, "a 5.1 setting is downmixed to the stereo WebM carries");
        assert_eq!(info.sampling_frequency, 48_000.0, "WebM Opus is 48 kHz");
        let delay_ticks = (audio.codec_delay_ns as i64 + 500_000) / 1_000_000;
        assert_eq!(audio.samples.first().map(|s| s.pts), Some(-delay_ticks), "the first Opus packet starts at 0");
        assert!(audio.samples.windows(2).all(|w| w[0].pts < w[1].pts), "audio timestamps increase");
        assert!(audio.samples.last().is_some_and(|s| s.duration < 20), "the padded tail block says how much of it is real audio");
        // The final packet's DiscardPadding trims exactly its zero padding: the audible
        // samples are the range's 3 frames at 24 fps = 6000 samples at 48 kHz.
        let bytes = std::fs::read(&path).expect("read webm bytes");
        let track_idx = mkv.tracks.iter().position(|t| t.codec_id == "A_OPUS").expect("A_OPUS track index");
        let (decoded, discard_ns) = decoded_audio_and_discard(&bytes, track_idx, &audio.codec_private);
        assert!(discard_ns > 0, "the padded final packet carries DiscardPadding");
        assert_eq!(
            decoded - discard_samples(discard_ns),
            6_000,
            "audible samples after DiscardPadding: {decoded} decoded - {} discarded != 6000 source samples",
            discard_samples(discard_ns)
        );
        let clusters: Vec<u64> = mkv.clusters.iter().map(|c| c.timestamp).collect();
        assert!(clusters.windows(2).all(|w| w[0] <= w[1]), "clusters go backwards: {clusters:?}");

        let _ = std::fs::remove_file(&path);
    }

    /// A range whose length is an exact Opus frame multiple still ends on a padded packet
    /// (the encoder lookahead flush), and its DiscardPadding trims it to exactly the range.
    #[test]
    fn av1_webm_export_keeps_the_audio_tail_on_an_exact_frame_multiple() {
        use filmcraft_project::SequenceSettings;
        use filmcraft_time::{Tick, TimeRange};

        let mut project = Project::default();
        let ss = SequenceSettings { width: 64, height: 64, frame_rate: FrameRate::new(24, 1), ..Default::default() };
        let seq_id = project.new_sequence("seq", ss, 1, 1, None);
        let project = Arc::new(project);

        let path = std::env::temp_dir().join(format!("filmcraft_av1_exact_tail_test_{}.webm", std::process::id()));
        let settings = ExportSettings {
            format: Format::WebmAv1,
            path: path.to_string_lossy().into_owned(),
            include_audio: true,
            // 12 frames at 24 fps = 0.5 s = 24000 samples at 48 kHz = exactly 25 Opus frames.
            range: Some(TimeRange::new(Tick::ZERO, FrameRate::new(24, 1).tick_of(12))),
            ..Default::default()
        };

        let report = crate::export(&project, seq_id, &settings, &NoSources, &Progress::default()).expect("export webm av1 exact tail");
        assert!(report.bytes > 0);

        let bytes = std::fs::read(&path).expect("read webm bytes");
        let mkv = craft_media::matroska::open(bytes.as_slice()).expect("demux webm");
        let track_idx = mkv.tracks.iter().position(|t| t.codec_id == "A_OPUS").expect("A_OPUS track");
        let (decoded, discard_ns) = decoded_audio_and_discard(&bytes, track_idx, &mkv.tracks[track_idx].codec_private);
        assert!(discard_ns > 0, "the flushed final packet carries DiscardPadding");
        assert_eq!(
            decoded - discard_samples(discard_ns),
            24_000,
            "audible samples after DiscardPadding: {decoded} decoded - {} discarded != 24000 source samples",
            discard_samples(discard_ns)
        );

        let _ = std::fs::remove_file(&path);
    }
}
