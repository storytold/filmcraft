//! Whether two neighbouring source frames are two different pictures: a cut inside the clip, or a
//! flash. Frame Blending and Optical Flow then show one of the two whole, so that no frame is made
//! of two shots.
//!
//! The frames are compared on small copies of a fixed width, brightness and two planes of colour, so that
//! a monitor at a smaller size decides as an export does. A lamp or a fade changes the brightness a
//! little: both copies are brought to one brightness before anything is compared, so that the exposure
//! of a shot does not change the answer. A larger jump of brightness, or from black, is another picture.
//!
//! What is left is judged in three ways. Pixels found nowhere near their place in the other picture,
//! standing still, round about, or with the best shift of the whole picture (fixed text or a fence in
//! front of a moving background puts two movements into one block); a large shift of the whole
//! picture; and another scale of it (a punch-in). Where nothing differs, the pictures are mixed. Where
//! almost all does, one is shown whole. In between, one pair can't tell a jump cut from a fast hand, so
//! the step is held against the steps before and after it in the clip: only one much larger than both is
//! a cut. A step between two repeats of one picture (a lower frame rate stored in a higher one) says nothing
//! of the movement, and neither does a step that itself brings in much that is new (the other end of a shot
//! of a few pictures): the check looks past both. A clip end has one neighbour or none, and then the pair
//! decides.
//!
//! The small copy of a picture and the step between two are kept, so that a step which is a pair's own and
//! the next pair's neighbour is worked out once.
//!
//! [`crate::scene`] (Scene Edit Detection) finds shot changes in a whole clip from a histogram and a
//! coarse grid. On the made film it finds a cut to or from black, a flash and a jump of exposure, but not
//! a jump cut, a punch-in or a title that jumps, which keep the histogram; a hard cut it finds only at a
//! high sensitivity. Those are what this check is for.
//!
//! The frames are compared on small grey copies of a fixed width, so that a monitor at a smaller
//! size decides as an export does. A lamp or a fade changes the brightness a little: both copies are
//! brought to one brightness, so that the exposure of a shot does not change the answer. A larger
//! jump of brightness, or from black, is another picture.
//!
//! What is left is judged in three ways. Pixels found nowhere near their place in the other picture,
//! standing still, round about, or with the best shift of the whole picture (fixed text or a fence in
//! front of a moving background puts two movements into one block); a large shift of the whole
//! picture; and another scale of it (a punch-in). Where nothing differs, the pictures are mixed. Where
//! almost all does, one is shown whole. In between, one pair can't tell a jump cut from a fast hand, so
//! the step is held against the steps before and after it in the clip: only one much larger than both is
//! a cut. A step between two repeats of one picture (a lower frame rate stored in a higher one) says nothing
//! of the movement, so the check looks past it. A clip end has one neighbour or none, and then the pair decides.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use filmcraft_time::Tick;
use rayon::prelude::*;

