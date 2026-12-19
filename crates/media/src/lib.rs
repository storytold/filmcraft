//! Media sources for FilmCraft.
//!
//! A [`MediaSource`] is anything that yields video frames and/or audio for a media time: decoded
//! files (containers + codecs), stills, image sequences and synthetic generators (bars & tone,
//! colour mattes, counting leader, procedural demo scenes). Sources are `Send + Sync`; decoder state
//! lives behind interior mutability so monitors, thumbnails, playback and export can share them.
//!
//! Time passed to a source is **media time** (0 = first frame of the media), in ticks.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod animated;
pub mod cache;
pub mod cancel;
pub mod digits;
pub mod dpx;
mod exact;
pub mod generators;
pub mod pending;
pub mod raw;
pub mod reader;
pub mod sequence;
pub mod still;
pub mod tga;
pub mod wav;

use std::path::Path;
use std::sync::Arc;

use filmcraft_color::ColorInfo;
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_time::{FrameRate, Tick};
use serde::{Deserialize, Serialize};

pub use cache::FrameCache;
pub use exact::exact_source;
pub use generators::{DemoScene, Generator};
pub use reader::{ByteReader, ReaderOpener, SharedReader};

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("unsupported media: {0}")]
    Unsupported(String),
    #[error("I/O error: {0}")]
    Io(String),
    #[error("decode error: {0}")]
    Decode(String),
    #[error("no {0} stream")]
    NoStream(&'static str),
    #[error("media offline: {0}")]
    Offline(String),
    /// The request was cancelled (see [`cancel`]).
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, MediaError>;

/// Up to 384 kHz audio (surpassing professional 192 kHz formats).
pub const MAX_AUDIO_SAMPLE_RATE: u32 = 384_000;
/// Up to 64 discrete channels (exceeding standard 32-channel immersive layouts).
pub const MAX_AUDIO_CHANNELS: u32 = 64;
/// Bounded planar audio buffer: 64 channels * 192 kHz * 10 seconds of f32 is ~492 MiB.
pub const MAX_AUDIO_BUFFER_BYTES: usize = 512 * 1024 * 1024;

/// Bound container-advertised audio stream dimensions before they are trusted by the app or
/// allocator.
///
/// Out-of-range values are rejected rather than clamped: publishing a lower sample rate without
/// resampling the samples would make the stream play at the wrong speed, and a clamped channel
/// count would misdescribe the interleaving.
pub fn bounded_audio_dimensions(sample_rate: u32, channels: u32) -> Result<(u32, u32)> {
    if sample_rate == 0 || sample_rate > MAX_AUDIO_SAMPLE_RATE {
        return Err(MediaError::Decode(format!("unsupported audio sample rate {sample_rate}")));
    }
    if channels == 0 || channels > MAX_AUDIO_CHANNELS {
        return Err(MediaError::Decode(format!("unsupported audio channel count {channels}")));
    }
    Ok((sample_rate, channels))
}

/// Check an adapter-owned planar `f32` audio allocation before constructing it.
pub fn validate_audio_buffer_shape(channels: usize, frames: usize) -> Result<()> {
    if channels == 0 || channels > MAX_AUDIO_CHANNELS as usize {
        return Err(MediaError::Decode(format!("unsupported audio channel count {channels}")));
    }
    let bytes = channels
        .checked_mul(frames)
        .and_then(|samples| samples.checked_mul(std::mem::size_of::<f32>()))
        .ok_or_else(|| MediaError::Decode("audio buffer dimensions overflow".into()))?;
    if bytes > MAX_AUDIO_BUFFER_BYTES {
        return Err(MediaError::Decode(format!("audio buffer of {bytes} bytes exceeds the {} byte limit", MAX_AUDIO_BUFFER_BYTES)));
    }
    Ok(())
}

/// Number of source frames needed to resample `frames` output frames. Arithmetic is checked so
/// corrupted rates cannot wrap into a small allocation.
pub fn resample_source_frames(frames: usize, source_rate: u32, output_rate: u32) -> Result<usize> {
    if output_rate == 0 {
        return Err(MediaError::Decode("zero requested audio sample rate".into()));
    }
    let source = usize::try_from(source_rate).map_err(|_| MediaError::Decode("invalid source sample rate".into()))?;
    let output = usize::try_from(output_rate).map_err(|_| MediaError::Decode("invalid output sample rate".into()))?;
    frames
        .checked_mul(source)
        .and_then(|n| n.checked_add(output.saturating_sub(1)))
        .map(|n| n / output)
        .ok_or_else(|| MediaError::Decode("resampled audio window overflows".into()))
}

/// Linearly resamples a decoded source window into `out`.
///
/// `window[c][j]` holds source sample `window_start + j` at `source_rate`; `out[c][k]` receives
/// output sample `start + k` at `output_rate`. Each output position is computed from its absolute
/// index, `(start + k) * source_rate / output_rate`, so a sample gets the same value however the
/// caller cuts the timeline into requests (the mixer relies on that). Source samples outside the
/// window read as silence (each neighbour is looked up on its own, so a left sample before the
/// window still blends with an in-window right one), and a missing right neighbour repeats the left
/// one. A zero output rate leaves `out` untouched.
pub fn resample_window_into(window: &[Vec<f32>], window_start: i64, source_rate: u32, start: i64, output_rate: u32, out: &mut [Vec<f32>]) {
    if output_rate == 0 {
        return;
    }
    let ratio = f64::from(source_rate) / f64::from(output_rate);
    for (o, s) in out.iter_mut().zip(window) {
        for (k, d) in o.iter_mut().enumerate() {
            let pos = start.saturating_add(i64::try_from(k).unwrap_or(i64::MAX)) as f64 * ratio;
            let base = pos.floor();
            let f = (pos - base) as f32;
            let left = (base as i64).saturating_sub(window_start);
            let at = |i: i64| usize::try_from(i).ok().and_then(|i| s.get(i)).copied();
            let a = at(left).unwrap_or(0.0);
            let b = at(left.saturating_add(1)).unwrap_or(a);
            *d = a + (b - a) * f;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    /// Video, possibly with audio.
    Movie,
    AudioOnly,
    Still,
    ImageSequence,
    Synthetic,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoStreamInfo {
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    pub par: (u32, u32),
    pub codec: String,
    pub pixel_format: String,
    pub color: ColorInfo,
    pub has_alpha: bool,
    /// Bitrate in bits/s when known.
    pub bitrate: Option<u64>,
    /// HDR static metadata (mastering display, content light level) when the file carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<filmcraft_color::HdrMetadata>,
    /// Which values of `color` FilmCraft defaulted or approximated. Matrix code 10
    /// is flagged because FilmCraft treats it as BT.2020 non-constant luminance. `None`
    /// where the source doesn't say: stills, generated media, MPEG program and transport streams,
    /// and media info saved before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_assumed: Option<filmcraft_color::ColorAssumed>,
    /// The Dolby Vision configuration of the video track the source decodes, read from that same
    /// track; `None` when it carries none, for sources that don't read one, and in media info
    /// saved before this was recorded. FilmCraft decodes only the stream's base layer
    /// ([`DolbyVisionSummary::base_layer`](craft_media::dolby_vision::DolbyVisionSummary::base_layer)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dolby_vision: Option<craft_media::dolby_vision::DolbyVisionSummary>,
    /// The video track's samples name more than one sample description, and those name Dolby
    /// Vision differently: some name a configuration and some none, or the configurations differ
    /// in profile or in what their base layer shows as. Then no single `dolby_vision` says what
    /// every frame is, and a source that decodes the track with one description's decoder can't
    /// show the combination. Sources that read one description per track, and media info saved
    /// before this was recorded, say `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dolby_vision_switches: bool,
}

/// Most audio streams a source reports (the count comes from the file: never trusted).
pub const MAX_AUDIO_STREAMS: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioStreamInfo {
    pub sample_rate: u32,
    pub channels: u32,
    pub codec: String,
    pub bits_per_sample: Option<u32>,
    /// The name the container gives this stream (an MKV track `Name`, an MP4 track title
    /// from `trak/udta/name` or else its `hdlr` handler name, an AVI `strn`), sanitised by
    /// [`stream_display_name`]: `None` when
    /// the container carries none worth showing. Project files written before stream names
    /// were kept deserialize it as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The most characters of a container stream name kept for display: names come from files,
/// and a hostile or broken file must not bloat the project with an unbounded string.
pub const MAX_STREAM_NAME_CHARS: usize = 128;

/// A container-provided stream name worth keeping: trimmed of surrounding whitespace and
/// NUL padding, non-empty, cut to [`MAX_STREAM_NAME_CHARS`] characters. Stock handler names
/// every muxer writes into MP4/MOV tracks ("SoundHandler" and its siblings) name no
/// particular stream, so they fall back to the generic label like an absent name.
pub fn stream_display_name(raw: &str) -> Option<String> {
    // control characters (an interior NUL or newline from a container `Name`) never belong
    // in a one-line track label; drop them, then trim the padding at both ends
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    // The bound is applied first, then the result is trimmed and checked again: cutting a long
    // name can leave trailing padding at the boundary, or turn a longer name into a stock
    // placeholder ("SoundHandler" followed by spaces cut at the cap). Both must read as
    // absent, and the function is idempotent on its own output.
    let bounded: String = cleaned.trim().chars().take(MAX_STREAM_NAME_CHARS).collect();
    let name = bounded.trim();
    if name.is_empty() || is_stock_handler_name(name) {
        return None;
    }
    Some(name.to_string())
}

/// Handler names every muxer writes into MP4/MOV tracks: they name no particular stream.
fn is_stock_handler_name(name: &str) -> bool {
    ["SoundHandler", "VideoHandler", "DataHandler", "HintHandler", "Meta Handler"].iter().any(|stock| name.eq_ignore_ascii_case(stock))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub name: String,
    pub kind: MediaKind,
    /// Media duration. Stills report a default duration (the still-image default preference).
    pub duration: Tick,
    pub video: Option<VideoStreamInfo>,
    /// Every audio stream the container carries, in file order. Stream 0 is the one
    /// [`MediaSource::audio`] reads; the others are read with [`MediaSource::audio_stream`].
    /// Project files written before multi-stream support hold a single `audio` object (or
    /// `null`): both still load.
    #[serde(default, alias = "audio", deserialize_with = "deserialize_audio_streams")]
    pub audio_streams: Vec<AudioStreamInfo>,
    pub container: String,
    /// Timecode of the first frame (in frames at `video.frame_rate`), if the file carries one.
    pub start_timecode: Option<i64>,
    /// The file counts its timecode drop-frame (SMPTE ST 12-1, 29.97 and 59.94 only), so it is
    /// shown with `;` and skips frame labels. `start_timecode` is the true frame count either way.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub drop_frame_timecode: bool,
    pub file_size: Option<u64>,
}

/// Reads `audio_streams` from a list, or from the single optional stream older project files wrote.
fn deserialize_audio_streams<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<AudioStreamInfo>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Streams {
        Many(Vec<AudioStreamInfo>),
        One(Option<AudioStreamInfo>),
    }
    Ok(match Streams::deserialize(d)? {
        Streams::Many(v) => v,
        Streams::One(o) => o.into_iter().collect(),
    })
}

impl MediaInfo {
    pub fn frame_rate(&self) -> FrameRate {
        self.video.as_ref().map(|v| v.frame_rate).unwrap_or_default()
    }
    pub fn has_video(&self) -> bool {
        self.video.is_some()
    }
    pub fn has_audio(&self) -> bool {
        !self.audio_streams.is_empty()
    }
    /// The primary audio stream (stream 0), the one [`MediaSource::audio`] reads.
    pub fn audio(&self) -> Option<&AudioStreamInfo> {
        self.audio_streams.first()
    }
}

/// A request for a video frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameRequest {
    /// Media time.
    pub time: Tick,
    /// Desired scale relative to full resolution (1.0 = full). Sources may return a larger frame.
    pub scale: f32,
}

impl FrameRequest {
    pub fn full(time: Tick) -> Self {
        Self { time, scale: 1.0 }
    }
}

pub trait MediaSource: Send + Sync {
    fn info(&self) -> &MediaInfo;
    /// The frame displayed at media time `req.time`.
    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>>;
    /// Like [`video_frame`](Self::video_frame), but a source may leave the container's display
    /// rotation to the caller: the frame comes with the clockwise quarter turns still to apply
    /// to it (0: upright, as `video_frame` returns it).
    fn video_frame_unturned(&self, req: FrameRequest) -> Result<(Arc<VideoFrame>, u8)> {
        self.video_frame(req).map(|f| (f, 0))
    }
    /// `frames` audio frames starting at sample index `start` (at `sample_rate`, media time).
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer>;
    /// Dimensions of the primary stream returned by [`audio`](Self::audio). Wrappers that route
    /// audio to a proxy or alternate source must report that provider's dimensions here.
    fn audio_info(&self) -> Option<&AudioStreamInfo> {
        self.info().audio()
    }
    /// Whether this resolved source is the silent fallback used to render offline media.
    fn is_offline_slate(&self) -> bool {
        false
    }
    /// The EXIF Orientation the decoder applied to this source's still picture, as the
    /// `image` crate reports it: the mapping from the file's stored pixel coordinates
    /// to the upright picture [`video_frame`](Self::video_frame) returns. Anything
    /// that is not a turned still reports `NoTransforms`.
    fn still_orientation(&self) -> image::metadata::Orientation {
        image::metadata::Orientation::NoTransforms
    }
    /// Like [`audio`](Self::audio) for audio stream `stream` (an index into
    /// [`MediaInfo::audio_streams`]). Sources with a single audio stream need not override this:
    /// stream 0 is `audio`, any other index is [`MediaError::NoStream`].
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        if stream == 0 { self.audio(start, frames, sample_rate) } else { Err(MediaError::NoStream("audio")) }
    }
    /// Camera raw sources (DNG stills and sequences, CinemaDNG in MXF): the as-shot white balance
    /// and the settings in use. None for every other source.
    fn raw_info(&self) -> Option<raw::RawInfo> {
        None
    }
    /// Camera raw sources: the same media developed with `settings` (a new source; this one is
    /// unchanged). None for every other source.
    fn with_raw_settings(&self, _settings: &raw::RawSettings) -> Option<SharedSource> {
        None
    }
    /// The reel (tape) name the file gives its source, if any: the source name of the QuickTime
    /// timecode track its start timecode comes from. Import makes it the item's Tape Name as it is,
    /// so an implementation returns it through [`clean_reel`]: no control characters, at most
    /// [`MAX_REEL_CHARS`] characters, `None` when nothing is left.
    fn reel(&self) -> Option<String> {
        None
    }
}

/// Longest reel name kept, in characters (a damaged file can name one of any size).
pub const MAX_REEL_CHARS: usize = 255;

/// A reel name read from a file, made safe to keep as a Tape Name. Control characters (NUL, tab,
/// line breaks and the rest) and runs of whitespace become one space, the ends are trimmed, and at
/// most [`MAX_REEL_CHARS`] characters are kept; `None` when nothing is left. EDL, ALE and XMP exports
/// write Tape Name as text, where a control character would end a line or field, or make the XML
/// invalid.
pub fn clean_reel(raw: &str) -> Option<String> {
    let words: Vec<&str> = raw.split(|c: char| c.is_control() || c.is_whitespace()).filter(|w| !w.is_empty()).collect();
    let name: String = words.join(" ").chars().take(MAX_REEL_CHARS).collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_string())
}

pub type SharedSource = Arc<dyn MediaSource>;

/// File extensions we recognise at import (the media browser filters on these).
pub const STILL_EXTENSIONS: &[&str] = &[
    "png",
    "jpg",
    "jpeg",
    "gif",
    "webp",
    "tif",
    "tiff",
    "bmp",
    "tga",
    "dpx",
    "exr",
    "hdr",
    "dng",
    "psd",
    "pcraft",
    #[cfg(not(target_arch = "wasm32"))]
    "avif",
];
pub const AUDIO_EXTENSIONS: &[&str] = &["wav", "wave", "bwf", "aif", "aiff", "mp3", "mp2", "m4a", "aac", "flac", "ogg", "opus"];
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "mxf", "mts", "m2ts", "m2t", "ts", "mpg", "mpeg", "vob", "mod", "tod", "m2v", "m1v", "mpv", "3gp", "y4m", "apv",
];

