//! Time interpolation on a made film ([`filmcraft_testkit::film`]): a clip of one frame rate in a
//! sequence of another, shown as the monitor plans it (full, half and quarter size) and as an
//! export renders it. The processor draws every picture here; the graphics chip is not run.
//!
//! Each test is one limit. Run one with `--nocapture` to read what was measured. A test whose name
//! begins with `today` holds a limit that is not met yet and says what will meet it: turn its
//! assertion round in the change that does.
//!
//! The pictures are 1920×1080, except where only the choice of pictures and their shares are
//! looked at.

use super::*;
use TimeInterpolation::{FrameBlending as Blending, FrameSampling as Sampling, OpticalFlow as Flow};
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::{Generator, MediaSource};
use filmcraft_project::{Label, MediaClip, MediaRef, SequenceSettings, TimeInterpolation, TrackKind};
use filmcraft_testkit::film::{BITS, Film, Grey, Part, Take, pulse, swing, unevenness};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};
use rayon::prelude::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// The made film as a file: its pictures at a constant rate, or at the times given.
struct FilmSource {
    info: filmcraft_media::MediaInfo,
    film: Film,
    rate: FrameRate,
    times: Option<Vec<Tick>>,
    drawn: Mutex<HashMap<usize, Arc<VideoFrame>>>,
    /// The numbers of the pictures asked for.
    asked: Mutex<Vec<usize>>,
}

impl FilmSource {
    fn picture_at(&self, t: Tick) -> usize {
        match &self.times {
            Some(times) => times.partition_point(|p| *p <= t).saturating_sub(1),
            None => self.rate.frame_at(t).max(0) as usize,
        }
    }

    fn seconds_of(&self, n: usize) -> f64 {
        let at = match &self.times {
            Some(times) => times.get(n).copied().unwrap_or_default(),
            None => self.rate.tick_of(n as i64),
        };
        at.0 as f64 / TICKS_PER_SECOND as f64
    }
}

fn draw(film: Film, seconds: f64, number: usize) -> Vec<u8> {
    let mut data = vec![0; film.width * film.height * 4];
    data.par_chunks_mut(film.width * 4).enumerate().for_each(|(y, row)| film.row(seconds, number as u32, y, row));
    data
}

impl MediaSource for FilmSource {
    fn info(&self) -> &filmcraft_media::MediaInfo {
        &self.info
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        let n = self.picture_at(req.time);
        self.asked.lock().unwrap().push(n);
        if let Some(f) = self.drawn.lock().unwrap().get(&n) {
            return Ok(Arc::clone(f));
        }
        let data = draw(self.film, self.seconds_of(n), n);
        let frame = Arc::new(VideoFrame::rgba8(self.film.width as u32, self.film.height as u32, data));
        self.drawn.lock().unwrap().insert(n, Arc::clone(&frame));
        Ok(frame)
    }
    fn audio(&self, _start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<filmcraft_frame::AudioBuffer> {
        Ok(filmcraft_frame::AudioBuffer::silence(sample_rate, 2, frames))
    }
}

/// How a picture is made.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    /// The monitor's plan at a size, drawn by the processor.
    Preview(f32),
    /// The processor's renderer, which an export uses.
    Processor,
}

struct Rig {
    project: Project,
    sources: SourceMap,
    seq: ItemId,
    seq_rate: FrameRate,
    clip: filmcraft_project::ClipId,
    source: Arc<FilmSource>,
}

struct Setup {
    film: Film,
    rate: FrameRate,
    seq_rate: FrameRate,
    times: Option<Vec<Tick>>,
}

impl Setup {
    fn new(rate: FrameRate, seq_rate: FrameRate) -> Self {
        Self { film: Film::new(1920, 1080, Take::Plain), rate, seq_rate, times: None }
    }
    fn size(mut self, width: usize, height: usize) -> Self {
        (self.film.width, self.film.height) = (width, height);
        self
    }
    fn take(mut self, take: Take) -> Self {
        self.film.take = take;
        self
    }

