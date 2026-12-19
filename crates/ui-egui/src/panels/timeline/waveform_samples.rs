//! The samples themselves, for a waveform zoomed in until a column covers fewer of them than one peak holds.
//!
//! The samples are read a block at a time in the background, only where a clip is on screen, and the blocks looked at
//! least recently are dropped over [`BUDGET`]. A column whose block is not read yet is drawn from the peaks.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::Mutex;

use craft::host::queue::Priority;

use super::waveforms::{Lane, Repaint};
use super::{FilmcraftApp, ItemId, PeakKey};

/// The samples show once a column covers less than this many seconds: half a peak.
pub(super) const CLOSE: f64 = 128.0 / 48_000.0;
/// Samples of a channel in one block.
const BLOCK: i64 = 32_768;
/// The most bytes of samples kept, besides those the last passes showed.
const BUDGET: usize = 128 << 20;
/// Passes after which a block nothing asked for again counts as out of sight.
const STALE: u64 = 8;

/// A block of samples: the stream, what it was read from (the content key of a nested sequence's sound, the pool's
/// picture key of media, which moves when the item is relinked or its source replaced), and the block's index.
type BlockKey = (PeakKey, u64, i64);

/// The channels of one block, each with the next block's first sample at its end, so a line runs on between blocks. No
/// channels when the read failed.
type Block = Vec<Vec<f32>>;

#[derive(Default)]
pub(super) struct SampleCache {
    shown: HashMap<BlockKey, Block>,
    /// The pass each block was last asked for in.
    asked: Mutex<HashMap<BlockKey, u64>>,
    pass: u64,
    lane: Lane<BlockKey, Block>,
}

/// The samples of one audio stream, at its own rate.
#[derive(Clone, Copy)]
pub(super) struct Samples<'a> {
    cache: &'a SampleCache,
    stream: PeakKey,
    content: u64,
    rate: f64,
}

impl SampleCache {
    /// Takes the finished blocks, and drops those out of sight: the waiting reads, and over the budget the blocks, the
    /// longest unseen first. Once per pass before the Timeline is shown.
    pub(super) fn pump(&mut self, ctx: &egui::Context) {
        self.pump_to(ctx, BUDGET);
    }

    fn pump_to(&mut self, ctx: &egui::Context, budget: usize) {
        self.pass += 1;
        let SampleCache { shown, asked, pass, lane } = self;
        let Some(queue) = lane.ready(ctx) else { return };
        // without threads (wasm32) the queue runs nothing by itself: one job a pass
        #[cfg(target_arch = "wasm32")]
        queue.run_inline(1);
        let asked = asked.get_mut().unwrap_or_else(|e| e.into_inner());
        let unseen = |asked: &HashMap<BlockKey, u64>, key: &BlockKey| *pass - asked.get(key).copied().unwrap_or(0);
        queue.reprioritize(|key, priority| (unseen(asked, key) <= STALE).then_some(priority));
        while let Some(done) = queue.try_recv() {
            shown.insert(done.key, done.result);
        }
        let mut bytes: usize = shown.values().map(bytes_of).sum();
        if bytes > budget {
            let mut out: Vec<(u64, BlockKey)> = shown.keys().map(|key| (unseen(asked, key), *key)).filter(|(age, _)| *age > STALE).collect();
            out.sort_unstable_by_key(|(age, _)| std::cmp::Reverse(*age));
            for (_, key) in out {
                if bytes <= budget {
                    break;
                }
                bytes -= shown.remove(&key).as_ref().map_or(0, bytes_of);
            }
        }
        asked.retain(|key, _| shown.contains_key(key) || queue.contains(key));
    }

    /// Drops one item's samples and the reads still under way.
    pub(super) fn forget(&mut self, item: ItemId) {
        if let Some(queue) = self.lane.existing() {
            queue.reprioritize(|key, priority| (key.0.0 != item).then_some(priority));
            while let Some(done) = queue.try_recv() {
                if done.key.0.0 != item {
                    self.shown.insert(done.key, done.result);
                }
            }
        }
        self.shown.retain(|key, _| key.0.0 != item);
    }