pub fn is_importable(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    STILL_EXTENSIONS.contains(&ext.as_str()) || AUDIO_EXTENSIONS.contains(&ext.as_str()) || VIDEO_EXTENSIONS.contains(&ext.as_str())
}

/// A pluggable opener (containers/codecs register themselves here from higher-level crates).
pub type Opener = fn(name: &str, bytes: Arc<[u8]>) -> Option<Result<SharedSource>>;

/// Open media from bytes, trying `extra` openers first, then the built-in ones (WAV, animated
/// images, stills).
pub fn open_bytes(name: &str, bytes: Arc<[u8]>, extra: &[Opener]) -> Result<SharedSource> {
    for o in extra {
        if let Some(r) = o(name, bytes.clone()) {
            return r;
        }
    }
    if still::exr::sniff(&bytes) {
        return Ok(Arc::new(still::exr::still(name, &bytes)?));
    }
    if still::hdr::sniff(&bytes) {
        return Ok(Arc::new(still::hdr::still(name, &bytes)?));
    }
    if wav::sniff(&bytes) {
        return Ok(Arc::new(wav::WavSource::parse(name, bytes)?));
    }
    // a DNG is a TIFF too: develop its raw image instead of reading its preview
    if still::dng::sniff(&bytes) {
        return Ok(Arc::new(still::dng::DngStill::open(name, bytes, raw::RawSettings::default())?));
    }
    // APNG, animated GIF, and animated WebP play as movies (#402); single-frame files fall through to the stills
    if let Some(r) = animated::from_bytes(name, bytes.clone()) {
        return Ok(Arc::new(r?));
    }
    if still::sniff(name, &bytes) {
        return Ok(Arc::new(still::StillSource::decode(name, &bytes)?));
    }
    Err(MediaError::Unsupported(format!("{name}: unrecognised format")))
}

