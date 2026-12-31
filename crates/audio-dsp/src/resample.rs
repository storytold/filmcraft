//! Streaming sample-rate conversion for playback, when the output device runs at another rate
//! than the mix (a 44.1 kHz device playing a 48 kHz sequence).
//!
//! Every output sample comes from [`crate::sinc`] at its absolute output frame, so the output is
//! identical however the stream is cut into blocks: no phase jump at block boundaries. Source
//! frames are pulled in contiguous, non-overlapping spans, so whatever produces them (the mixer,
//! with its effect state) sees one continuous stream. Each block pulls the kernel's reach ahead,
//! so the output is not delayed against the source.

use std::sync::Arc;

use crate::sinc::SincKernel;

/// Converts a stream from `from` Hz to `to` Hz, block by block.
#[derive(Debug, Clone)]
pub struct StreamResampler {
    from: u32,
    to: u32,
    kernel: Arc<SincKernel>,
    /// Source frames `[held_start, held_start + held[c].len())` kept from the last pull.
    held_start: i64,
    held: Vec<Vec<f32>>,
    /// The output frame the next block is expected to start at (contiguous playback).
    next_out: Option<i64>,
    /// Reused buffers, so [`process_interleaved`](Self::process_interleaved) does not allocate.
    weights: Vec<f32>,
    block: Vec<f32>,
    planar: Vec<Vec<f32>>,
}

/// Maximum source frames fetched in a single resampler pull.
pub const MAX_RESAMPLE_SOURCE_SPAN: usize = 384_000 * 10;

/// Most channels [`StreamResampler::process_interleaved`] converts; a device's further ones are silent.
const MAX_CHANNELS: usize = 64;

impl StreamResampler {
    /// Rates of zero are treated as 1 Hz rather than dividing by zero.
    pub fn new(from: u32, to: u32) -> Self {
        let (from, to) = (from.max(1), to.max(1));
        let kernel = SincKernel::shared(from, to);
        Self { from, to, kernel, held_start: 0, held: Vec::new(), next_out: None, weights: Vec::new(), block: Vec::new(), planar: Vec::new() }
    }

    pub fn rates(&self) -> (u32, u32) {
        (self.from, self.to)
    }

    /// Start the stream afresh at output frame `out`: it reads from the kernel's reach before it.
    fn restart(&mut self, out: i64) {
        let reach = i64::try_from(self.kernel.reach()).unwrap_or(i64::MAX);
        self.held_start = self.kernel.position(out).0.saturating_sub(reach);
        self.held.iter_mut().for_each(Vec::clear);
    }

    /// The source span (start, frames) still to pull for output frames `[out, out + n)`.
    fn wanted(&self, out: i64, n: usize) -> Option<(i64, usize)> {
        let (last, _) = self.kernel.position(out.saturating_add(n as i64 - 1));
        let end = last.saturating_add(self.kernel.reach() as i64).saturating_add(1);
        let held_end = self.held_start.saturating_add(self.held.first().map_or(0, Vec::len) as i64);
        let want = usize::try_from(end.saturating_sub(held_end)).unwrap_or(0).min(MAX_RESAMPLE_SOURCE_SPAN);
        (want > 0).then_some((held_end, want))
    }

    /// Convert output frames `[out, out + n)` of the held source into `dst`, then keep only what
    /// the next block can still read.
    fn emit(&mut self, out: i64, n: usize, dst: &mut [Vec<f32>]) {
        self.kernel.convert(&self.held, self.held_start, out, dst, 0..n, &mut self.weights);
        let next = out.saturating_add(n as i64);
        let keep = self.kernel.position(next).0.saturating_sub(self.kernel.reach() as i64);
        let held = self.held.first().map_or(0, Vec::len);
        let drop = usize::try_from(keep.saturating_sub(self.held_start)).unwrap_or(0).min(held);
        for h in &mut self.held {
            h.drain(..drop.min(h.len()));
        }
        self.held_start = self.held_start.saturating_add(drop as i64);
        self.next_out = Some(next);
    }