use crate::image::Image;
/// Width of the copies compared (narrower pictures are compared as they are).
const WIDTH: usize = 240;
/// Side of the blocks looked for.
const BLOCK: usize = 8;
/// How far round standing still and round the whole picture's shift a block is looked for.
const REACH: i64 = 6;
/// How far the whole picture's shift is looked for, in steps of [`COARSE`] pixels.
const SHIFTS: i64 = 12;
const COARSE: usize = 4;
/// Difference of square-root luma from which a pixel was not found, at the common brightness.
const UNFOUND: f32 = 0.06;
/// The same of a colour plane, which holds more noise than the brightness.
const UNFOUND_COLOUR: f32 = 0.09;
/// One part changed: a square of this side …
const PART: usize = 16;
/// … in each quarter of which this share was not found.
const PART_SHARE: f32 = 0.66;
/// The mean both copies are brought to.
const COMMON: f32 = 0.45;
/// Below this mean a picture is as good as black, and its noise is raised no further than one of this mean.
const FLOOR: f32 = 0.08;
/// Two means further apart than this ratio, and than [`APART`], are not one picture under a lamp or in a fade.
const RANGE: f32 = 1.8;
const APART: f32 = 0.06;
/// A new picture whatever the steps round it do: this share of the pixels was not found.
const NEW_SHARE: f32 = 0.55;
/// A step round the pair that brings in this share is no measure of the movement.
const NEW_BESIDE: f32 = 0.2;
/// Without a neighbour: a new picture from this share on, and so is one of these shifts or scales.
const WHOLE_SHARE: f32 = 0.3;
const LONE_SHIFT: f32 = 0.12;
const LONE_ZOOM: f32 = 0.077;
/// What a step must reach to be in question: a share of pixels not found, a shift of the whole picture as a share of its
/// side, a change of scale (the logarithm of the factor).
const DOUBT_SHARE: f32 = 0.006;
const DOUBT_SHIFT: f32 = 0.04;
const DOUBT_ZOOM: f32 = 0.06;
/// How many times larger than both steps round it a step in question has to be, to be a cut; the pixels lost where
/// a solid part changes in a step beside it too, so that something is moving; and a changed part itself, which cannot
/// grow past a full square.
const LARGER: f32 = 2.5;
const LARGER_MOVING: f32 = 4.0;
const LARGER_PART: f32 = 1.8;
/// A step round the pair is a repeat of one picture when its plain difference is below this, and below this share of
/// the pair's own.
const REPEAT: f32 = 0.008;
const REPEAT_SHARE: f32 = 0.25;
/// How many steps to each side are looked at to get past repeats.
pub(crate) const LOOK: usize = 3;
/// The scales a punch-in is looked for at, rising. Every second one is tried first, then the two beside the best.
const SCALES: [f32; 11] = [0.77, 0.83, 0.87, 0.91, 0.95, 1.0, 1.05, 1.1, 1.15, 1.2, 1.3];
/// Where no scale is.
const STILL: usize = 5;
/// How many answers and steps are kept, and how many small copies (some 400 kB each).
const KEPT: usize = 4096;
const KEPT_COPIES: usize = 48;

/// A small copy: square-root luma, as [`crate::flow`] reads a picture, and beside it two planes of colour (the root of
/// red and of blue less that of the luma), which tell apart two pictures of one brightness.
#[derive(Clone, Default)]
struct Small {
    w: usize,
    h: usize,
    px: Vec<f32>,
    colour: Vec<[f32; 2]>,
}

impl Small {
    fn of(img: &Image) -> Self {
        let w = img.w.clamp(1, WIDTH);
        let h = (img.h * w / img.w.max(1)).max(1);
        let mut full = vec![[0.0f32; 3]; w * h];
        full.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let (top, bottom) = (y * img.h / h, ((y + 1) * img.h / h).max(y * img.h / h + 1));
            for (x, out) in row.iter_mut().enumerate() {
                let (left, right) = (x * img.w / w, ((x + 1) * img.w / w).max(x * img.w / w + 1));
                let (mut sum, mut n) = ([0.0f32; 3], 0u32);
                for yy in top..bottom.min(img.h) {
                    let line = img.px.get((yy * img.w + left) * 4..(yy * img.w + right.min(img.w)) * 4).unwrap_or_default();
                    for p in line.as_chunks::<4>().0 {
                        sum = [sum[0] + p[0], sum[1] + p[1], sum[2] + p[2]];
                        n += 1;
                    }
                }
                let root = |v: f32| if v.is_finite() { v.clamp(0.0, 16.0).sqrt() } else { 0.0 };
                let [r, g, b] = sum.map(|v| v / n.max(1) as f32);
                let luma = root(0.2126 * r + 0.7152 * g + 0.0722 * b);
                *out = [luma, root(r) - luma, root(b) - luma];
            }
        });
        Self { w, h, px: full.iter().map(|p| p[0]).collect(), colour: full.iter().map(|p| [p[1], p[2]]).collect() }
    }

    /// Every value times `gain`.
    fn scaled(&self, gain: f32) -> Self {
        let px = self.px.iter().map(|p| p * gain).collect();
        let colour = self.colour.iter().map(|c| c.map(|v| v * gain)).collect();
        Self { w: self.w, h: self.h, px, colour }
    }

    /// Whether the pixel at `i` of `self` and the pixel `(x, y)` of `other` are not the same one, in brightness or in
    /// colour; None outside `other`.
    fn differs(&self, i: usize, other: &Self, x: i64, y: i64) -> Option<bool> {
        let q = other.get(x, y)?;
        let j = y as usize * other.w + x as usize;
        let (p, c, d) = (self.px.get(i)?, self.colour.get(i)?, other.colour.get(j)?);
        Some((p - q).abs() > UNFOUND || (c[0] - d[0]).abs() > UNFOUND_COLOUR || (c[1] - d[1]).abs() > UNFOUND_COLOUR)
    }

    fn mean(&self) -> f32 {
        self.px.iter().sum::<f32>() / self.px.len().max(1) as f32
    }

    fn get(&self, x: i64, y: i64) -> Option<f32> {
        let (x, y) = (usize::try_from(x).ok()?, usize::try_from(y).ok()?);
        if x >= self.w || y >= self.h {
            return None;
        }
        self.px.get(y * self.w + x).copied()
    }

    /// Box-reduced by `n`.
    fn reduced(&self, n: usize) -> Self {
        let (w, h) = ((self.w / n).max(1), (self.h / n).max(1));
        let mut px = vec![0.0f32; w * h];
        for (i, out) in px.iter_mut().enumerate() {
            let (x, y) = (i % w, i / w);
            let mut sum = 0.0;
            for dy in 0..n {
                for dx in 0..n {
                    sum += self.get((x * n + dx) as i64, (y * n + dy) as i64).unwrap_or(0.0);
                }
            }
            *out = sum / (n * n) as f32;
        }
        Self { w, h, px, colour: Vec::new() }
    }
}