/// Open a file from disk (native only).
#[cfg(not(target_arch = "wasm32"))]
pub fn open_path(path: &Path, extra: &[Opener]) -> Result<SharedSource> {
    let bytes = std::fs::read(path).map_err(|e| MediaError::Io(format!("{}: {e}", path.display())))?;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    open_bytes(&name, bytes.into(), extra)
}

/// A source that renders nothing (used for offline media): the "Media Offline" slate.
pub struct OfflineSource {
    pub info: MediaInfo,
}

impl MediaSource for OfflineSource {
    fn info(&self) -> &MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>> {
        let v = self.info.video.as_ref().ok_or(MediaError::NoStream("video"))?;
        let s = req.scale.clamp(0.02, 1.0);
        let (w, h) = (((v.width as f32 * s) as u32).max(2), ((v.height as f32 * s) as u32).max(2));
        let mut px = vec![0u8; (w * h * 4) as usize];
        for p in px.as_chunks_mut::<4>().0 {
            p.copy_from_slice(&[140, 16, 16, 255]);
        }
        Ok(Arc::new(VideoFrame::rgba8(w, h, px).with_pts(req.time)))
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        // the shape comes from the project's stored metadata (the media is not there to check)
        let channels = self.info.audio().map_or(2, |a| a.channels as usize);
        validate_audio_buffer_shape(channels, frames)?;
        Ok(AudioBuffer::silence(sample_rate, channels, frames))
    }
}

