//! An export of any format as a job that advances a batch at a time: [`crate::export`] drives it
//! on a worker thread, a host without threads (the web app) between UI frames.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;

use crate::job::{Exporter, Step};
use crate::pictures::PictureExporter;
use crate::sound::SoundExporter;
use crate::{ExportSettings, Format, Progress, Report, Result};

/// The export of one sequence to any [`Format`], advanced by [`Self::step`].
pub struct SteppedExport(Kind);

enum Kind {
    /// Encoded video with its sound.
    Video(Box<Exporter>),
    /// Sound alone.
    Sound(Box<SoundExporter>),
    /// Numbered stills or a GIF.
    Pictures(Box<PictureExporter>),
}

impl SteppedExport {
    /// Set up an export; sets `progress.total`.
    pub fn new(project: Arc<Project>, seq: ItemId, settings: &ExportSettings, progress: &Progress) -> Result<Self> {
        settings.validate()?;
        let f = settings.format;
        Ok(Self(if f.is_audio_only() {
            Kind::Sound(Box::new(SoundExporter::new(&project, seq, settings, progress)?))
        } else if f.is_image_sequence() || f == Format::Gif {
            Kind::Pictures(Box::new(PictureExporter::new(project, seq, settings, progress)?))
        } else {
            Kind::Video(Box::new(Exporter::new(project, seq, settings, progress)?))
        }))
    }

    /// Requested frames per [`Self::step`] (default: one per core); 1 keeps web UI frames short.
    /// A sound export always advances a second at a time.
    pub fn set_batch(&mut self, n: i64) {
        match &mut self.0 {
            Kind::Video(job) => job.set_batch(n),
            Kind::Pictures(job) => job.set_batch(n),
            Kind::Sound(_) => {}
        }
    }

    /// Whether the host calls [`Self::step`] again after [`Step::Pending`] (the default).
    pub(crate) fn set_waits(&mut self, on: bool) {
        match &mut self.0 {
            Kind::Video(job) => job.set_waits(on),
            Kind::Sound(job) => job.set_waits(on),
            Kind::Pictures(_) => {}
        }
    }

    /// Do the next batch, or finish the file. After [`Step::Pending`] nothing was written and the
    /// next call does the same batch again.
    pub fn step(&mut self, sources: &dyn SourceProvider, progress: &Progress) -> Result<Step> {
        match &mut self.0 {
            Kind::Video(job) => job.step(sources, progress),
            Kind::Sound(job) => job.step(sources, progress),
            Kind::Pictures(job) => job.step(sources, progress),
        }
    }
}

/// The last step of a sound or picture export that wrote `bytes` to `path`: `frames` samples per
/// channel or pictures.
pub(crate) fn done(settings: &ExportSettings, progress: &Progress, t0: web_time::Instant, path: String, frames: u64, bytes: u64) -> Step {
    let secs = t0.elapsed().as_secs_f64();
    if !settings.part_of_batch {
        progress.finished.store(true, Ordering::Relaxed);
        progress.set_status(format!("Done in {secs:.1}s"));
    }
    Step::Done(Report { path, frames, seconds: secs, bytes, render_fps: frames as f64 / secs.max(1e-6), ..Default::default() })
}