/// Mean difference between the block of `a` at `(left, top)`, `side` wide and high, and `b`
/// shifted by `(dx, dy)`. None when less than half of the block stays inside `b`.
fn difference(a: &Small, b: &Small, (left, top): (usize, usize), (bw, bh): (usize, usize), (dx, dy): (i64, i64)) -> Option<f32> {
    let (mut sum, mut n) = (0.0f32, 0usize);
    for y in top..(top + bh).min(a.h) {
        for x in left..(left + bw).min(a.w) {
            if let (Some(p), Some(q)) = (a.get(x as i64, y as i64), b.get(x as i64 + dx, y as i64 + dy)) {
                sum += (p - q).abs();
                n += 1;
            }
        }
    }
    let block = (left + bw).min(a.w).saturating_sub(left) * (top + bh).min(a.h).saturating_sub(top);
    (n > 0 && n * 2 >= block).then_some(sum / n as f32)
}

/// The offset of `candidates` at which the block differs least; the first of equals.
fn best(a: &Small, b: &Small, at: (usize, usize), size: (usize, usize), candidates: impl Iterator<Item = (i64, i64)>) -> ((i64, i64), f32) {
    let mut best = ((0, 0), f32::INFINITY);
    for offset in candidates {
        if let Some(d) = difference(a, b, at, size, offset)
            && d < best.1
        {
            best = (offset, d);
        }
    }
    best
}

fn round((cx, cy): (i64, i64), reach: i64) -> impl Iterator<Item = (i64, i64)> {
    (-reach..=reach).flat_map(move |y| (-reach..=reach).map(move |x| (cx + x, cy + y)))
}

/// The shift of the whole picture that brings `b` nearest to `a`: roughly on a reduced copy, then
/// to the pixel.
fn whole_shift(a: &Small, b: &Small) -> (i64, i64) {
    let (ra, rb) = (a.reduced(COARSE), b.reduced(COARSE));
    let (rough, _) = best(&ra, &rb, (0, 0), (ra.w, ra.h), std::iter::once((0, 0)).chain(round((0, 0), SHIFTS)));
    let k = COARSE as i64;
    best(a, b, (0, 0), (a.w, a.h), std::iter::once((0, 0)).chain(round((rough.0 * k, rough.1 * k), k / 2 + 1))).0
}