    /// Output frames `[out, out + n)`, planar. `pull(start, frames)` returns source frames
    /// `[start, start + frames)`, planar (missing samples read as silence). A block that does not
    /// continue the previous one (a seek) starts the stream afresh.
    pub fn process(&mut self, out: i64, n: usize, mut pull: impl FnMut(i64, usize) -> Vec<Vec<f32>>) -> Vec<Vec<f32>> {
        if n == 0 {
            return vec![Vec::new(); self.held.len().max(1)];
        }
        if self.next_out != Some(out) || self.held.is_empty() {
            self.held.clear();
            self.restart(out);
        }
        if let Some((start, want)) = self.wanted(out, n) {
            let got = pull(start, want);
            if self.held.is_empty() {
                self.held = vec![Vec::new(); got.len().max(1)];
            }
            for (c, h) in self.held.iter_mut().enumerate() {
                let src = got.get(c).map(Vec::as_slice).unwrap_or_default();
                h.extend((0..want).map(|i| src.get(i).copied().unwrap_or(0.0)));
            }
        }
        let mut dst = vec![vec![0.0f32; n]; self.held.len()];
        self.emit(out, n, &mut dst);
        dst
    }

    /// [`process`](Self::process) for interleaved frames of `channels` channels, written into
    /// `dst` (a partial frame at its end is silent, and so are channels past the first 64). `pull(start, block)` writes the source frames
    /// from `start` into the zeroed interleaved `block`. The buffers are reused, so once they have
    /// grown to the block size this does not allocate. Another channel count starts afresh.
    pub fn process_interleaved(&mut self, out: i64, dst: &mut [f32], channels: usize, mut pull: impl FnMut(i64, &mut [f32])) {
        dst.fill(0.0);
        let n = dst.len().checked_div(channels).unwrap_or(0);
        if n == 0 {
            return;
        }
        let converted = channels.min(MAX_CHANNELS);
        if self.next_out != Some(out) || self.held.len() != converted {
            self.held.resize_with(converted, Vec::new);
            self.restart(out);
        }
        if let Some((start, want)) = self.wanted(out, n) {
            self.block.clear();
            self.block.resize(want.saturating_mul(channels), 0.0);
            pull(start, &mut self.block);
            for (c, h) in self.held.iter_mut().enumerate() {
                h.extend(self.block.iter().skip(c).step_by(channels).take(want));
            }
        }
        let mut planar = std::mem::take(&mut self.planar);
        planar.resize_with(converted, Vec::new);
        planar.iter_mut().for_each(|p| p.resize(n, 0.0));
        self.emit(out, n, &mut planar);
        for (c, plane) in planar.iter().enumerate() {
            for (x, v) in dst.iter_mut().skip(c).step_by(channels).zip(plane) {
                *x = *v;
            }
        }
        self.planar = planar;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sine at `hz`, sampled at `rate`, from absolute frame `start`; logs every pull.
    fn sine(hz: f64, rate: u32, pulls: &mut Vec<(i64, usize)>) -> impl FnMut(i64, usize) -> Vec<Vec<f32>> + '_ {
        move |start, frames| {
            pulls.push((start, frames));
            let ch: Vec<f32> = (0..frames).map(|i| (2.0 * std::f64::consts::PI * hz * (start + i as i64) as f64 / rate as f64).sin() as f32).collect();
            vec![ch.clone(), ch]
        }
    }

    fn convert(from: u32, to: u32, blocks: &[usize], total: usize) -> (Vec<f32>, Vec<(i64, usize)>) {
        let mut r = StreamResampler::new(from, to);
        let mut pulls = Vec::new();
        let mut out = Vec::new();
        let mut pos = 0i64;
        let mut k = 0;
        while (pos as usize) < total {
            let n = blocks[k % blocks.len()].min(total - pos as usize);
            let b = r.process(pos, n, sine(1000.0, from, &mut pulls));
            assert_eq!(b.len(), 2);
            assert!(b.iter().all(|c| c.len() == n));
            out.extend_from_slice(&b[0]);
            pos += n as i64;
            k += 1;
        }
        (out, pulls)
    }

    #[test]
    fn output_is_the_same_however_the_stream_is_cut() {
        for (from, to) in [(48_000, 44_100), (44_100, 48_000), (48_000, 96_000), (96_000, 48_000)] {
            let (whole, _) = convert(from, to, &[20_000], 20_000);
            for blocks in [&[512][..], &[333], &[1, 7, 512, 64]] {
                let (cut, _) = convert(from, to, blocks, 20_000);
                assert_eq!(cut, whole, "{from}→{to} in blocks {blocks:?}");
            }
        }
    }

