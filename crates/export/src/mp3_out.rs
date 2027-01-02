//! MP3: the sequence mix alone, encoded by our MPEG Audio Layer III encoder (`filmcraft-mp3enc`)
//! at a constant bit rate into a plain `.mp3` stream of frames. MP3 carries 16-48 kHz, mono or
//! stereo: [`ExportSettings::mp3_stream`] maps the audio settings onto what it can carry. The
//! stream has no gapless (Xing / LAME) tag, so a player starts it with the encoder delay.

use std::io::Write;
use std::sync::Arc;

use filmcraft_project::{ItemId, Project};
use filmcraft_time::TimeRange;

use crate::audio_out::AudioOut;
use crate::sound::{Prepared, SoundFile};
use crate::{ExportError, ExportSettings, Out, Result};

struct Mp3 {
    out: Out,
    enc: craft_audio::mp3::Encoder,
}

/// Set up the encoder for the mix of `range`.
pub(crate) fn prepare(project: &Arc<Project>, seq: ItemId, settings: &ExportSettings, range: TimeRange) -> Result<Prepared> {
    let seq_sr = project.sequence(seq).ok_or(ExportError::NoSequence)?.settings.sample_rate;
    let (rate, channels, kbps) = settings.mp3_stream(seq_sr);
    let mut s = settings.clone();
    s.audio.sample_rate = Some(rate);
    s.audio.channels = channels;
    let audio = AudioOut::new(project.clone(), seq, &s, range)?;
    let cfg = craft_audio::mp3::Config::cbr(audio.sr, audio.channels, kbps);
    let enc = craft_audio::mp3::Encoder::new(cfg).map_err(|e| ExportError::Encode(e.to_string()))?;
    let open = move |settings: &ExportSettings| -> Result<Box<dyn SoundFile>> { Ok(Box::new(Mp3 { out: Out::create(settings)?, enc })) };
    Ok((audio, Box::new(open)))
}

impl SoundFile for Mp3 {
    fn write(&mut self, planar: &[Vec<f32>]) -> Result<()> {
        let refs: Vec<&[f32]> = planar.iter().map(Vec::as_slice).collect();
        self.out.write_all(&self.enc.encode(&refs)).map_err(|e| ExportError::Io(e.to_string()))
    }

    fn finish(mut self: Box<Self>, settings: &ExportSettings) -> Result<u64> {
        self.out.write_all(&self.enc.flush()).map_err(|e| ExportError::Io(e.to_string()))?;
        self.out.finish(settings)
    }
}
