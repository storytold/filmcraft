//! The container + codec hub.
//!
//! - [`VideoDecoder`]: the trait every video codec implements (our own H.264/HEVC/VP9/ProRes/…, MJPEG, and
//!   OS hardware decoders registered by the platform layer). Factories are tried in registration
//!   order, so a hardware decoder can take precedence over the pure-Rust one.
//! - [`Mp4Source`]: a [`MediaSource`](filmcraft_media::MediaSource) over MP4/MOV using
//!   `filmcraft-isobmff`: GOP-aware random access (seek to the preceding sync sample and decode
//!   forward, caching every decoded frame of the GOP), sequential fast path for playback, and
//!   packet-cached audio decoding.
//! - [`MkvSource`], [`MxfSource`] (OP1a / OP-Atom: AVC, MPEG-2 incl. D-10 / XDCAM, VC-3, ProRes,
//!   PCM) and [`OggSource`] (Ogg Opus with granule-position seeking, Ogg Vorbis): the same
//!   GOP-aware video access and packet-cached audio.
//! - [`MpegSource`]: MPEG-2 transport streams (`.ts`, `.m2ts`, `.mts`), program streams (`.mpg`,
//!   `.vob`, `.mod`) and MPEG-1/2 video elementary streams: MPEG-1/2, H.264 and HEVC video; MPEG
//!   audio, AAC (ADTS / LATM), AC-3 and LPCM.
//! - [`AviSource`]: AVI (OpenDML included): Motion JPEG, H.264, HEVC and uncompressed video; PCM,
//!   MP3 / MP2 and AC-3 audio.
//! - [`InsvSource`]: Insta360 INSV (`.insv`): an MP4 with a metadata trailer; its two fisheye
//!   lens tracks are stitched to equirectangular with the trailer's factory calibration
//!   ([`stitch`]), or stacked side by side when a file has no usable calibration.
//! - [`LrvSource`]: Insta360 LRV (`.lrv`): the camera's low-resolution proxy beside an
//!   INSV recording — one track with the two lens circles side by side (in the reverse
//!   of the INSV's track order), stitched to equirectangular with the same trailer
//!   calibration and attached as the main clip's proxy on import.
//! - [`AudioFileSource`]: standalone compressed audio files (MP3, FLAC, AIFF, …).
//! - [`Y4mSource`]: uncompressed YUV4MPEG2 (`.y4m`) video, frames read on demand.
//! - [`openers`]: the openers to register with the engine's media pool.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod apv;
pub mod audio;
pub mod avi;
pub mod gop;
pub mod gyro;
pub mod hw;
mod hw_frame;
pub mod insta360;
pub mod mkv;
pub mod mp4;
pub mod mpeg;
pub mod mxf;
pub mod ogg;
pub mod spanned;
pub mod stitch;
mod stream_color;
pub mod video;
mod webm_alpha;
pub mod y4m;

use std::sync::{Arc, RwLock};

pub use apv::ApvSource;
pub use audio::AudioFileSource;
pub use avi::AviSource;
pub use gop::{FRAME_BUDGET, GopStats, active_frame_budget, cached_bytes, clamp_frame_budgets, gop_stats, live_decoders, release_idle, set_frame_budget};
pub use gyro::{Orientation, Poses};
pub use insta360::{InsvSource, LrvSource};
pub use mkv::MkvSource;
pub use mp4::Mp4Source;
pub use mpeg::MpegSource;
pub use mxf::MxfSource;
pub use ogg::OggSource;
pub use spanned::SpannedSource;
pub use stream_color::{ColorCodes, MAX_SAMPLE_BYTES, base_layer_color};
pub use video::{DecodedFrame, VideoDecoder, VideoDecoderFactory};
pub use y4m::Y4mSource;

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("unsupported codec: {0}")]
    Unsupported(String),
    #[error("decode error: {0}")]
    Decode(String),
    #[error("container: {0}")]
    Container(String),
    /// The frame is no longer wanted (`filmcraft_media::cancel`).
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, CodecError>;