    /// The samples of audio stream `stream` of `item`, reading in the background those of `seconds` (media time) that
    /// are not here yet. `ctx` is what a finished read wakes. `None` for an item without that stream.
    pub(super) fn request(&self, app: &FilmcraftApp, ctx: &egui::Context, item: ItemId, stream: usize, seconds: RangeInclusive<f64>) -> Option<Samples<'_>> {
        let project = &app.session.project;
        let sequence = project.sequence(item);
        let (stream, content, rate, duration) = match sequence {
            Some(seq) => ((item, 0), app.tl.peaks.sequence_content(app, item), seq.settings.sample_rate, seq.duration()),
            None => {
                let media = project.resolve_media(item)?.1;
                let read_from = app.session.media.picture_key(project, item).unwrap_or(0);
                ((item, stream), read_from, media.info.audio_streams.get(stream)?.sample_rate, media.info.duration)
            }
        };
        let samples = Samples { cache: self, stream, content, rate: f64::from(rate.max(1)) };
        let queue = self.lane.existing()?;
        let block_of = |s: f64| (s * samples.rate) as i64 / BLOCK;
        let last = block_of(duration.seconds());
        for index in block_of(seconds.start().max(0.0))..=block_of(seconds.end().max(0.0)).min(last) {
            let key = (stream, content, index);
            self.asked.lock().unwrap_or_else(|e| e.into_inner()).insert(key, self.pass);
            if self.shown.contains_key(&key) || queue.contains(&key) {
                continue;
            }
            let (start, frames) = (index * BLOCK, BLOCK as usize + 1);
            let wake = Repaint::of(ctx);
            if sequence.is_some() {
                let project = project.clone();
                let provider = app.session.media.provider(project.clone(), app.session.services.clone());
                queue.submit(key, Priority::VISIBLE, move |_| {
                    let _wake = wake;
                    project
                        .sequence(item)
                        .map(|seq| filmcraft_render::audio::mix_sequence(&project, seq, start, frames, &provider).channels)
                        .unwrap_or_default()
                });
            } else if let Some(src) = app.session.source(item) {
                queue.submit(key, Priority::VISIBLE, move |_| {
                    let _wake = wake;
                    src.audio_stream(stream.1, start, frames, rate).map(|buf| buf.channels).unwrap_or_default()
                });
            }
        }
        Some(samples)
    }
}

fn bytes_of(block: &Block) -> usize {
    block.iter().map(|channel| size_of_val(&channel[..])).sum()
}