/// The pixels of `a` that are nowhere near their place in `b`.
fn unfound(a: &Small, b: &Small, shift: (i64, i64)) -> Vec<bool> {
    let across = a.w.div_ceil(BLOCK).max(1);
    let down = a.h.div_ceil(BLOCK).max(1);
    let offsets: Vec<(i64, i64)> = (0..across * down)
        .into_par_iter()
        .map(|i| {
            let at = (i % across * BLOCK, i / across * BLOCK);
            let size = (BLOCK, BLOCK);
            // a block that has not moved needs no search
            let (still, d) = best(a, b, at, size, [(0, 0), shift].into_iter());
            if d < UNFOUND / 4.0 {
                return still;
            }
            best(a, b, at, size, [(0, 0), shift].into_iter().chain(round((0, 0), REACH)).chain(round(shift, REACH))).0
        })
        .collect();
    (0..a.w * a.h)
        .map(|i| {
            let (x, y) = (i % a.w, i / a.w);
            let (dx, dy) = offsets.get(y / BLOCK * across + x / BLOCK).copied().unwrap_or_default();
            let differs = |(dx, dy): (i64, i64)| a.differs(i, b, x as i64 + dx, y as i64 + dy);
            // a pixel that would come from outside the other picture says nothing
            let moved = differs((dx, dy)).unwrap_or(false);
            moved && differs((0, 0)).unwrap_or(true) && differs(shift).unwrap_or(true)
        })
        .collect()
}

/// How solid the most changed square of `marked` (of a picture `w` wide) is: the share not found in the emptiest of its
/// quarters, 0 to 1.
fn part_of(marked: &[bool], w: usize) -> f32 {
    let h = marked.len() / w.max(1);
    // sums of everything above and to the left, to count any square at once
    let mut sums = vec![0u32; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0;
        for x in 0..w {
            row += u32::from(marked.get(y * w + x).copied().unwrap_or(false));
            let above = sums.get(y * (w + 1) + x + 1).copied().unwrap_or(0);
            if let Some(s) = sums.get_mut((y + 1) * (w + 1) + x + 1) {
                *s = above + row;
            }
        }
    }
    let quarter = (PART / 2).min(w / 2).min(h / 2).max(1);
    let at = |x: usize, y: usize| sums.get(y * (w + 1) + x).copied().unwrap_or(0);
    let filled = |x: usize, y: usize| (at(x + quarter, y + quarter) + at(x, y)).saturating_sub(at(x, y + quarter) + at(x + quarter, y));
    let side = 2 * quarter;
    let emptiest = |x: usize, y: usize| filled(x, y).min(filled(x + quarter, y)).min(filled(x, y + quarter)).min(filled(x + quarter, y + quarter));
    let most = (0..(h + 1).saturating_sub(side)).flat_map(|y| (0..(w + 1).saturating_sub(side)).map(move |x| (x, y))).map(|(x, y)| emptiest(x, y)).max();
    most.unwrap_or(0) as f32 / (quarter * quarter) as f32
}

/// How far one picture of a clip is from the next.
#[derive(Clone, Copy, Debug, Default)]
struct Step {
    /// The share of the pixels found nowhere, the larger of both ways round.
    lost: f32,
    /// How solid the most changed square is ([`part_of`]).
    part: f32,
    /// The shift of the whole picture as a share of its side, where it explains much of the change.
    shift: f32,
    /// The change of scale, the same way.
    zoom: f32,
    /// The mean difference of the two as they stand, the larger of brightness and colour.
    plain: f32,
}

/// The step from a picture to one of another brightness or out of black.
const ANOTHER: Step = Step { lost: 1.0, part: 1.0, shift: 0.0, zoom: 0.0, plain: 1.0 };

