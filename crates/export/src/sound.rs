//! The sound-only exports: the sequence mix alone, written a second at a time by the format's
//! [`SoundFile`]. WAV, AIFF and FLAC are here, AAC in [`crate::aac_out`], MP3 in [`crate::mp3_out`].

use std::io::{Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use filmcraft_project::{ItemId, Project};
use filmcraft_render::SourceProvider;
use filmcraft_time::TimeRange;

use crate::audio_out::{AudioOut, interleave};
use crate::{ExportError, ExportSettings, Format, Out, Progress, Result, SampleFormat, Step, aac_out, export_range, mp3_out, pcm};

/// The encoder and the file of one sound-only export.
pub(crate) trait SoundFile: Send {
    /// Encode and write a block of planar samples.
    fn write(&mut self, planar: &[Vec<f32>]) -> Result<()>;
    /// Write what the encoder still holds and close the file; returns its size.
    fn finish(self: Box<Self>, settings: &ExportSettings) -> Result<u64>;
}

/// Creates the file. Kept until the loudness pass is over: a cancelled one leaves a file already
/// at the path as it was.
pub(crate) type Open = Box<dyn FnOnce(&ExportSettings) -> Result<Box<dyn SoundFile>> + Send>;

/// The mix a format encodes and how its file is opened; what the format cannot hold is refused here.
pub(crate) type Prepared = (AudioOut, Open);

/// A sound-only export, advanced one second at a time: memory stays flat however long the range is.
pub(crate) struct SoundExporter {
    settings: ExportSettings,
    audio: AudioOut,
    /// Samples per channel of the whole export.
    frames: u64,
    /// Until the loudness pass is over.
    open: Option<Open>,
    file: Option<Box<dyn SoundFile>>,
    t0: web_time::Instant,
}

impl SoundExporter {
    pub fn new(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, progress: &Progress) -> Result<Self> {
        let t0 = web_time::Instant::now();
        let range = export_range(project, seq, settings)?;
        let (audio, open) = match settings.format {
            Format::Aac => aac_out::prepare(project, seq, settings, range)?,
            Format::Mp3 => mp3_out::prepare(project, seq, settings, range)?,
            Format::Flac => prepare_flac(project, seq, settings, range)?,
            Format::Wav => prepare_pcm(pcm::PcmContainer::Wav, project, seq, settings, range)?,
            Format::Aiff => prepare_pcm(pcm::PcmContainer::Aiff, project, seq, settings, range)?,
            f => return Err(ExportError::Unsupported(format!("{} is not a sound-only export", f.label()))),
        };
        let frames = audio.remaining();
        if !settings.part_of_batch {
            progress.total.store(frames.div_ceil(u64::from(audio.sr.max(1))).max(1), Ordering::Relaxed);
            progress.set_status(format!("Exporting audio ({})", settings.format.label()));
        }
        Ok(Self { settings: settings.clone(), audio, frames, open: Some(open), file: None, t0 })
    }

    /// See [`AudioOut::set_waits`].
    pub fn set_waits(&mut self, on: bool) {
        self.audio.set_waits(on);
    }

    /// Mix, encode and write the next second, or measure it for the loudness pass; the last one
    /// finishes the file.
    pub fn step(&mut self, sources: &dyn SourceProvider, progress: &Progress) -> Result<Step> {
        let _ = filmcraft_media::pending::take();
        if self.open.is_some()
            && let Some(step) = self.audio.measure_step(&self.settings, sources, progress)?
        {
            return Ok(step);
        }
        if let Some(open) = self.open.take() {
            self.file = Some(open(&self.settings)?);
        }
        let file = self.file.as_mut().ok_or_else(|| ExportError::Encode("internal: the sound file is not open".into()))?;
        let second = self.audio.pull(self.audio.out.saturating_add(i64::from(self.audio.sr.max(1))), sources);
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        if filmcraft_media::pending::take() {
            return Ok(Step::Pending);
        }
        if let Some(planar) = second {
            file.write(&planar)?;
            if !self.settings.part_of_batch {
                progress.done.fetch_add(1, Ordering::Relaxed);
            }
        }
        if self.audio.remaining() > 0 {
            return Ok(Step::Progress);
        }
        let file = self.file.take().ok_or_else(|| ExportError::Encode("internal: the sound file is not open".into()))?;
        let bytes = file.finish(&self.settings)?;
        if self.settings.part_of_batch {
            progress.done.store(1, Ordering::Relaxed);
        }
        Ok(crate::stepped::done(&self.settings, progress, self.t0, self.settings.path.clone(), self.frames, bytes))
    }
}

fn io(e: std::io::Error) -> ExportError {
    ExportError::Io(e.to_string())
}

/// WAV or AIFF.
struct Pcm {
    out: Out,
    container: pcm::PcmContainer,
    format: SampleFormat,
    /// What closes the data chunk.
    pad: &'static [u8],
    buf: Vec<u8>,
}

fn prepare_pcm(container: pcm::PcmContainer, project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, range: TimeRange) -> Result<Prepared> {
    let audio = AudioOut::new(project.clone(), seq, settings, range)?;
    let (channels, format, frames) = (audio.channels as u16, settings.audio.sample_format(), audio.remaining());
    // the sizes are known up front: refuse an AIFF that cannot hold them before measuring
    let head = pcm::header(container, channels, audio.sr, format, frames).map_err(ExportError::Unsupported)?;
    let open = move |settings: &ExportSettings| -> Result<Box<dyn SoundFile>> {
        let mut out = Out::create(settings)?;
        out.write_all(&head).map_err(io)?;
        Ok(Box::new(Pcm { out, container, format, pad: pcm::pad(frames, channels, format), buf: Vec::new() }))
    };
    Ok((audio, Box::new(open)))
}

impl SoundFile for Pcm {
    fn write(&mut self, planar: &[Vec<f32>]) -> Result<()> {
        self.buf.clear();
        pcm::encode(self.container, &interleave(planar), self.format, &mut self.buf);
        self.out.write_all(&self.buf).map_err(io)
    }

    fn finish(mut self: Box<Self>, settings: &ExportSettings) -> Result<u64> {
        self.out.write_all(self.pad).map_err(io)?;
        self.out.finish(settings)
    }
}

struct Flac {
    out: Out,
    enc: craft_audio::flac::Encoder,
    format: SampleFormat,
}

fn prepare_flac(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, range: TimeRange) -> Result<Prepared> {
    let audio = AudioOut::new(project.clone(), seq, settings, range)?;
    let format = settings.audio.sample_format();
    let mut cfg = craft_audio::flac::EncoderConfig::new(audio.sr, audio.channels as u8, format.bits() as u8);
    cfg.level = settings.audio.flac_level.min(8);
    let enc = craft_audio::flac::Encoder::new(cfg).map_err(|e| ExportError::Unsupported(format!("FLAC: {e}")))?;
    let open = move |settings: &ExportSettings| -> Result<Box<dyn SoundFile>> {
        let mut out = Out::create(settings)?;
        out.write_all(&enc.header(&[])).map_err(io)?;
        Ok(Box::new(Flac { out, enc, format }))
    };
    Ok((audio, Box::new(open)))
}

impl SoundFile for Flac {
    fn write(&mut self, planar: &[Vec<f32>]) -> Result<()> {
        let ints: Vec<Vec<i32>> = planar.iter().map(|c| c.iter().map(|&s| self.format.quantise(s)).collect()).collect();
        let refs: Vec<&[i32]> = ints.iter().map(Vec::as_slice).collect();
        let frames = self.enc.encode(&refs).map_err(|e| ExportError::Encode(format!("FLAC: {e}")))?;
        self.out.write_all(&frames).map_err(io)
    }

    fn finish(mut self: Box<Self>, settings: &ExportSettings) -> Result<u64> {
        self.out.write_all(&self.enc.finish()).map_err(io)?;
        // the frame sizes and MD5 are known now: fill them into STREAMINFO
        self.out.seek(SeekFrom::Start(craft_audio::flac::STREAMINFO_OFFSET)).map_err(io)?;
        self.out.write_all(&self.enc.streaminfo()).map_err(io)?;
        self.out.seek(SeekFrom::End(0)).map_err(io)?;
        self.out.finish(settings)
    }
}