#[cfg(test)]
mod importable_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn camera_extensions_match_regardless_of_case() {
        for name in ["clip.mov", "clip.MOV", "clip.Mov", "shot.MP4", "IMG_0001.JPG", "sound.WAV", "take.M2TS"] {
            assert!(is_importable(Path::new(name)), "{name}");
        }
        assert!(!is_importable(Path::new("notes.txt")));
    }

    /// A reel name from a file keeps no control character an EDL, ALE or XMP export would trip on,
    /// and is cut at 255 characters, not bytes.
    #[test]
    fn clean_reel_keeps_text_safe_for_exports() {
        let accents = "é".repeat(300);
        let cut = "é".repeat(255);
        let spaced = format!("{} B", "A".repeat(254));
        let cases: [(&str, Option<&str>); 10] = [
            ("A001", Some("A001")),
            ("  B002\0\0", Some("B002")),
            ("A\0B", Some("A B")),
            ("A\tB\r\nC", Some("A B C")),
            ("R\u{7f}1\u{1b}2", Some("R 1 2")),
            ("Day  1", Some("Day 1")),
            ("  \0\0", None),
            ("", None),
            (&accents, Some(&cut)),
            // cut right after a space: the space doesn't stay at the end
            (&spaced, Some(&spaced[..254])),
        ];
        for (raw, want) in cases {
            assert_eq!(clean_reel(raw).as_deref(), want, "{:?}", raw.chars().take(12).collect::<String>());
        }
    }

    #[test]
    fn stream_display_name_keeps_real_names_and_drops_stock_ones() {
        assert_eq!(stream_display_name("Mic").as_deref(), Some("Mic"));
        assert_eq!(stream_display_name("  Full Mix\0").as_deref(), Some("Full Mix"));
        assert_eq!(stream_display_name("Mic\0Check\nNext").as_deref(), Some("MicCheckNext"));
        assert_eq!(stream_display_name(""), None);
        assert_eq!(stream_display_name(" \0"), None);
        // the stock names every muxer writes into MP4/MOV tracks name no particular stream
        assert_eq!(stream_display_name("SoundHandler"), None);
        assert_eq!(stream_display_name("soundhandler\0"), None);
        // a hostile name is cut, not kept whole
        let long = "x".repeat(MAX_STREAM_NAME_CHARS + 10);
        assert_eq!(stream_display_name(&long).unwrap().chars().count(), MAX_STREAM_NAME_CHARS);
    }

    /// The bound comes before the final trim and stock check: a cut that lands on padding, or
    /// that turns a longer name into a stock placeholder, reads as absent. And sanitizing twice
    /// is sanitizing once.
    #[test]
    fn stream_display_name_is_idempotent_and_rechecks_the_bounded_value() {
        // The trailing "X" is past the cap and never kept: the input's ends are non-padding,
        // so the old trim-then-cut implementation would return the exposed padding (the
        // previous faulty code passes inputs that merely end with spaces).
        let padded_at_cap: String = format!("Mic{}X", " ".repeat(MAX_STREAM_NAME_CHARS));
        let got = stream_display_name(&padded_at_cap).unwrap();
        assert_eq!(got, "Mic", "the cut cannot expose trailing padding");
        assert!(!got.ends_with(' '));
        // "SoundHandler" plus padding cut exactly at the cap is still the stock placeholder.
        let stock_at_cap: String = format!("SoundHandler{}X", " ".repeat(MAX_STREAM_NAME_CHARS));
        assert_eq!(stream_display_name(&stock_at_cap), None);
        for input in ["Mic", "  Full Mix\0", &"é".repeat(500), &padded_at_cap, &stock_at_cap, "!!! "] {
            let once = stream_display_name(input);
            let twice = once.as_deref().and_then(stream_display_name);
            assert_eq!(once, twice, "not idempotent for {input:?}");
        }
    }

    #[test]
    fn offline_media_does_not_allocate_from_stored_metadata() {
        let info = MediaInfo {
            name: "gone.wav".into(),
            kind: MediaKind::AudioOnly,
            duration: Tick(0),
            video: None,
            audio_streams: vec![AudioStreamInfo { sample_rate: 48_000, channels: 60_000, codec: "pcm".into(), bits_per_sample: None, name: None }],
            container: String::new(),
            start_timecode: None,
            drop_frame_timecode: false,
            file_size: None,
        };
        let src = OfflineSource { info };
        // a 100-day transcription request at the stored channel count
        // computed as u64: the product overflows a 32-bit usize (x86 Windows), where it must still be rejected
        let frames = usize::try_from(48_000u64 * 86_400 * 100).unwrap_or(usize::MAX);
        assert!(src.audio(0, frames, 48_000).is_err());
    }

    #[test]
    fn hostile_audio_dimensions_are_bounded_before_adapters_allocate() {
        assert!(bounded_audio_dimensions(0, 0).is_err());
        assert!(bounded_audio_dimensions(u32::MAX, u32::MAX).is_err());
        assert!(bounded_audio_dimensions(MAX_AUDIO_SAMPLE_RATE + 1, 2).is_err());
        assert_eq!(bounded_audio_dimensions(48_000, 2).ok(), Some((48_000, 2)));
        assert!(validate_audio_buffer_shape(MAX_AUDIO_CHANNELS as usize, MAX_AUDIO_BUFFER_BYTES / 4 / MAX_AUDIO_CHANNELS as usize).is_ok());
        assert!(validate_audio_buffer_shape(MAX_AUDIO_CHANNELS as usize, MAX_AUDIO_BUFFER_BYTES / 4 / MAX_AUDIO_CHANNELS as usize + 1).is_err());
        assert!(resample_source_frames(usize::MAX, MAX_AUDIO_SAMPLE_RATE, 1).is_err());
    }

    /// A window decoded from any start gives the samples of the whole source, and cuts don't matter.
    #[test]
    fn resampled_window_reads_absolute_positions() {
        let source = filmcraft_testkit::cuts::noise(40_000, 3);
        let read = |start: i64, frames: usize| {
            let ratio = 48_000f64 / 47_000f64;
            let s0 = (start as f64 * ratio).floor() as i64;
            let need = resample_source_frames(frames, 48_000, 47_000).unwrap() + 2;
            let window = vec![source[s0 as usize..(s0 as usize + need).min(source.len())].to_vec()];
            let mut out = vec![vec![0.0; frames]];
            resample_window_into(&window, s0, 48_000, start, 47_000, &mut out);
            out
        };
        filmcraft_testkit::cuts::assert_cut_independent("window", 1_000, 20_000, read);
        let mut whole = vec![vec![0.0; 20_000]];
        resample_window_into(std::slice::from_ref(&source), 0, 48_000, 1_000, 47_000, &mut whole);
        assert_eq!(whole, read(1_000, 20_000));
        // outside the window: silence, never a panic; a zero output rate leaves the buffer alone
        let mut out = vec![vec![7.0; 4]];
        resample_window_into(&[vec![1.0; 4]], 100, 48_000, i64::MIN, 44_100, &mut out);
        assert_eq!(out, vec![vec![0.0; 4]]);
        let mut out = vec![vec![7.0; 4]];
        resample_window_into(&[vec![1.0; 4]], 0, 48_000, 0, 0, &mut out);
        assert_eq!(out, vec![vec![7.0; 4]]);
        // a left neighbour before the window still blends with the in-window right one
        let mut edge = vec![vec![0.0; 1]];
        resample_window_into(&[vec![1.0]], 1, 1, 1, 2, &mut edge);
        assert_eq!(edge, vec![vec![0.5]]);
    }
}

#[cfg(test)]
mod saved_info_tests {
    use super::*;
    use craft_media::dolby_vision::DolbyVisionSummary;

    /// Media info saved before it recorded a Dolby Vision configuration loads with none, info
    /// without one saves without the key, so its projects don't change, and one that has it is
    /// kept.
    #[test]
    fn a_dolby_vision_configuration_is_kept_and_left_out_when_there_is_none() {
        let rate = FrameRate::FPS_24;
        let plain = generators::GeneratorSource::new(Generator::BarsAndTone, 32, 18, rate, rate.tick_of(24)).info().video.clone().expect("video");
        let saved = serde_json::to_string(&plain).expect("save");
        assert!(!saved.contains("dolby_vision"), "{saved}");
        assert_eq!(serde_json::from_str::<VideoStreamInfo>(&saved).expect("load"), plain);
        let iphone = VideoStreamInfo { dolby_vision: DolbyVisionSummary::from_record(&[1, 0, 0x10, 0x25, 0x40]), ..plain };
        assert!(iphone.dolby_vision.is_some());
        let saved = serde_json::to_string(&iphone).expect("save");
        assert_eq!(serde_json::from_str::<VideoStreamInfo>(&saved).expect("load"), iphone);
    }
}