    /// A sequence of the film's size holding one clip of the pictures `range` of the film.
    fn rig_of(self, range: std::ops::Range<i64>) -> Rig {
        let (w, h) = (self.film.width as u32, self.film.height as u32);
        let generator = GeneratorSource::new(Generator::ColorMatte { color: [0.0; 4] }, w, h, self.rate, Tick(20 * TICKS_PER_SECOND));
        let info = generator.info().clone();
        let mut project = Project::new("film");
        let item = project.add_item(
            "film",
            Label::Iris,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(generator.generator.clone()),
                info: info.clone(),
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: None,
                last_read: None,
            })),
            None,
        );
        let source = Arc::new(FilmSource { info, film: self.film, rate: self.rate, times: self.times, drawn: Default::default(), asked: Default::default() });
        let mut sources = SourceMap::default();
        sources.0.insert(item, source.clone() as SharedSource);
        let settings = SequenceSettings { width: w, height: h, frame_rate: self.seq_rate, ..Default::default() };
        let seq = project.new_sequence("s", settings, 1, 0, None);
        let from = self.rate.tick_of(range.start);
        let span = TimeRange::new(from, self.rate.tick_of(range.end) - from);
        let track_item = project.make_track_item(item, TrackKind::Video, Tick::ZERO, span, self.rate).unwrap();
        let clip = track_item.id;
        project.sequence_mut(seq).unwrap().video_tracks[0].items.push(track_item);
        Rig { project, sources, seq, seq_rate: self.seq_rate, clip, source }
    }

    fn rig(self) -> Rig {
        let end = (self.rate.as_f64() * 6.0) as i64;
        self.rig_of(0..end)
    }
}

impl Rig {
    fn with(&mut self, method: TimeInterpolation) {
        self.project.sequence_mut(self.seq).unwrap().find_item_mut(self.clip).unwrap().1.time_interpolation = method;
    }

    fn picture(&self, k: i64, way: Way) -> Image {
        let t = self.seq_rate.tick_of(k);
        let scale = match way {
            Way::Preview(s) => s,
            _ => 1.0,
        };
        let opts = RenderOptions { scale, ..Default::default() };
        match way {
            Way::Preview(_) => plan::execute_cpu(&plan::plan_frame(&self.project, self.seq, t, opts, plan::DeviceCaps::ALL, &self.sources)),
            Way::Processor => render_sequence(&self.project, self.seq, t, opts, &self.sources),
        }
    }

    /// The numbers of the film's pictures that frame `k` reads, without repeats.
    fn reads(&self, k: i64, way: Way) -> Vec<usize> {
        self.source.asked.lock().unwrap().clear();
        let t = self.seq_rate.tick_of(k);
        let opts = RenderOptions::default();
        match way {
            // the plan alone: the pictures it hands to the graphics chip
            Way::Preview(_) => drop(plan::plan_frame(&self.project, self.seq, t, opts, plan::DeviceCaps::ALL, &self.sources)),
            _ => drop(self.picture(k, way)),
        }
        let mut asked = self.source.asked.lock().unwrap().clone();
        asked.dedup();
        asked
    }

    /// The film's picture `n` itself, as it is on a screen.
    fn whole(&self, n: usize) -> Grey {
        truth(self.source.film, self.source.seconds_of(n))
    }
}

/// The right picture of the moment `seconds`.
fn truth(film: Film, seconds: f64) -> Grey {
    let data = draw(film, seconds, 0);
    Grey { w: film.width, h: film.height, px: data.as_chunks::<4>().0.iter().map(|p| f32::from(p[0])).collect() }
}

