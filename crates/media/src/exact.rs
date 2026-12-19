//! A source whose pictures are written out.

use std::sync::Arc;

use filmcraft_frame::{AudioBuffer, VideoFrame};

use crate::{AudioStreamInfo, FrameRequest, MediaInfo, MediaSource, Result, SharedSource, cancel, raw};

/// `source`, with every picture asked for inside [`cancel::with_exact`]: a decoder admitted with a
/// tolerance never supplies one, also when `source` is the one playback has open and is decoding
/// with such a decoder. Everything else is `source`'s.
///
/// The request is marked where the source is asked, on whichever thread asks: a renderer reads
/// its sources on pool threads, which do not see the hints of the thread that started the render.
pub fn exact_source(source: SharedSource) -> SharedSource {
    Arc::new(Exact(source))
}

struct Exact(SharedSource);

impl MediaSource for Exact {
    fn info(&self) -> &MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>> {
        cancel::with_exact(true, || self.0.video_frame(req))
    }
    fn video_frame_unturned(&self, req: FrameRequest) -> Result<(Arc<VideoFrame>, u8)> {
        cancel::with_exact(true, || self.0.video_frame_unturned(req))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        self.0.audio(start, frames, sample_rate)
    }
    fn audio_info(&self) -> Option<&AudioStreamInfo> {
        self.0.audio_info()
    }
    fn is_offline_slate(&self) -> bool {
        self.0.is_offline_slate()
    }
    fn recording_substitutions(&self, reason: Arc<std::sync::OnceLock<String>>) -> Option<SharedSource> {
        self.0.recording_substitutions(reason).map(exact_source)
    }
    fn still_orientation(&self) -> image::metadata::Orientation {
        self.0.still_orientation()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        self.0.audio_stream(stream, start, frames, sample_rate)
    }
    fn raw_info(&self) -> Option<raw::RawInfo> {
        self.0.raw_info()
    }
    fn with_raw_settings(&self, settings: &raw::RawSettings) -> Option<SharedSource> {
        self.0.with_raw_settings(settings).map(exact_source)
    }
    fn reel(&self) -> Option<String> {
        self.0.reel()
    }
}