/// The mean difference of `a` from `b` moved by `shift` and scaled by `scale` about the middle, away from the edges.
fn scaled_difference(a: &Small, b: &Small, scale: f32, (dx, dy): (i64, i64)) -> f32 {
    let (cx, cy) = (a.w as f32 / 2.0, a.h as f32 / 2.0);
    let (mut sum, mut n) = (0.0f32, 0u32);
    for y in a.h / 8..a.h - a.h / 8 {
        for x in a.w / 8..a.w - a.w / 8 {
            let bx = cx + scale * (x as f32 + 0.5 - cx) - 0.5 + dx as f32;
            let by = cy + scale * (y as f32 + 0.5 - cy) - 0.5 + dy as f32;
            let (left, top) = (bx.floor(), by.floor());
            let (fx, fy) = (bx - left, by - top);
            let at = |x: i64, y: i64| b.get(x, y);
            let (left, top) = (left as i64, top as i64);
            if let (Some(p), Some(q), Some(r), Some(s), Some(t)) =
                (a.get(x as i64, y as i64), at(left, top), at(left + 1, top), at(left, top + 1), at(left + 1, top + 1))
            {
                let v = (q * (1.0 - fx) + r * fx) * (1.0 - fy) + (s * (1.0 - fx) + t * fx) * fy;
                sum += (p - v).abs();
                n += 1;
            }
        }
    }
    sum / n.max(1) as f32
}

/// The logarithm of the scale that turns `a` into `b` far better than a shift does; 0 when none does.
fn zoom_of(a: &Small, b: &Small) -> f32 {
    let (a, b) = (a.reduced(2), b.reduced(2));
    let fit = |at: usize| {
        let scale = SCALES.get(at).copied().unwrap_or(1.0);
        round((0, 0), 2).map(|shift| scaled_difference(&a, &b, scale, shift)).fold(f32::INFINITY, f32::min)
    };
    let fits = |tried: &[usize]| -> Vec<(usize, f32)> { tried.par_iter().map(|&at| (at, fit(at))).collect() };
    let mut found = fits(&[0, 2, 4, STILL, 6, 8, 10]);
    let least = |found: &[(usize, f32)]| found.iter().copied().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((STILL, 0.0));
    let near = least(&found).0;
    let beside: Vec<usize> = [near.wrapping_sub(1), near + 1].into_iter().filter(|&at| at < SCALES.len() && !found.iter().any(|f| f.0 == at)).collect();
    found.extend(fits(&beside));
    let (at, best) = least(&found);
    let still = found.iter().find(|f| f.0 == STILL).map_or(0.0, |f| f.1);
    if best < still * 0.75 { f32::ln(SCALES.get(at).copied().unwrap_or(1.0)).abs() } else { 0.0 }
}

/// The step from `a` to `b`, copies of two pictures of one size.
fn step(a: &Small, b: &Small) -> Step {
    let (ma, mb) = (a.mean(), b.mean());
    if ma.max(mb) >= FLOOR && ma.max(mb) > RANGE * ma.min(mb) && (ma - mb).abs() > APART {
        return ANOTHER;
    }
    let (a, b) = (a.scaled(COMMON / ma.max(FLOOR)), b.scaled(COMMON / mb.max(FLOOR)));
    let plain = plain_difference(&a, &b);
    // where no pixel differs standing still, none is lost
    let columns = a.w.max(1) as i64;
    if (0..a.px.len()).all(|i| a.differs(i, &b, i as i64 % columns, i as i64 / columns) != Some(true)) {
        return Step { plain, ..Step::default() };
    }
    let shift = whole_shift(&a, &b);
    let share = |marked: &[bool]| marked.iter().filter(|m| **m).count() as f32 / marked.len().max(1) as f32;
    // both ways: what appears is as new as what goes
    let (there, back) = (unfound(&a, &b, shift), unfound(&b, &a, (-shift.0, -shift.1)));
    let lost = share(&there).max(share(&back));
    let part = part_of(&there, a.w).max(part_of(&back, b.w));
    let size = (a.w, a.h);
    let at = |offset| difference(&a, &b, (0, 0), size, offset).unwrap_or(f32::INFINITY);
    let still = at((0, 0));
    let moved = at(shift);
    let shift = if moved < still * 0.7 { (shift.0.unsigned_abs() as f32 / a.w as f32).max(shift.1.unsigned_abs() as f32 / a.h as f32) } else { 0.0 };
    // another scale is looked for only where the pair leaves a doubt, and a fit this close needs none
    let doubt = lost <= NEW_SHARE && in_doubt(Step { lost, part, shift, ..Step::default() });
    let zoom = if doubt && moved > UNFOUND / 3.0 { zoom_of(&a, &b) } else { 0.0 };
    Step { lost, part, shift, zoom, plain }
}