fn screen(linear: f32) -> f32 {
    let v = linear.clamp(0.0, 1.0);
    255.0 * if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

fn grey(img: &Image) -> Grey {
    Grey { w: img.w, h: img.h, px: img.px.as_chunks::<4>().0.iter().map(|p| screen(p[0])).collect() }
}

/// `img` box-reduced by `n` in linear light, as a smaller decode is.
fn reduced(img: &Image, n: usize) -> Image {
    let mut out = Image::new(img.w / n, img.h / n);
    for y in 0..out.h {
        for x in 0..out.w {
            for c in 0..4 {
                let mut sum = 0.0;
                for dy in 0..n {
                    for dx in 0..n {
                        sum += img.px[((y * n + dy) * img.w + x * n + dx) * 4 + c];
                    }
                }
                out.px[(y * out.w + x) * 4 + c] = sum / (n * n) as f32;
            }
        }
    }
    out
}

/// The number's blocks of a picture, each 0 (black) to 1 (white) in linear light.
fn blocks(rig: &Rig, img: &Image) -> [f32; BITS] {
    std::array::from_fn(|bit| {
        let (x, y) = rig.source.film.block(bit);
        let (x, y) = (x * img.w / rig.source.film.width, y * img.h / rig.source.film.height);
        img.get(x, y)[0]
    })
}

/// The share of picture `b` in a mix of pictures `a` and `b`, from a block of the number that differs.
fn share(rig: &Rig, img: &Image, a: usize, b: usize) -> f64 {
    let bit = (a ^ b).trailing_zeros() as usize;
    let v = f64::from(blocks(rig, img)[bit]);
    if (a >> bit) & 1 == 0 { v } else { 1.0 - v }
}

fn seconds(t: Tick) -> f64 {
    t.0 as f64 / TICKS_PER_SECOND as f64
}

/// Where frame `k` falls in the film, in pictures of it: the whole part and the rest.
fn position(k: i64, rate: FrameRate, seq_rate: FrameRate) -> (usize, f64) {
    let (num, den) = (k * rate.num * seq_rate.den, rate.den * seq_rate.num);
    ((num / den) as usize, (num % den) as f64 / den as f64)
}

// ---------- the four pairs, measured once

const PAIRS: [(&str, FrameRate, FrameRate, i64, i64); 4] = [
    ("30 in 25", FrameRate::FPS_30, FrameRate::FPS_25, 5, 15),
    ("23.976 in 25", FrameRate::FPS_23_976, FrameRate::FPS_25, 1, 25),
    ("60 in 25", FrameRate::FPS_60, FrameRate::FPS_25, 5, 15),
    ("25 in 30", FrameRate::FPS_25, FrameRate::FPS_30, 6, 18),
];

/// One method on one pair, over its frames.
struct Measured {
    /// Unevenness of the measured step.
    steps: f64,
    /// Each frame's edge strength as a share of the right picture's.
    edges: Vec<f64>,
    /// Mean likeness to the right picture over the frames that fall between two pictures.
    likeness: f64,
    text: f64,
    /// As `text`, over the pixels the ink of the text is on and no others.
    ink: f64,
}

struct PairRun {
    sampling: Measured,
    blending: Measured,
    flow: Measured,
}

fn ink_likeness(film: Film, got: &Grey, right: &Grey) -> f64 {
    let (mut sum, mut n) = (0.0, 0usize);
    for y in 0..film.height {
        for x in 0..film.width {
            if film.on_text(x, y) {
                let i = y * film.width + x;
                sum += f64::from(got.px[i] - right.px[i]).powi(2);
                n += 1;
            }
        }
    }
    let mse = sum / n.max(1) as f64;
    if mse <= 0.0 { 99.0 } else { (10.0 * (255.0f64 * 255.0 / mse).log10()).min(99.0) }
}

// Slow for a unit test (seconds): every method draws 1920x1080 pictures, as edge strength and fixed text are only
// measured at full size. The tests that read one pair share a run where they share a process.
fn measure(pair: usize) -> &'static PairRun {
    static RUNS: [OnceLock<PairRun>; 4] = [const { OnceLock::new() }; 4];
    RUNS[pair].get_or_init(|| {
        let (name, rate, seq_rate, first, last) = PAIRS[pair];
        let mut rig = Setup::new(rate, seq_rate).rig();
        let film = rig.source.film;
        let right: Vec<Grey> = (first..=last).map(|k| truth(film, seq_rate.tick_of(k).0 as f64 / TICKS_PER_SECOND as f64)).collect();
        let mut run = |method: TimeInterpolation| {
            rig.with(method);
            let got: Vec<Grey> = (first..=last).map(|k| grey(&rig.picture(k, Way::Processor))).collect();
            let steps: Vec<f64> = got.windows(2).map(|w| w[1].step_from(&w[0])).collect();
            let between: Vec<usize> = (0..got.len()).filter(|i| position(first + *i as i64, rate, seq_rate).1 > 0.0).collect();
            let mean = |part| between.iter().map(|i| got[*i].likeness(&right[*i], part)).sum::<f64>() / between.len().max(1) as f64;
            let ink = between.iter().map(|i| ink_likeness(film, &got[*i], &right[*i])).sum::<f64>() / between.len().max(1) as f64;
            let m = Measured {
                ink,
                steps: unevenness(&steps),
                edges: got.iter().zip(&right).map(|(g, t)| g.edges() / t.edges()).collect(),
                likeness: mean(Part::Picture),
                text: mean(Part::Text),
            };
            let low = m.edges.iter().copied().fold(f64::INFINITY, f64::min);
            println!(
                "{name}, {method:?}: edges by frame {:?}, ink {:.1} dB, steps {:?}, unevenness {:.3}, edges lowest {:.1} %, swing {:.1} %, 5 Hz {:.1} %, likeness {:.1} dB, text {:.1} dB",
                m.edges.iter().map(|e| (e * 1000.0).round() / 10.0).collect::<Vec<_>>(),
                m.ink,
                steps.iter().map(|s| (s * 10.0).round() / 10.0).collect::<Vec<_>>(),
                m.steps,
                low * 100.0,
                swing(&m.edges) * 100.0,
                pulse(&m.edges, seq_rate.as_f64(), 5.0) * 100.0,
                m.likeness,
                m.text
            );
            m
        };
        PairRun { sampling: run(Sampling), blending: run(Blending), flow: run(Flow) }
    })
}

