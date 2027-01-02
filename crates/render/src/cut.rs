//! Whether two neighbouring source frames are two different pictures: a cut inside the clip, or a
//! flash. A mix of two such frames is made of two shots, so Frame Blending and Optical Flow have
//! to show one of the two whole.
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
/// One part changed: a square of this side …
const PART: usize = 16;
/// … in each quarter of which this share was not found.
const PART_SHARE: f32 = 0.66;
/// The mean both copies are brought to.
const COMMON: f32 = 0.45;
/// Below this mean a picture is as good as black, and its noise is not raised further.
const FLOOR: f32 = 0.08;
/// Two means further apart than this ratio, and than [`APART`], are not one picture under a lamp or in a fade.
const RANGE: f32 = 1.8;
const APART: f32 = 0.06;
/// A new picture whatever the steps round it do: this share of the pixels was not found.
const NEW_SHARE: f32 = 0.55;
/// Without a neighbour: a new picture from this share on, and so is one of these shifts or scales.
const WHOLE_SHARE: f32 = 0.3;
const LONE_SHIFT: f32 = 0.12;
const LONE_ZOOM: f32 = 0.077;
/// What a step must reach to be in question: a share of pixels not found, a shift of the whole picture as a share of its
/// side, a change of scale (the logarithm of the factor).
const DOUBT_SHARE: f32 = 0.006;
const DOUBT_SHIFT: f32 = 0.06;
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
pub const LOOK: usize = 3;
/// The scales a punch-in is looked for at.
const SCALES: [f32; 10] = [0.77, 0.83, 0.87, 0.91, 0.95, 1.05, 1.1, 1.15, 1.2, 1.3];

/// A grey copy: square-root luma, as [`crate::flow`] reads a picture.
#[derive(Clone)]
struct Small {
    w: usize,
    h: usize,
    px: Vec<f32>,
}

impl Small {
    fn of(img: &Image) -> Self {
        let w = img.w.clamp(1, WIDTH);
        let h = (img.h * w / img.w.max(1)).max(1);
        let mut px = vec![0.0f32; w * h];
        px.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let (top, bottom) = (y * img.h / h, ((y + 1) * img.h / h).max(y * img.h / h + 1));
            for (x, out) in row.iter_mut().enumerate() {
                let (left, right) = (x * img.w / w, ((x + 1) * img.w / w).max(x * img.w / w + 1));
                let (mut sum, mut n) = (0.0f32, 0u32);
                for yy in top..bottom.min(img.h) {
                    let line = img.px.get((yy * img.w + left) * 4..(yy * img.w + right.min(img.w)) * 4).unwrap_or_default();
                    for p in line.as_chunks::<4>().0 {
                        sum += 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
                        n += 1;
                    }
                }
                let mean = sum / n.max(1) as f32;
                *out = if mean.is_finite() { mean.clamp(0.0, 16.0).sqrt() } else { 0.0 };
            }
        });
        Self { w, h, px }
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
        Self { w, h, px }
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
            let Some(p) = a.get(x as i64, y as i64) else { return false };
            let differs = |(dx, dy): (i64, i64)| b.get(x as i64 + dx, y as i64 + dy).map(|q| (p - q).abs() > UNFOUND);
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
}

/// The step from a picture to one of another brightness or out of black.
const ANOTHER: Step = Step { lost: 1.0, part: 1.0, shift: 0.0, zoom: 0.0 };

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
    let shifts = || round((0, 0), 2);
    let fit = |scale: f32| shifts().map(|s| scaled_difference(&a, &b, scale, s)).fold(f32::INFINITY, f32::min);
    let still = fit(1.0);
    let (mut best, mut scale) = (still, 1.0);
    for s in SCALES {
        let d = fit(s);
        if d < best {
            (best, scale) = (d, s);
        }
    }
    if best < still * 0.75 { f32::ln(scale).abs() } else { 0.0 }
}

/// The step from `a` to `b`, copies of two pictures of one size.
fn step(a: &Small, b: &Small) -> Step {
    let (ma, mb) = (a.mean(), b.mean());
    let (mut a, mut b) = (a.clone(), b.clone());
    if ma.max(mb) >= FLOOR {
        if ma.max(mb) > RANGE * ma.min(mb) && (ma - mb).abs() > APART {
            return ANOTHER;
        }
        for (small, mean) in [(&mut a, ma), (&mut b, mb)] {
            let gain = COMMON / mean.max(FLOOR);
            small.px.iter_mut().for_each(|p| *p *= gain);
        }
    }
    // where no pixel differs standing still, none is lost
    if a.px.iter().zip(&b.px).all(|(p, q)| (p - q).abs() <= UNFOUND) {
        return Step::default();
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
    // a fit this close needs no other scale
    let zoom = if moved > UNFOUND / 3.0 { zoom_of(&a, &b) } else { 0.0 };
    Step { lost, part, shift, zoom }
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

/// The mean difference of two copies of one size, as they are.
fn plain_difference(a: &Small, b: &Small) -> f32 {
    a.px.iter().zip(&b.px).map(|(a, b)| (a - b).abs()).sum::<f32>() / a.px.len().max(1) as f32
}

/// The first step going away from `from`, an end of the pair, that is not a repeat: `picture(k)` is the `k`th picture
/// beyond that end. Where all are repeats, the clip stands still there.
fn step_beside(from: Small, size: (usize, usize), own: f32, picture: &impl Fn(usize) -> Option<Image>, backwards: bool) -> Option<Step> {
    let mut near = from;
    let mut still = None;
    for k in 0..LOOK {
        let Some(far) = picture(k).filter(|i| (i.w, i.h) == size).map(|i| Small::of(&i)) else { break };
        let (first, second) = if backwards { (&far, &near) } else { (&near, &far) };
        let plain = plain_difference(first, second);
        if plain >= REPEAT || plain >= own * REPEAT_SHARE {
            return Some(step(first, second));
        }
        still = Some(Step::default());
        near = far;
    }
    still
}

/// Whether `a` and `b`, two pictures of one size, are two different pictures (see the module). `before(k)` and
/// `after(k)` fetch the `k`th picture of the clip before `a` and after `b`, and are asked only when the pair alone
/// leaves a doubt: `k` from 0, below [`LOOK`].
pub fn two_pictures(a: &Image, b: &Image, before: impl Fn(usize) -> Option<Image>, after: impl Fn(usize) -> Option<Image>) -> bool {
    let (sa, sb) = (Small::of(a), Small::of(b));
    let now = step(&sa, &sb);
    if now.lost > NEW_SHARE || !in_doubt(now) {
        return is_cut(now, None, None);
    }
    let (size, own) = ((a.w, a.h), plain_difference(&sa, &sb));
    is_cut(now, step_beside(sa, size, own, &before, true), step_beside(sb, size, own, &after, false))
}

#[cfg(test)]
#[path = "cut_tests.rs"]
mod tests;