    /// Every block, wherever it starts, is what the kernel gives sample by sample at the absolute
    /// output frames over the whole source.
    #[test]
    fn streamed_output_is_bit_identical_to_the_kernel_per_sample() {
        for (from, to) in
            [(48_000, 44_100), (44_100, 48_000), (96_000, 48_000), (48_000, 48_000), (48_000, 96_000), (44_100, 22_050), (7, 384_000), (176_400, 1_001)]
        {
            let kernel = SincKernel::shared(from, to);
            let reach = kernel.reach() as i64;
            let mut r = StreamResampler::new(from, to);
            let mut k = 0;
            for start in [0i64, -5_000, 1_000_000_007, -3, i64::MAX / 2_000_000] {
                let mut pos = start;
                for _ in 0..12 {
                    let n = [1, 7, 333, 512, 64][k % 5];
                    k += 1;
                    let mut pulls = Vec::new();
                    let got = r.process(pos, n, sine(440.0, from, &mut pulls));
                    let want: Vec<u32> = (pos..pos + n as i64)
                        .map(|o| {
                            let (s, phase) = kernel.position(o);
                            let window = &sine(440.0, from, &mut Vec::new())(s - reach, 2 * reach as usize + 1)[0];
                            kernel.sample(window, s - reach, s, phase).to_bits()
                        })
                        .collect();
                    assert_eq!(got[1].iter().map(|v| v.to_bits()).collect::<Vec<_>>(), want, "{from}→{to} at {pos} + {n}");
                    pos += n as i64;
                }
            }
        }
    }

    #[test]
    fn interleaved_output_is_the_planar_output_also_on_a_device_with_very_many_channels() {
        for channels in [1, 2, 6, 100] {
            let (mut planar, mut interleaved) = (StreamResampler::new(48_000, 44_100), StreamResampler::new(48_000, 44_100));
            for block in 0..4i64 {
                let want = planar.process(block * 300, 300, sine(440.0, 48_000, &mut Vec::new())).swap_remove(1);
                let mut got = vec![9.0f32; 300 * channels];
                interleaved.process_interleaved(block * 300, &mut got, channels, |start, dst| {
                    let src = sine(440.0, 48_000, &mut Vec::new())(start, dst.len() / channels).swap_remove(1);
                    for (frame, x) in dst.chunks_mut(channels).zip(src) {
                        frame.fill(x);
                    }
                });
                for (frame, x) in got.chunks(channels).zip(&want) {
                    assert!(frame.iter().take(MAX_CHANNELS).all(|v| v == x) && frame.iter().skip(MAX_CHANNELS).all(|v| *v == 0.0), "{channels} channels");
                }
            }
        }
    }

    #[test]
    fn a_tone_converts_to_the_same_tone() {
        // 1 kHz at 48 kHz played on a 44.1 kHz device: the ideal tone, with no delay
        let (from, to) = (48_000u32, 44_100u32);
        let (out, _) = convert(from, to, &[512], 20_000);
        for (o, x) in out.iter().enumerate() {
            let want = (2.0 * std::f64::consts::PI * 1000.0 * o as f64 / to as f64).sin() as f32;
            assert!((x - want).abs() < 1e-4, "frame {o}: {x} vs {want}");
        }
    }

    #[test]
    fn the_source_is_pulled_as_one_continuous_stream() {
        for (from, to) in [(48_000, 44_100), (44_100, 48_000)] {
            let (_, pulls) = convert(from, to, &[512, 333], 20_000);
            for w in pulls.windows(2) {
                assert_eq!(w[0].0 + w[0].1 as i64, w[1].0, "{from}→{to}: {:?} then {:?}", w[0], w[1]);
            }
        }
    }

    #[test]
    fn a_seek_starts_afresh_and_hostile_input_stays_finite() {
        let mut r = StreamResampler::new(48_000, 44_100);
        let mut pulls = Vec::new();
        let _ = r.process(0, 512, sine(1000.0, 48_000, &mut pulls));
        let _ = r.process(1_000_000, 512, sine(1000.0, 48_000, &mut pulls));
        let reach = SincKernel::shared(48_000, 44_100).reach() as i64;
        assert_eq!(pulls.last().map(|p| p.0), Some(1_000_000 * 48_000 / 44_100 - reach));
        // a mixer returning too few channels and samples, and zero rates
        let mut r = StreamResampler::new(0, 0);
        let b = r.process(5, 64, |_, _| vec![vec![1.0; 3]]);
        assert_eq!(b.len(), 1);
        assert!(b[0].iter().all(|x| x.is_finite()));
        assert!(r.process(0, 0, |_, _| Vec::new()).iter().all(Vec::is_empty));
    }
}