// ---------- the rows

/// The step is found by matching the sliding texture. A blend of two pictures also reads as even
/// by it, so this row tells made frames from whole ones; the edge and likeness rows tell them from
/// blends.
#[test]
fn optical_flow_moves_every_pair_evenly_where_whole_frames_do_not() {
    for (pair, (name, ..)) in PAIRS.iter().enumerate() {
        let run = measure(pair);
        assert!(run.flow.steps <= 0.10, "{name}: {}", run.flow.steps);
        assert!(run.sampling.steps > 0.10, "control, {name}: whole frames are uneven, {}", run.sampling.steps);
    }
}

#[test]
fn optical_flow_keeps_the_edges_that_blending_loses() {
    for (pair, (name, ..)) in PAIRS.iter().enumerate() {
        let run = measure(pair);
        let low = |m: &Measured| m.edges.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(low(&run.flow) >= 0.93, "{name}: {}", low(&run.flow));
        // 60 in 25 mixes pictures 5 pixels apart, which blurs too little to serve as the control
        if *name != "60 in 25" {
            assert!(low(&run.blending) < 0.93, "control, {name}: blending, {}", low(&run.blending));
        }
    }
}

#[test]
fn the_edges_of_optical_flow_swing_little_for_30_and_60_in_25() {
    for pair in [0, 2] {
        let run = measure(pair);
        assert!(swing(&run.flow.edges) <= 0.07, "{}: {}", PAIRS[pair].0, swing(&run.flow.edges));
    }
    let run = measure(0);
    assert!(swing(&run.blending.edges) > 0.07, "control: blending pumps, {}", swing(&run.blending.edges));
}

/// The made frames of these two pairs have more edge than the right picture, not less (rough
/// patches beside what moves past something else). A change to [`flow`] would meet this.
#[test]
fn today_the_edges_of_optical_flow_swing_past_the_limit_for_23_976_in_25_and_25_in_30() {
    for pair in [1, 3] {
        let run = measure(pair);
        let got = swing(&run.flow.edges);
        assert!(got > 0.07, "{}: met now, move it to the test above: {got}", PAIRS[pair].0);
        assert!(got < swing(&run.blending.edges), "{}: still steadier than blending, {got}", PAIRS[pair].0);
        assert!(run.flow.edges.iter().any(|e| *e > 1.05), "{}: the swing is upwards", PAIRS[pair].0);
    }
}

#[test]
fn optical_flow_is_nearer_the_right_picture_than_blending_and_whole_frames() {
    for (pair, (name, ..)) in PAIRS.iter().enumerate() {
        let run = measure(pair);
        assert!(run.flow.likeness >= run.blending.likeness + 1.5, "{name}: {} and {}", run.flow.likeness, run.blending.likeness);
        assert!(run.flow.likeness >= run.sampling.likeness + 5.0, "{name}: {} and {}", run.flow.likeness, run.sampling.likeness);
    }
}

#[test]
fn optical_flow_does_not_harm_fixed_text_over_a_moving_picture() {
    for (pair, (name, ..)) in PAIRS.iter().enumerate() {
        let run = measure(pair);
        assert!(run.flow.text >= run.sampling.text - 0.5, "{name}, the text's box: {} and {}", run.flow.text, run.sampling.text);
        assert!(run.flow.ink >= run.sampling.ink - 0.5, "{name}, the ink alone: {} and {}", run.flow.ink, run.sampling.ink);
    }
}