/// What a read that an open can go on without gave: `None` where it failed. A read of bytes still
/// being fetched (`WouldBlock`, see [`filmcraft_media::pending`]) fails the open instead, which the
/// media pool and the web import retry once the bytes are there, rather than going without what
/// those bytes say for as long as the source stays open.
pub(crate) fn unless_fetching<T>(read: std::io::Result<T>) -> Result<Option<T>> {
    match read {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(CodecError::Container(e.to_string())),
        Err(_) => Ok(None),
    }
}

impl From<CodecError> for filmcraft_media::MediaError {
    fn from(e: CodecError) -> Self {
        match e {
            CodecError::Unsupported(s) => filmcraft_media::MediaError::Unsupported(s),
            CodecError::Cancelled => filmcraft_media::MediaError::Cancelled,
            other => filmcraft_media::MediaError::Decode(other.to_string()),
        }
    }
}

/// Our own (pure-Rust) decoders, in the order they are tried.
const BUILTIN_FACTORIES: [VideoDecoderFactory; 11] = [
    video::h264_factory,
    video::hevc_factory,
    video::vp8_factory,
    video::vp9_factory,
    video::av1_factory,
    video::apv_factory,
    video::prores_factory,
    video::dnx_factory,
    video::mjpeg_factory,
    video::mpeg2_factory,
    video::raw_factory,
];

/// The decoder factories in the order they are tried, each with whether it was registered with a
/// tolerance ([`register_video_decoder_with_tolerance`]).
fn factories() -> &'static RwLock<Vec<(VideoDecoderFactory, bool)>> {
    static F: std::sync::OnceLock<RwLock<Vec<(VideoDecoderFactory, bool)>>> = std::sync::OnceLock::new();
    F.get_or_init(|| RwLock::new(BUILTIN_FACTORIES.iter().map(|f| (*f, false)).collect()))
}

fn register(f: VideoDecoderFactory, tolerance: bool) {
    let mut g = factories().write().unwrap_or_else(|e| e.into_inner());
    if !g.iter().any(|(x, _)| std::ptr::fn_addr_eq(*x, f)) {
        g.insert(0, (f, tolerance));
    }
}

/// Register a video decoder factory (tried before previously registered ones). Its pictures are
/// the ones our own decoder gives, sample for sample.
pub fn register_video_decoder(f: VideoDecoderFactory) {
    register(f, false);
}

/// Register a video decoder factory for a format that leaves rounding to its decoders, whose
/// pictures may therefore differ from our own decoder's within a stated tolerance
/// (#6446). Playback uses it like any registered decoder. A request for
/// exact pictures ([`filmcraft_media::cancel::with_exact`]: an export, a proxy, a render preview)
/// never does: [`exact_video_decoder`] skips it, and the frame cache keeps its pictures away from
/// such a request. A factory registered both ways keeps its first registration.
pub fn register_video_decoder_with_tolerance(f: VideoDecoderFactory) {
    register(f, true);
}

/// Whether `f` is among the registered video decoder factories (startup diagnostics, tests).
pub fn video_decoder_registered(f: VideoDecoderFactory) -> bool {
    factories().read().unwrap_or_else(|e| e.into_inner()).iter().any(|(x, _)| std::ptr::fn_addr_eq(*x, f))
}

/// Create a decoder for a sample entry.
pub fn make_video_decoder(entry: &filmcraft_isobmff::SampleEntry) -> Result<Box<dyn VideoDecoder>> {
    let g = factories().read().unwrap_or_else(|e| e.into_inner());
    for (f, tolerance) in g.iter() {
        if let Some(r) = f(entry) {
            return if *tolerance { r.map(|d| Box::new(video::WithTolerance(d)) as Box<dyn VideoDecoder>) } else { r };
        }
    }
    Err(CodecError::Unsupported(format!("no decoder for {} video", undecodable_codec(entry))))
}

/// Create a decoder for a sample entry whose pictures are exact: [`make_video_decoder`] without
/// the factories registered with a tolerance. What a reader makes for a request inside
/// [`filmcraft_media::cancel::with_exact`].
pub fn exact_video_decoder(entry: &filmcraft_isobmff::SampleEntry) -> Result<Box<dyn VideoDecoder>> {
    let g = factories().read().unwrap_or_else(|e| e.into_inner());
    for (f, _) in g.iter().filter(|(_, tolerance)| !tolerance) {
        if let Some(r) = f(entry) {
            return r;
        }
    }
    Err(CodecError::Unsupported(format!("no decoder for {} video", undecodable_codec(entry))))
}