impl Samples<'_> {
    /// The lowest and highest the sound goes between the media times `from` and `to` (either way round), averaged over
    /// the channels. Between two samples it runs straight from one to the other, so one column ends where the next
    /// begins. `None` while a block it needs is not read, and before or after the sound.
    pub(super) fn span(&self, from: f64, to: f64) -> Option<(f32, f32)> {
        let (from, to) = (from.min(to) * self.rate, from.max(to) * self.rate);
        if from < 0.0 {
            return None;
        }
        let blocks = (from as i64 / BLOCK)..=(to as i64 / BLOCK);
        let block = |index: i64| self.cache.shown.get(&(self.stream, self.content, index)).filter(|block| !block.is_empty());
        let channels = block(*blocks.start())?.len();
        let (mut low, mut high) = (0.0, 0.0);
        for c in 0..channels {
            let (mut lo, mut hi) = (f32::MAX, f32::MIN);
            for index in blocks.clone() {
                let samples = block(index)?.get(c)?;
                let head = (index * BLOCK) as f64;
                let (a, b) = ((from - head).max(0.0), (to - head).min(BLOCK as f64));
                // the line's height at both ends, and every sample between them
                let at = |p: f64| {
                    let v = *samples.get(p as usize)?;
                    Some(v + (samples.get(p as usize + 1).copied().unwrap_or(v) - v) * p.fract() as f32)
                };
                let inside = samples.get(a.ceil() as usize..=b.floor() as usize).unwrap_or_default();
                for v in inside.iter().copied().chain([at(a)?, at(b)?]) {
                    (lo, hi) = (lo.min(v), hi.max(v));
                }
            }
            (low, high) = (low + lo, high + hi);
        }
        Some((low / channels as f32, high / channels as f32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: PeakKey = (ItemId(3), 0);

    /// A cache holding `blocks` blocks of a mono or stereo sound at 48 kHz, sample `i` of channel `c` being
    /// `sound(c, i)`.
    fn cache(channels: usize, blocks: i64, sound: impl Fn(usize, i64) -> f32) -> SampleCache {
        let mut cache = SampleCache::default();
        for b in 0..blocks {
            let block = (0..channels).map(|c| (b * BLOCK..=(b + 1) * BLOCK).map(|i| sound(c, i)).collect()).collect();
            cache.shown.insert((STREAM, 0, b), block);
        }
        cache
    }

    fn samples(cache: &SampleCache) -> Samples<'_> {
        Samples { cache, stream: STREAM, content: 0, rate: 48_000.0 }
    }

    fn near(got: Option<(f32, f32)>, want: (f32, f32)) {
        let (lo, hi) = got.expect("the samples are here");
        assert!((lo - want.0).abs() < 1e-3 && (hi - want.1).abs() < 1e-3, "{:?} and not {want:?}", (lo, hi));
    }

    const AT: f64 = 1.0 / 48_000.0;

    #[test]
    fn a_span_holds_the_lowest_and_highest_sample_in_it() {
        let cache = cache(1, 1, |_, i| match i {
            10 => 0.9,
            12 => -0.7,
            _ => 0.1,
        });
        let s = samples(&cache);
        near(s.span(8.0 * AT, 14.0 * AT), (-0.7, 0.9));
        near(s.span(14.0 * AT, 8.0 * AT), (-0.7, 0.9));
        near(s.span(20.0 * AT, 30.0 * AT), (0.1, 0.1));
    }

    /// Closer than a sample a column, the line runs straight from each sample to the next.
    #[test]
    fn a_span_narrower_than_a_sample_lies_on_the_line_between_two() {
        let cache = cache(1, 1, |_, i| if i % 2 == 0 { 0.0 } else { 0.8 });
        let s = samples(&cache);
        near(s.span(4.25 * AT, 4.5 * AT), (0.2, 0.4));
        near(s.span(5.5 * AT, 5.75 * AT), (0.2, 0.4));
    }

    #[test]
    fn a_span_runs_on_from_one_block_into_the_next() {
        let cache = cache(1, 2, |_, i| if i == BLOCK { 1.0 } else { 0.0 });
        let s = samples(&cache);
        let edge = BLOCK as f64;
        near(s.span((edge - 0.5) * AT, (edge - 0.25) * AT), (0.5, 0.75));
        near(s.span((edge - 2.0) * AT, (edge + 2.0) * AT), (0.0, 1.0));
        near(s.span((edge + 0.25) * AT, (edge + 0.5) * AT), (0.5, 0.75));
    }

    #[test]
    fn a_span_averages_the_channels() {
        let cache = cache(2, 1, |c, _| if c == 0 { 0.8 } else { -0.2 });
        near(samples(&cache).span(0.0, 10.0 * AT), (0.3, 0.3));
    }

    #[test]
    fn a_span_without_its_samples_is_left_to_the_peaks() {
        let mut cache = cache(1, 1, |_, _| 0.5);
        cache.shown.insert((STREAM, 0, 1), Vec::new());
        let s = samples(&cache);
        let edge = BLOCK as f64 * AT;
        assert_eq!(s.span(edge + 4.0 * AT, edge + 8.0 * AT), None, "a block that could not be read");
        assert_eq!(s.span(5.0 * edge, 5.0 * edge + AT), None, "a block that is not read yet");
        assert_eq!(s.span(-8.0 * AT, -4.0 * AT), None, "before the sound");
    }

    /// Over the budget the blocks longest out of sight go first; those on screen stay, however many they are.
    #[test]
    fn blocks_out_of_sight_are_dropped_over_the_budget() {
        let ctx = egui::Context::default();
        craft::host::Host::builder(craft::host::AppInfo { id: "filmcraft", name: "FilmCraft", version: "0" })
            .jobs(std::sync::Arc::new(craft::host::InlineJobs))
            .install(&ctx);
        let mut cache = cache(1, 4, |_, _| 0.5);
        let one = bytes_of(&cache.shown[&(STREAM, 0, 0)]);
        for b in 0..4 {
            cache.asked.get_mut().unwrap().insert((STREAM, 0, b), [0, 1, 20, 20][b as usize]);
        }
        cache.pass = 19;
        cache.pump_to(&ctx, 3 * one);
        let mut left: Vec<i64> = cache.shown.keys().map(|key| key.2).collect();
        left.sort_unstable();
        assert_eq!(left, [1, 2, 3], "the longest unseen block goes first");
        cache.pump_to(&ctx, 0);
        let mut left: Vec<i64> = cache.shown.keys().map(|key| key.2).collect();
        left.sort_unstable();
        assert_eq!(left, [2, 3], "what is on screen stays");
    }
}