#[test]
fn blending_mixes_the_two_pictures_round_the_moment_at_every_size() {
    for (name, rate, seq_rate, first, _) in PAIRS {
        let mut rig = Setup::new(rate, seq_rate).rig();
        rig.with(Blending);
        for k in first..first + 6 {
            let (a, part) = position(k, rate, seq_rate);
            let want = if part > 0.0 { vec![a, a + 1] } else { vec![a] };
            for way in [Way::Preview(1.0), Way::Processor] {
                assert_eq!(rig.reads(k, way), want, "{name}, frame {k}, {way:?}");
            }
            if part == 0.0 {
                continue;
            }
            for way in [Way::Preview(1.0), Way::Preview(0.5), Way::Preview(0.25), Way::Processor] {
                let got = share(&rig, &rig.picture(k, way), a, a + 1);
                assert!((got - part).abs() <= 0.01, "{name}, frame {k}, {way:?}: {got} for {part}");
            }
        }
    }
}

#[test]
fn the_monitor_and_an_export_make_the_same_picture_and_smaller_sizes_stay_like_it() {
    for (name, rate, seq_rate, ..) in [PAIRS[0], PAIRS[1]] {
        let mut rig = Setup::new(rate, seq_rate).rig();
        for method in [Sampling, Blending, Flow] {
            rig.with(method);
            for k in [6, 8] {
                let full = rig.picture(k, Way::Processor);
                for way in [Way::Preview(1.0), Way::Processor] {
                    let other = rig.picture(k, way);
                    let worst = full.px.iter().zip(&other.px).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                    assert!((other.w, other.h) == (full.w, full.h) && worst < 1e-5, "{name} {method:?} frame {k} {way:?}: {worst}");
                }
                for (scale, n) in [(0.5, 2), (0.25, 4)] {
                    let small = grey(&rig.picture(k, Way::Preview(scale)));
                    let got = small.likeness(&grey(&reduced(&full, n)), Part::Picture);
                    println!("{name}, {method:?}, frame {k}, size 1/{n}: {got:.1} dB like the full picture reduced");
                    assert!(got >= 30.0, "{name} {method:?} frame {k} at 1/{n}: {got}");
                }
            }
        }
    }
}

/// Every pair of 16 films (nine rates and seven as phones write them, with uneven picture times) and
/// seven sequence rates: a clip without time interpolation shows the last picture that has started.
#[test]
fn whole_frames_are_the_last_picture_that_has_started_for_every_pair() {
    let line = [FrameRate::FPS_23_976, FrameRate::FPS_24, FrameRate::FPS_25, FrameRate::FPS_29_97, FrameRate::FPS_30, FrameRate::FPS_50, FrameRate::FPS_60];
    let mut films: Vec<(FrameRate, Option<(i64, Vec<i64>)>)> =
        line.iter().copied().chain([FrameRate::FPS_59_94, FrameRate { num: 120, den: 1 }]).map(|r| (r, None)).collect();
    // picture times in units of a clock, five seconds of each
    let uneven = |rate, clock: i64, n: i64, at: &dyn Fn(i64) -> i64| (rate, Some((clock, (0..n).map(at).collect::<Vec<_>>())));
    films.extend([
        uneven(FrameRate::FPS_30, 90_000, 150, &|n| n * 3000 + n * n * 37 % 55),
        uneven(FrameRate::FPS_30, 90_000, 150, &|n| n * 3001 + n * n * 37 % 55),
        uneven(FrameRate::FPS_30, 90_000, 150, &|n| n * 3007 + n * n * 37 % 541),
        uneven(FrameRate::FPS_60, 90_000, 293, &|n| (n + n / 39) * 1500 + n * n * 37 % 31),
        uneven(FrameRate::FPS_60, 90_000, 225, &|n| if n < 150 { n * 1500 } else { 150 * 1500 + (n - 150) * 3000 }),
        uneven(FrameRate::FPS_30, 600, 150, &|n| n * 20),
        uneven(FrameRate::FPS_30, 1000, 150, &|n| (n * 2000 + 30) / 60),
    ]);
    let mut pairs = 0;
    for (rate, times) in &films {
        for seq_rate in line {
            let mut setup = Setup::new(*rate, seq_rate).size(16, 16);
            setup.times = times.as_ref().map(|(clock, t)| t.iter().map(|p| Tick(p * (TICKS_PER_SECOND / clock))).collect());
            let rig = setup.rig();
            for k in 0..5 * seq_rate.num / seq_rate.den {
                let want = match times {
                    None => position(k, *rate, seq_rate).0,
                    Some((clock, t)) => t.partition_point(|p| p * seq_rate.num <= k * seq_rate.den * clock) - 1,
                };
                for way in [Way::Preview(1.0), Way::Processor] {
                    assert_eq!(rig.reads(k, way), [want], "film at {rate:?} (uneven: {}) in {seq_rate:?}, frame {k}, {way:?}", times.is_some());
                }
            }
            pairs += 1;
        }
    }
    assert_eq!(pairs, 112);
}

