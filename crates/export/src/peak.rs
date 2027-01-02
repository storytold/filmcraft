//! The highest sample of the mix that goes into the file, and the places where it is over 0 dB. The level is
//! measured, never changed.

use filmcraft_project::Project;
use filmcraft_time::{Tick, format_timecode_frames};

use crate::{AudioCodec, ExportSettings, ItemId, SampleFormat};

/// The level a sample has to pass to count: about +0.05 dB. Under it the warning would read "+0.0 dB", which is what
/// normalising to full scale can leave behind.
const OVER: f32 = 1.006;

/// What was seen of the delivered samples.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Peak {
    max: f32,
    /// Stretches over [`OVER`], a second or more apart.
    places: u32,
    /// The first sample over [`OVER`], counted from the start of the sequence, at `rate`.
    first: i64,
    last: i64,
    rate: u32,
}

impl Peak {
    /// Take in the planar samples of `buf`, the first of which is sample `at` of the sequence at `rate`.
    pub(crate) fn hear(&mut self, buf: &[Vec<f32>], at: i64, rate: u32) {
        self.rate = rate.max(1);
        let n = buf.first().map_or(0, Vec::len);
        for i in 0..n {
            let level = buf.iter().filter_map(|c| c.get(i)).fold(0f32, |level, s| level.max(s.abs()));
            self.max = self.max.max(level);
            if level > OVER {
                let here = at.saturating_add(i as i64);
                if self.places == 0 {
                    (self.places, self.first) = (1, here);
                } else if here.saturating_sub(self.last) > i64::from(self.rate) {
                    self.places = self.places.saturating_add(1);
                }
                self.last = here;
            }
        }
    }

    /// The warning for sound over 0 dB, with the timecode of its first place in the sequence `seq`. `None` for sound
    /// that stays at or under full scale.
    pub(crate) fn warning(&self, settings: &ExportSettings, project: &Project, seq: ItemId) -> Option<String> {
        let q = project.sequence(seq).filter(|_| self.places > 0)?;
        let db = 20.0 * self.max.log10();
        let rate = q.settings.frame_rate;
        let frame = q.start_timecode.saturating_add(rate.frame_at(Tick::from_units(self.first, i64::from(self.rate))));
        let first = format_timecode_frames(frame, rate, q.settings.drop_frame);
        let places = match self.places {
            1 => format!("in 1 place, at {first}"),
            n => format!("in {n} places, first at {first}"),
        };
        // whole numbers cannot hold what is over full scale: the file has flat tops
        let clipped = match settings.audio_codec() {
            AudioCodec::Flac => true,
            AudioCodec::Pcm => settings.audio.sample_format() != SampleFormat::Float32,
            AudioCodec::Auto | AudioCodec::Aac | AudioCodec::Mp3 => false,
        };
        let effect = if clipped { "is clipped in this file" } else { "may distort in players" };
        Some(format!("Sound peaks at {db:+.1} dB {places}, and {effect}. Lower the mix, then export again."))
    }
}
