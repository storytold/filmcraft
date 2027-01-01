//! Audio read at another sample rate than the file's, as a 48 kHz sequence reads a 44.1 kHz song.

use filmcraft_media::MediaSource;
use filmcraft_media::wav::{WavSource, write_wav16};

/// Level in dB, against the file's, of a tone of `hz` in a WAV file at `source` Hz read at `output` Hz.
fn level_after(source: u32, output: u32, hz: f64) -> f64 {
    let tone: Vec<f32> = (0..source).map(|k| (std::f64::consts::TAU * hz * f64::from(k) / f64::from(source)).sin() as f32 * 0.5).collect();
    let file = WavSource::parse("tone.wav", write_wav16(&tone, 1, source).into()).unwrap();
    let read = file.audio(i64::from(output / 4), output as usize / 2, output).unwrap();
    let power = |samples: &[f32]| samples.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / samples.len() as f64;
    10.0 * (power(&read.channels[0]) / power(&tone)).max(1e-20).log10()
}

/// Another sample rate must not change the sound: a tone the output can carry keeps its level, and
/// one it can't is gone instead of folding back as another tone.
#[test]
fn a_rate_conversion_keeps_the_treble_and_adds_no_tones() {
    let kept = [(44_100, 48_000, 1_000.0), (44_100, 48_000, 16_000.0), (32_000, 48_000, 13_000.0), (96_000, 48_000, 18_000.0)];
    let levels = kept.map(|(source, output, hz)| level_after(source, output, hz));
    assert!(levels.iter().all(|level| level.abs() < 0.1), "dB of {kept:?}: {levels:.2?}");
    let gone = [(96_000, 48_000, 30_000.0), (48_000, 44_100, 23_500.0), (48_000, 16_000, 12_000.0)];
    let levels = gone.map(|(source, output, hz)| level_after(source, output, hz));
    assert!(levels.iter().all(|&level| level < -75.0), "dB of {gone:?}: {levels:.2?}");
}

/// A file that starts at full level is at that level from its first sample: nothing rings, and nothing sounds before it.
#[test]
fn a_rate_conversion_does_not_ring_at_the_start_of_a_file() {
    let file = WavSource::parse("level.wav", write_wav16(&vec![0.5; 48_000], 1, 48_000).into()).unwrap();
    for output in [24_000, 44_100, 96_000] {
        let read = file.audio(-100, 1_100, output).unwrap();
        let (before, after) = read.channels[0].split_at(100);
        assert!(before.iter().all(|&x| x == 0.0), "{output} Hz: sound before the file");
        assert!(after.iter().all(|x| (x - 0.5).abs() < 0.001), "{output} Hz: {:?}", &after[..8]);
    }
}