#[test]
fn a_clip_never_mixes_in_a_picture_from_outside_its_in_and_out() {
    for (name, rate, seq_rate, ..) in PAIRS {
        let mut rig = Setup::new(rate, seq_rate).size(320, 180).rig_of(6..18);
        for method in [Blending, Flow] {
            rig.with(method);
            for reverse in [false, true] {
                rig.project.sequence_mut(rig.seq).unwrap().find_item_mut(rig.clip).unwrap().1.reverse = reverse;
                let frames = (12.0 / rate.as_f64() * seq_rate.as_f64()) as i64;
                let read: Vec<usize> = (0..frames).flat_map(|k| rig.reads(k, Way::Processor)).collect();
                assert!(!read.is_empty() && read.iter().all(|n| (6..18).contains(n)), "{name} {method:?} reversed {reverse}: {read:?}");
            }
        }
    }
}

/// The frame of a 30 fps clip in 25 that lies between pictures `c - 1` and `c`, if one does.
fn frame_across(c: usize) -> Option<i64> {
    (0..40).find(|k| {
        let (a, part) = position(*k, FrameRate::FPS_30, FrameRate::FPS_25);
        a + 1 == c && part > 0.0
    })
}

/// How like the nearer of the two whole pictures `n` and `n + 1` frame `k` is, in decibels.
fn like_a_whole_picture(rig: &Rig, k: i64, n: usize) -> f64 {
    let got = grey(&rig.picture(k, Way::Processor));
    got.likeness(&rig.whole(n), Part::Picture).max(got.likeness(&rig.whole(n + 1), Part::Picture))
}

/// A cut before picture 8, 9, 10 and 11 falls at each place of the five-frame cycle that mixes;
/// before picture 12 it falls on a frame of the sequence.
#[test]
fn today_a_cut_inside_the_clip_is_mixed_until_cuts_are_looked_for() {
    for c in 8..=12usize {
        let at = (c as f64 - 0.5) / 30.0;
        for (what, take) in [("hard cut", Take::HardCut { at }), ("jump cut", Take::JumpCut { at, by: 192.0 })] {
            let mut rig = Setup::new(FrameRate::FPS_30, FrameRate::FPS_25).take(take).rig();
            for method in [Blending, Flow] {
                rig.with(method);
                match frame_across(c) {
                    Some(k) => {
                        let got = like_a_whole_picture(&rig, k, c - 1);
                        println!("{what} before picture {c}, {method:?}: frame {k} is {got:.1} dB like the nearer whole picture");
                        assert!(got < 40.0, "a check for cuts makes this a whole picture: turn the assertion round ({what}, {c}, {method:?}: {got})");
                    }
                    None => assert_eq!(rig.reads(c as i64 * 5 / 6, Way::Processor), [c], "{what} on a frame of the sequence"),
                }
            }
        }
    }
}