/// Whether the pair alone leaves open whether `now` is a cut or movement.
fn in_doubt(now: Step) -> bool {
    now.part >= PART_SHARE || now.lost > DOUBT_SHARE || now.shift > DOUBT_SHIFT || now.zoom > DOUBT_ZOOM
}

/// Whether `now` is a cut, `before` and `after` being the steps round it where the clip has them.
fn is_cut(now: Step, before: Option<Step>, after: Option<Step>) -> bool {
    if now.lost > NEW_SHARE {
        return true;
    }
    if !in_doubt(now) {
        return false;
    }
    let Some(largest) = [before, after].into_iter().flatten().reduce(|a, b| Step {
        lost: a.lost.max(b.lost),
        part: a.part.max(b.part),
        shift: a.shift.max(b.shift),
        zoom: a.zoom.max(b.zoom),
        plain: a.plain.max(b.plain),
    }) else {
        return now.part >= PART_SHARE || now.lost > WHOLE_SHARE || now.shift > LONE_SHIFT || now.zoom > LONE_ZOOM;
    };
    let over = |step: f32, round: f32, least: f32, times: f32| step >= least && step > times * round;
    let moving = largest.part >= PART_SHARE;
    let lost_times = if moving { LARGER_MOVING } else { LARGER };
    over(now.lost, largest.lost, DOUBT_SHARE, lost_times)
        || over(now.part, largest.part, PART_SHARE, LARGER_PART)
        // among moving steps, a shift that one of them does not show is a matter of where the best fit fell
        || !moving && over(now.shift, largest.shift, DOUBT_SHIFT, LARGER)
        || over(now.zoom, largest.zoom, DOUBT_ZOOM, LARGER)
}

/// The mean difference of two copies of one size, the larger of brightness and colour.
fn plain_difference(a: &Small, b: &Small) -> f32 {
    let luma = a.px.iter().zip(&b.px).map(|(a, b)| (a - b).abs()).sum::<f32>();
    let colour = a.colour.iter().zip(&b.colour).map(|(a, b)| (a[0] - b[0]).abs() + (a[1] - b[1]).abs()).sum::<f32>() / 2.0;
    luma.max(colour) / a.px.len().max(1) as f32
}

/// A picture's place in what is kept: its source file as it was (`stamp`), its time, its size and a sample of its
/// values, which change with the colour management too.
type Id = u64;

fn sample(img: &Image, hasher: &mut DefaultHasher) {
    let every = (img.px.len() / 4 / 1024).max(1) | 1;
    for p in img.px.as_chunks::<4>().0.iter().step_by(every) {
        p.map(f32::to_bits).hash(hasher);
    }
}

/// What is kept, the oldest dropped first.
struct Kept<K, V> {
    of: HashMap<K, V>,
    /// Oldest first.
    order: VecDeque<K>,
    most: usize,
}

impl<K: Copy + Eq + Hash, V: Clone> Kept<K, V> {
    fn new(most: usize) -> Self {
        Self { of: HashMap::new(), order: VecDeque::new(), most }
    }

    fn get(&self, key: &K) -> Option<V> {
        self.of.get(key).cloned()
    }

    fn put(&mut self, key: K, value: V) {
        if self.of.insert(key, value).is_none() {
            self.order.push_back(key);
            if self.order.len() > self.most
                && let Some(oldest) = self.order.pop_front()
            {
                self.of.remove(&oldest);
            }
        }
    }
}

struct Store {
    answers: Kept<Key, bool>,
    copies: Kept<Id, Arc<Small>>,
    steps: Kept<(Id, Id), Step>,
    /// How often an answer and a step were worked out, by the pictures' width.
    #[cfg(test)]
    run: HashMap<usize, (usize, usize)>,
}