/// Create one of our own (software) decoders for a sample entry, skipping registered factories:
/// what a hardware decoder falls back to when it fails mid-stream.
pub fn software_video_decoder(entry: &filmcraft_isobmff::SampleEntry) -> Result<Box<dyn VideoDecoder>> {
    for f in BUILTIN_FACTORIES {
        if let Some(r) = f(entry) {
            return r;
        }
    }
    Err(CodecError::Unsupported(format!("no decoder for {} video", undecodable_codec(entry))))
}

/// The codec a "no decoder" error names: the short codec name, or for a sample entry the parser
/// keeps as `Unknown`, the label probe shows, so the message reads "no decoder for Apple
/// Intermediate Codec video" rather than "no decoder for unknown video" (#3646).
fn undecodable_codec(entry: &filmcraft_isobmff::SampleEntry) -> String {
    match &entry.codec {
        c @ filmcraft_isobmff::CodecConfig::Unknown { .. } => mp4::codec_label(c),
        c => c.name().to_string(),
    }
}

/// Openers for the engine's media pool (MP4/MOV, Matroska/WebM, MXF, Ogg Opus/Vorbis, MPEG TS/PS and
/// MPEG-1/2 video elementary streams, APV raw bitstreams, YUV4MPEG2, standalone audio).
pub fn openers() -> Vec<filmcraft_media::Opener> {
    vec![
        insta360::opener,
        insta360::lrv_opener,
        mp4::opener,
        mkv::opener,
        mxf::opener,
        ogg::opener,
        mpeg::opener,
        apv::opener,
        avi::opener,
        y4m::opener,
        audio::opener,
    ]
}

fn reader_registry() -> &'static RwLock<Vec<filmcraft_media::ReaderOpener>> {
    static R: std::sync::OnceLock<RwLock<Vec<filmcraft_media::ReaderOpener>>> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        RwLock::new(vec![
            insta360::reader_opener,
            insta360::lrv_reader_opener,
            mp4::reader_opener,
            mkv::reader_opener,
            mxf::reader_opener,
            ogg::reader_opener,
            mpeg::reader_opener,
            apv::reader_opener,
            y4m::reader_opener,
            avi::reader_opener,
        ])
    })
}

/// Openers that read containers through a [`filmcraft_media::ByteReader`] (index now, samples on
/// demand) instead of the whole file, in the order they are tried.
pub fn reader_openers() -> Vec<filmcraft_media::ReaderOpener> {
    reader_registry().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Register a reader opener tried before the built-in ones (platform media sources such as the
/// web app's WebCodecs-decoded MP4).
pub fn register_reader_opener(f: filmcraft_media::ReaderOpener) {
    let mut g = reader_registry().write().unwrap_or_else(|e| e.into_inner());
    if !g.iter().any(|x| std::ptr::fn_addr_eq(*x, f)) {
        g.insert(0, f);
    }
}

/// A media reader as the demuxers' byte source. The ISO BMFF and Matroska demuxers share one
/// `ByteSource` trait (craft-media), so one impl serves both.
#[derive(Clone)]
pub(crate) struct Src(pub filmcraft_media::SharedReader);

impl filmcraft_isobmff::ByteSource for Src {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

impl filmcraft_insta360::ByteSource for Src {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0.read_at(offset, buf)
    }
}

/// Convenience: an `Arc` media source from bytes (tries MP4/MOV then audio files).
pub fn open_bytes(name: &str, bytes: Arc<[u8]>) -> std::result::Result<filmcraft_media::SharedSource, filmcraft_media::MediaError> {
    filmcraft_media::open_bytes(name, bytes, &openers())
}

#[cfg(test)]
mod audio_preroll_tests;

#[cfg(test)]
mod aac_pce_tests;
#[cfg(test)]
mod audio_timing_tests;
#[cfg(test)]
mod avi_tests;
#[cfg(test)]
mod mjpeg_tests;
#[cfg(test)]
mod rounded_pts_tests;
#[cfg(test)]
mod stream_color_tests;
#[cfg(test)]
mod tests;
