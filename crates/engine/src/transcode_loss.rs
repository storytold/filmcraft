//! What a transcode could not read of its source.
//!
//! The renderer draws nothing for a picture its source can't give and the mixer plays silence, so
//! a transcode of a damaged file, or of one whose drive went away, ends as if it were complete.
//! [`watch`] sits between the two and keeps the first loss, for the job to decide whether the
//! output may stand in for the original.

use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{AudioStreamInfo, FrameRequest, MediaError, MediaInfo, MediaSource, Result, SharedSource, pending, raw, stand_in};
use filmcraft_time::Tick;

/// The earliest picture or sound a watched source failed to give, by media time.
#[derive(Clone, Default)]
pub(crate) struct Loss(Arc<Mutex<Option<(Tick, String)>>>);

impl Loss {
    /// What was lost first and why, or None when everything asked for was read.
    pub(crate) fn first(&self) -> Option<String> {
        let first = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        first.map(|(at, why)| format!("{why} (first at {:.2} s)", at.seconds()))
    }

    /// What `read` gives, noting a failure and a stand-in for one (a slate, silence). Data still
    /// being fetched, a cancelled read and a stream the source doesn't have are no losses. Nor are
    /// a track that ends early and a gap between pictures: readers answer those with silence and
    /// the picture before.
    fn note<T>(&self, at: Tick, read: impl FnOnce() -> Result<T>) -> Result<T> {
        let (read, stand_in) = stand_in::watch(read);
        let why = match &read {
            Ok(_) => stand_in,
            Err(e @ (MediaError::Decode(_) | MediaError::Io(_) | MediaError::Unsupported(_))) if !pending::is_set() => Some(e.to_string()),
            Err(_) => None,
        };
        if let Some(why) = why {
            let mut first = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if first.as_ref().is_none_or(|(t, _)| at < *t) {
                *first = Some((at, why));
            }
        }
        read
    }
}

/// `source`, and what it fails to give from here on.
pub(crate) fn watch(source: SharedSource) -> (SharedSource, Loss) {
    let loss = Loss::default();
    (Arc::new(Watched { inner: source, loss: loss.clone() }), loss)
}

struct Watched {
    inner: SharedSource,
    loss: Loss,
}

impl MediaSource for Watched {
    fn info(&self) -> &MediaInfo {
        self.inner.info()
    }
    fn video_frame(&self, req: FrameRequest) -> Result<Arc<VideoFrame>> {
        self.loss.note(req.time, || self.inner.video_frame(req))
    }
    fn video_frame_unturned(&self, req: FrameRequest) -> Result<(Arc<VideoFrame>, u8)> {
        self.loss.note(req.time, || self.inner.video_frame_unturned(req))
    }
    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        self.loss.note(Tick::from_units(start, i64::from(sample_rate.max(1))), || self.inner.audio(start, frames, sample_rate))
    }
    fn audio_info(&self) -> Option<&AudioStreamInfo> {
        self.inner.audio_info()
    }
    fn is_offline_slate(&self) -> bool {
        self.inner.is_offline_slate()
    }
    fn still_orientation(&self) -> image::metadata::Orientation {
        self.inner.still_orientation()
    }
    fn audio_stream(&self, stream: usize, start: i64, frames: usize, sample_rate: u32) -> Result<AudioBuffer> {
        self.loss.note(Tick::from_units(start, i64::from(sample_rate.max(1))), || self.inner.audio_stream(stream, start, frames, sample_rate))
    }
    fn raw_info(&self) -> Option<raw::RawInfo> {
        self.inner.raw_info()
    }
    fn with_raw_settings(&self, settings: &raw::RawSettings) -> Option<SharedSource> {
        let inner = self.inner.with_raw_settings(settings)?;
        Some(Arc::new(Self { inner, loss: self.loss.clone() }))
    }
    fn reel(&self) -> Option<String> {
        self.inner.reel()
    }
}