#[test]
fn today_the_frames_next_to_a_flash_are_mixed_with_it() {
    for length in [1, 2] {
        let (from, to) = (7.5 / 30.0, (7.5 + f64::from(length)) / 30.0);
        let mut rig = Setup::new(FrameRate::FPS_30, FrameRate::FPS_25).take(Take::Flash { from, to }).rig();
        for method in [Blending, Flow] {
            rig.with(method);
            // the pair that leads into the flash and the pair that leads out of it
            let mut seen = 0;
            for c in [8, 8 + length as usize] {
                let Some(k) = frame_across(c) else { continue };
                let got = like_a_whole_picture(&rig, k, c - 1);
                println!("flash of {length}, {method:?}: frame {k} is {got:.1} dB like the nearer whole picture");
                assert!(got < 40.0, "a check for cuts makes this a whole picture: turn the assertion round ({length}, {method:?}: {got})");
                seen += 1;
            }
            assert!(seen > 0, "flash of {length}: no frame next to it falls between two pictures");
        }
    }
}

#[test]
fn optical_flow_goes_through_a_dissolve_no_worse_than_blending() {
    let take = Take::Dissolve { from: 8.0 / 30.0, to: 16.0 / 30.0 };
    let mut rig = Setup::new(FrameRate::FPS_30, FrameRate::FPS_25).take(take).rig();
    for k in 6..=14 {
        let right = truth(rig.source.film, seconds(FrameRate::FPS_25.tick_of(k)));
        let mut like = |method| {
            rig.with(method);
            grey(&rig.picture(k, Way::Processor)).likeness(&right, Part::Picture)
        };
        let (blending, flow) = (like(Blending), like(Flow));
        println!("dissolve, frame {k}: blending {blending:.1} dB, flow {flow:.1} dB");
        assert!(flow >= blending - 0.5, "frame {k}: {flow} and {blending}");
    }
}

/// What a check for cuts must not fire on: a lamp that flickers is interpolated through.
#[test]
fn a_flickering_lamp_is_still_interpolated() {
    let mut rig = Setup::new(FrameRate::FPS_30, FrameRate::FPS_25).take(Take::Lamp).rig();
    for method in [Blending, Flow] {
        rig.with(method);
        for k in 6..=14 {
            let (a, part) = position(k, FrameRate::FPS_30, FrameRate::FPS_25);
            if part > 0.0 {
                let got = like_a_whole_picture(&rig, k, a);
                assert!(got < 40.0, "{method:?}, frame {k} is a whole picture: {got}");
            }
        }
    }
}

/// A 30 fps file whose pictures really come 29.93 times a second, up to 6 ms late.
#[test]
fn today_uneven_picture_times_are_mostly_not_blended() {
    let mut setup = Setup::new(FrameRate::FPS_30, FrameRate::FPS_25).size(320, 180);
    let times: Vec<Tick> = (0..160).map(|n| Tick((n * 3007 + n * n * 37 % 541) * (TICKS_PER_SECOND / 90_000))).collect();
    setup.times = Some(times.clone());
    let mut rig = setup.rig();
    rig.with(Blending);
    let (mut mixed, mut worst) = (0, 0.0f64);
    for k in 0..125 {
        let read = rig.reads(k, Way::Processor);
        let a = read[0];
        let shown = match read.get(1) {
            Some(&b) => {
                mixed += 1;
                let part = share(&rig, &rig.picture(k, Way::Processor), a, b);
                seconds(times[a]) + part * (seconds(times[b]) - seconds(times[a]))
            }
            None => seconds(times[a]),
        };
        worst = worst.max((shown - seconds(FrameRate::FPS_25.tick_of(k))).abs());
    }
    println!("uneven 29.93 in 25, blending: {mixed} of 125 frames mixed, worst time error {:.1} ms", worst * 1000.0);
    assert!(mixed < 120 && worst > 0.002, "following the file's picture times meets this: turn the assertion round ({mixed}, {worst})");
}

#[test]
fn at_the_sequences_own_rate_no_picture_is_mixed_in_whatever_the_clock() {
    for rate in [FrameRate::FPS_25, FrameRate::FPS_30] {
        for clock in [600, 1000, 25_000, 90_000] {
            let mut setup = Setup::new(rate, rate).size(16, 16);
            let fps = rate.num;
            // picture n at the nearest unit of the clock
            setup.times = Some((0..160).map(|n| Tick((n * clock * 2 + fps) / (fps * 2) * (TICKS_PER_SECOND / clock))).collect());
            let mut rig = setup.rig();
            for method in [Blending, Flow] {
                rig.with(method);
                for k in 0..5 * fps {
                    assert_eq!(rig.reads(k, Way::Processor).len(), 1, "{rate:?}, clock {clock}, {method:?}, frame {k}");
                }
            }
        }
    }
}
