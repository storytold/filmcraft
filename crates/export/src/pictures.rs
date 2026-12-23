//! The picture-only exports: numbered stills ([`Format::is_image_sequence`]) and GIF.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_time::FrameRate;
use rayon::prelude::*;

use crate::output::{SharedBuf, write_output};
use crate::pipeline::{Pipeline, draw_batch};
use crate::{ExportError, ExportSettings, Format, PoisonError, Progress, Result, Step, encode_still_with, export_range, frame_span, pcm};

/// An export of pictures without sound, advanced one batch at a time.
pub(crate) struct PictureExporter {
    settings: ExportSettings,
    pipe: Pipeline,
    f0: i64,
    f1: i64,
    /// Next frame to draw.
    next: i64,
    batch: i64,
    /// The animation so far; `None` for stills, which are written as they are drawn.
    gif: Option<Gif>,
    /// Bytes of the stills written.
    bytes: u64,
    t0: web_time::Instant,
}

impl PictureExporter {
    pub fn new(project: Arc<Project>, seq: ItemId, settings: &ExportSettings, progress: &Progress) -> Result<Self> {
        let t0 = web_time::Instant::now();
        let range = export_range(&project, seq, settings)?;
        let pipe = Pipeline::new(project, seq, settings, false)?;
        let (f0, f1) = frame_span(pipe.rate, range);
        let count = (f1 - f0) as u64;
        if !settings.part_of_batch {
            progress.total.store(count, Ordering::Relaxed);
            progress.set_status(format!("Exporting {count} frames ({})", settings.format.label()));
        }
        let gif = if settings.format == Format::Gif { Some(Gif::new()?) } else { None };
        let batch = rayon::current_num_threads().clamp(2, 16) as i64;
        Ok(Self { settings: settings.clone(), pipe, f0, f1, next: f0, batch, gif, bytes: 0, t0 })
    }

    pub fn set_batch(&mut self, n: i64) {
        self.batch = n.max(1);
    }

    /// Draw and encode the next batch; the last one finishes the export.
    pub fn step(&mut self, sources: &dyn SourceProvider, progress: &Progress) -> Result<Step> {
        let count = (self.f1 - self.f0) as u64;
        if self.next < self.f1 {
            if progress.cancel.load(Ordering::Relaxed) {
                return Err(ExportError::Cancelled);
            }
            let (f, end) = (self.next, self.next.saturating_add(self.pipe.render_batch_limit(self.batch)).min(self.f1));
            let (pipe, settings, f0) = (&self.pipe, &self.settings, self.f0);
            // the whole batch before any of it is encoded: a source still loading leaves it to the
            // next step
            let Some(frames) = draw_batch(f, end, |fi| pipe.frame(fi, sources).0) else { return Ok(Step::Pending) };
            if let Some(gif) = self.gif.as_mut() {
                for (fi, rgba) in (f..end).zip(frames) {
                    gif.add(rgba, pipe.w, pipe.h, gif_delay_cs(pipe.rate, fi - f0), settings.keeps_alpha())?;
                }
            } else {
                let first = (f - f0) as u64;
                let written: Vec<Result<u64>> = frames
                    .into_par_iter()
                    .enumerate()
                    .map(|(k, rgba)| {
                        let data = encode_still_with(settings.format, rgba, pipe.w, pipe.h, settings.alpha, settings.quality, settings.exr_compression)?;
                        write_output(settings, &pcm::image_sequence_path(&settings.path, first + k as u64, count), data)
                    })
                    .collect();
                for r in written {
                    self.bytes += r?;
                }
            }
            progress.done.fetch_add((end - f) as u64, Ordering::Relaxed);
            self.next = end;
        }
        if self.next < self.f1 {
            return Ok(Step::Progress);
        }
        if let Some(gif) = self.gif.take() {
            self.bytes = write_output(&self.settings, &self.settings.path, gif.finish())?;
        }
        // an image sequence writes numbered stills, never `settings.path` itself: report its first
        // still, the name `file.import` and `probe --image-sequence` take for the sequence
        let path = if self.settings.format.is_image_sequence() && count > 0 {
            pcm::image_sequence_path(&self.settings.path, 0, count)
        } else {
            self.settings.path.clone()
        };
        Ok(crate::stepped::done(&self.settings, progress, self.t0, path, count, self.bytes))
    }
}

/// A looping GIF, encoded in memory.
struct Gif {
    enc: image::codecs::gif::GifEncoder<SharedBuf>,
    buf: SharedBuf,
}

impl Gif {
    fn new() -> Result<Self> {
        let buf = SharedBuf::default();
        let mut enc = image::codecs::gif::GifEncoder::new_with_speed(buf.clone(), 10);
        enc.set_repeat(image::codecs::gif::Repeat::Infinite).map_err(|e| ExportError::Encode(e.to_string()))?;
        Ok(Self { enc, buf })
    }

    /// Append a picture shown for `delay_cs` hundredths of a second.
    fn add(&mut self, mut rgba: Vec<u8>, w: u32, h: u32, delay_cs: u16, keeps_alpha: bool) -> Result<()> {
        // GIF89a has one transparent palette index, not partial alpha. Decide
        // coverage before quantization and keep the straight colour of visible pixels.
        if keeps_alpha {
            for px in rgba.as_chunks_mut::<4>().0 {
                if px[3] < 128 {
                    *px = [0; 4];
                } else {
                    px[3] = 255;
                }
            }
        }
        let img = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| ExportError::Encode("frame".into()))?;
        let delay = image::Delay::from_numer_denom_ms(u32::from(delay_cs) * 10, 1);
        self.enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).map_err(|e| ExportError::Encode(e.to_string()))
    }

    /// The finished file.
    fn finish(self) -> Vec<u8> {
        // the encoder writes the trailer as it is dropped
        drop(self.enc);
        std::mem::take(&mut *self.buf.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// The delay of the `i`th GIF frame (from the start of the export) in centiseconds, the unit GIF
/// stores. Each frame runs from its rounded start time to the next frame's, so the delays add up
/// to the exact duration (24 fps: 4, 4, 5, 4, 4, 4 cs …) instead of every frame truncating
/// 4.17 cs to 4 cs and the animation playing 4 % fast (#854).
pub(crate) fn gif_delay_cs(rate: FrameRate, i: i64) -> u16 {
    let num = i128::from(rate.num.max(1));
    let den = i128::from(rate.den.max(0));
    // start of frame `k` in centiseconds, rounded half up
    let at = |k: i64| i128::from(k.max(0)).saturating_mul(200).saturating_mul(den).saturating_add(num) / num.saturating_mul(2);
    let cs = at(i.saturating_add(1)).saturating_sub(at(i));
    u16::try_from(cs.clamp(0, i128::from(u16::MAX))).unwrap_or(u16::MAX)
}