static STORE: std::sync::LazyLock<Mutex<Store>> = std::sync::LazyLock::new(|| {
    Mutex::new(Store {
        answers: Kept::new(KEPT),
        copies: Kept::new(KEPT_COPIES),
        steps: Kept::new(KEPT),
        #[cfg(test)]
        run: HashMap::new(),
    })
});

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A picture as the check holds it.
struct Held {
    id: Id,
    size: (usize, usize),
    copy: Arc<Small>,
}

impl Held {
    fn of(stamp: u64, time: Tick, img: &Image) -> Self {
        let mut hasher = DefaultHasher::new();
        (stamp, time.0, img.w, img.h).hash(&mut hasher);
        sample(img, &mut hasher);
        let id = hasher.finish();
        let kept = store().copies.get(&id);
        let copy = kept.unwrap_or_else(|| {
            let copy = Arc::new(Small::of(img));
            store().copies.put(id, Arc::clone(&copy));
            copy
        });
        Self { id, size: (img.w, img.h), copy }
    }

    /// The step from this picture to `next`, kept.
    fn step_to(&self, next: &Held) -> Step {
        let key = (self.id, next.id);
        let kept = store().steps.get(&key);
        kept.unwrap_or_else(|| {
            let step = step(&self.copy, &next.copy);
            let mut store = store();
            #[cfg(test)]
            {
                store.run.entry(self.size.0).or_default().1 += 1;
            }
            store.steps.put(key, step);
            step
        })
    }
}

/// A picture of the clip beside the pair, as it was read.
pub(crate) enum Neighbour {
    Picture(Tick, Image),
    /// The clip has none there.
    End,
    /// It has one, and it could not be read now.
    NotRead,
}

/// The first step going away from `from`, an end of the pair, that says something of the movement: neither between
/// two repeats of one picture nor bringing in much that is new. `picture(k)` is the `k`th picture beyond that end.
/// Where all are repeats, the clip stands still there. `missed` is set when a picture could not be read.
fn step_beside(from: Held, stamp: u64, own: f32, picture: &impl Fn(usize) -> Neighbour, backwards: bool, missed: &mut bool) -> Option<Step> {
    let mut near = from;
    let mut still = None;
    for k in 0..LOOK {
        let far = match picture(k) {
            Neighbour::Picture(time, img) if (img.w, img.h) == near.size => Held::of(stamp, time, &img),
            Neighbour::Picture(..) | Neighbour::End => break,
            Neighbour::NotRead => {
                *missed = true;
                break;
            }
        };
        let next = if backwards { far.step_to(&near) } else { near.step_to(&far) };
        if next.plain >= REPEAT || next.plain >= own * REPEAT_SHARE {
            if next.lost <= NEW_BESIDE {
                return Some(next);
            }
        } else {
            still = Some(Step::default());
        }
        near = far;
    }
    still
}

/// Whether the pictures `a` and `b` of one size, at their times in the file `stamp` stands for, are two different
/// pictures (see the module). `before(k)` and `after(k)` read the `k`th picture of the clip before `a` and after `b`,
/// and are asked only when the pair alone leaves a doubt. The second answer is false when one of them could not be
/// read, and the first is then not to be kept.
pub(crate) fn two_pictures(
    stamp: u64,
    (at_a, a): (Tick, &Image),
    (at_b, b): (Tick, &Image),
    before: impl Fn(usize) -> Neighbour,
    after: impl Fn(usize) -> Neighbour,
) -> (bool, bool) {
    let (a, b) = (Held::of(stamp, at_a, a), Held::of(stamp, at_b, b));
    let now = a.step_to(&b);
    if now.lost > NEW_SHARE || !in_doubt(now) {
        return (is_cut(now, None, None), true);
    }
    let mut missed = false;
    let earlier = step_beside(a, stamp, now.plain, &before, true, &mut missed);
    let later = step_beside(b, stamp, now.plain, &after, false, &mut missed);
    (is_cut(now, earlier, later), !missed)
}

/// What an answer was worked out from: the source file as it was (`stamp`), the two pictures' times, how many pictures
/// the clip had on each side, and the pictures' size and a sample of their values.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    stamp: u64,
    times: (i64, i64),
    neighbours: (usize, usize),
    size: (usize, usize),
    sample: u64,
}

impl Key {
    pub(crate) fn new(stamp: u64, times: (i64, i64), neighbours: (usize, usize), a: &Image, b: &Image) -> Self {
        let mut hasher = DefaultHasher::new();
        for img in [a, b] {
            sample(img, &mut hasher);
        }
        Self { stamp, times, neighbours, size: (a.w, a.h), sample: hasher.finish() }
    }
}

/// The answer kept for `key`, or `work`'s: a clip that shows a pair of pictures in several frames, and an export after
/// playback, ask once. `work`'s answer is kept only when it says it is sure and the frame asked for is still wanted
/// and complete: a picture that was not read would otherwise decide for the whole session.
pub(crate) fn remembered(key: Key, work: impl FnOnce() -> (bool, bool)) -> bool {
    let kept = store().answers.get(&key);
    if let Some(known) = kept {
        return known;
    }
    let (answer, sure) = work();
    let mut store = store();
    #[cfg(test)]
    {
        store.run.entry(key.size.0).or_default().0 += 1;
    }
    if sure && !filmcraft_media::pending::is_set() {
        store.answers.put(key, answer);
    }
    answer
}

/// How often the check was worked out for pictures `width` wide.
#[cfg(test)]
pub(crate) fn checks_run(width: usize) -> usize {
    store().run.get(&width).map_or(0, |run| run.0)
}

/// How often a step between two pictures `width` wide was worked out.
#[cfg(test)]
pub(crate) fn steps_run(width: usize) -> usize {
    store().run.get(&width).map_or(0, |run| run.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 320 x 180 picture of `colour` (sRGB) at each point.
    fn picture(colour: impl Fn(usize, usize) -> [f32; 3]) -> Image {
        let mut img = Image::new(320, 180);
        let linear = |v: f32| if v <= 10.31 { v / 3294.6 } else { ((v / 255.0 + 0.055) / 1.055).powf(2.4) };
        for (i, p) in img.px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let [r, g, b] = colour(i % 320, i / 320).map(linear);
            *p = [r, g, b, 1.0];
        }
        img
    }

    fn apart(a: &Image, b: &Image) -> bool {
        // another file each time, so that nothing kept answers
        static FILE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);
        let stamp = FILE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let none = |_| Neighbour::End;
        two_pictures(stamp, (Tick(0), a), (Tick(1), b), none, none).0
    }

    /// Two pictures of different colour and about one brightness are two pictures.
    #[test]
    fn a_change_of_colour_alone_is_a_cut() {
        let flat = |c: [f32; 3]| picture(move |_, _| c);
        for (a, b) in [([200.0, 40.0, 40.0], [40.0, 40.0, 220.0]), ([201.0, 160.0, 60.0], [30.0, 120.0, 200.0])] {
            assert!(apart(&flat(a), &flat(b)), "{a:?} to {b:?}");
        }
        // two grainy gradients, warm and cold
        let grain = |x: usize, y: usize| ((x * 7 + y * 13) % 11) as f32 - 5.0;
        let warm = picture(|x, y| [150.0 + x as f32 / 8.0 + grain(x, y), 110.0 + grain(x, y), 70.0 + grain(x, y)]);
        let cold = picture(|x, y| [70.0 + grain(x, y), 120.0 + x as f32 / 8.0 + grain(x, y), 170.0 + grain(x, y)]);
        assert!(apart(&warm, &cold));
    }

    /// The white balance drifting during a shot is no cut, and neither is grain.
    #[test]
    fn a_white_balance_that_drifts_is_blended_through() {
        let shot = |warmth: f32, seed: usize| {
            picture(move |x, y| {
                let v = 70.0 + ((x / 11 + y / 9) % 7) as f32 * 20.0 + ((x * 7 + y * 13 + seed) % 5) as f32;
                [v * (1.0 + warmth), v, v * (1.0 - warmth)]
            })
        };
        for warmth in [0.0, 0.05, 0.1] {
            assert!(!apart(&shot(warmth, 0), &shot(warmth + 0.03, 1)), "from {warmth}");
        }
    }
}

#[cfg(test)]
#[path = "cut_tests.rs"]
mod film_tests;
