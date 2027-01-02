//! A made film for the frame rate tests: a scene drawn as a function of time, so that the right
//! picture of every moment exists, and measures of a picture made from it.
//!
//! The scene, in pixels of a 1920×1080 picture (other sizes scale it): a texture with small
//! squares sliding left at 300 pixels a second (12 a frame at 25 fps), a square crossing the
//! other way, a fixed block of small text and a thin fixed fence in front of the moving texture,
//! and along the top the picture's number as black and white blocks. All of it is grey.

/// What happens in the film besides the movement. Times are in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Take {
    Plain,
    /// From `at` on another picture altogether.
    HardCut {
        at: f64,
    },
    /// From `at` on the square stands `by` further on (pixels of a 1920 wide picture).
    JumpCut {
        at: f64,
        by: f64,
    },
    /// The camera pans: the whole scene goes left this many pixels a second (of a 1920 wide picture).
    Pan {
        speed: f64,
    },
    /// White from `from` to `to`.
    Flash {
        from: f64,
        to: f64,
    },
    /// The first picture turns into the second between `from` and `to`.
    Dissolve {
        from: f64,
        to: f64,
    },
    /// A lamp that flickers ten times a second.
    Lamp,
    /// From `at` on the camera is this much closer: a punch-in about the middle (1.1 is 110 %).
    PunchIn {
        at: f64,
        by: f64,
    },
    /// A title on a plain card that stands 30 % of the height lower from `at` on.
    TitleJump {
        at: f64,
    },
    /// Black before `at`, and from `at` on the scene.
    FromBlack {
        at: f64,
    },
    /// The scene, and black from `at` on.
    ToBlack {
        at: f64,
    },
    /// The scene at `before` of its brightness, and at `after` of it from `at` on.
    Exposure {
        at: f64,
        before: f64,
        after: f64,
    },
    /// Black turns into the scene between `from` and `to`.
    FadeIn {
        from: f64,
        to: f64,
    },
    /// From `at` on `count` other shots of about one brightness, each `each` seconds long, then the scene as before.
    Shots {
        at: f64,
        each: f64,
        count: u32,
    },
    /// The square waves like a hand: one and a half times a second, up to 8 % of the width a picture at 30 fps.
    Wave,
}

#[derive(Clone, Copy, Debug)]
pub struct Film {
    pub width: usize,
    pub height: usize,
    pub take: Take,
}

/// Blocks of the picture's number, lowest bit first.
pub const BITS: usize = 12;

/// A rectangle of the reference picture: left, top, right, bottom.
type Area = (f64, f64, f64, f64);
/// Where only the sliding texture is: for the step between two pictures.
const OPEN: Area = (240.0, 130.0, 1680.0, 370.0);
/// The fixed text.
const TEXT: Area = (192.0, 800.0, 768.0, 920.0);
/// The fixed fence.
const FENCE: Area = (1200.0, 750.0, 1700.0, 1000.0);
/// The strip of the number.
const STRIP: f64 = 100.0;

/// How much of the pixel centred at `p` (reference units, `px` wide) lies inside `lo..hi`.
fn cover(p: f64, px: f64, lo: f64, hi: f64) -> f64 {
    ((p + px * 0.5).min(hi) - (p - px * 0.5).max(lo)).max(0.0) / px
}

fn texture(u: f64, v: f64, px: f64, other: bool) -> f64 {
    let (u, v) = if other { (v * 1.3 + 511.0, u * 0.8 + 97.0) } else { (u, v) };
    let soft = 0.45
        + 0.11 * (u / 23.0 + 2.0 * (v / 41.0).sin()).sin()
        + 0.11 * (v / 17.0 + u / 90.0).sin()
        + 0.08 * ((u + v) / 7.3).sin()
        + 0.08 * (u / 5.1 - v / 9.0).sin();
    // small dark squares with sharp edges, one in every cell
    let square = cover(u.rem_euclid(96.0), px, 30.0, 54.0) * cover(v.rem_euclid(80.0), px, 28.0, 52.0);
    let soft = soft + (0.08 - soft) * square;
    if other { 1.0 - soft } else { soft }
}

/// The fixed text: three lines of small made-up letters, strokes 4 pixels wide. 1 on a stroke.
fn text(x: f64, y: f64, px: f64) -> f64 {
    let (left, top, right, bottom) = TEXT;
    if x < left - px || x > right + px || y < top - px || y > bottom + px {
        return 0.0;
    }
    let (cell, line) = (24.0, 40.0);
    let (col, row) = (((x - left) / cell).floor(), ((y - top) / line).floor());
    if col < 0.0 || row < 0.0 || col >= (right - left) / cell || row >= (bottom - top) / line {
        return 0.0;
    }
    // 3 × 5 dots of 4 pixels, chosen by the letter's place
    let (dx, dy) = ((x - left) - col * cell, (y - top) - row * line);
    let letter = (col as u32).wrapping_mul(2654) ^ (row as u32).wrapping_mul(9973) ^ 0x5a5a;
    let mut on = 0.0;
    for j in 0..5u32 {
        for i in 0..3u32 {
            if (letter.wrapping_mul(2_246_822_519) >> (j * 3 + i + 8)) & 1 == 1 {
                let (ax, ay) = (4.0 + 4.0 * f64::from(i), 8.0 + 4.0 * f64::from(j));
                on += cover(dx, px, ax, ax + 4.0) * cover(dy, px, ay, ay + 4.0);
            }
        }
    }
    on.min(1.0)
}

impl Film {
    pub fn new(width: usize, height: usize, take: Take) -> Self {
        Self { width, height, take }
    }

    /// Reference pixels per pixel of this film.
    fn px(&self) -> f64 {
        1920.0 / self.width.max(1) as f64
    }

    fn value(&self, x: f64, y: f64, seconds: f64) -> f64 {
        let px = self.px();
        let (other, jump) = match self.take {
            Take::HardCut { at } => (f64::from(u8::from(seconds >= at)), 0.0),
            Take::Dissolve { from, to } => (((seconds - from) / (to - from)).clamp(0.0, 1.0), 0.0),
            Take::JumpCut { at, by } => (0.0, if seconds >= at { by } else { 0.0 }),
            _ => (0.0, 0.0),
        };
        if let Take::TitleJump { at } = self.take {
            let down = if seconds >= at { 324.0 } else { 0.0 };
            let ink = text(TEXT.0 + (x - 96.0) / 3.0, TEXT.1 + (y - 240.0 - down) / 3.0, px / 3.0);
            return 0.45 + (0.95 - 0.45) * ink;
        }
        let (x, y) = match self.take {
            Take::PunchIn { at, by } if seconds >= at => (960.0 + (x - 960.0) / by, 540.0 + (y - 540.0) / by),
            _ => (x, y),
        };
        let x = match self.take {
            Take::Pan { speed } => x + speed * seconds,
            _ => x,
        };
        let u = x + 300.0 * seconds;
        // which short shot this is
        let shot = match self.take {
            Take::Shots { at, each, count } if seconds >= at => {
                let n = ((seconds - at) / each).floor() as i64;
                u32::try_from(n).ok().filter(|n| *n < count)
            }
            _ => None,
        };
        let mut v = match other {
            _ if shot.is_some() => {
                let n = shot.unwrap_or(0);
                texture(u * 0.8 + 700.0 + 311.0 * f64::from(n), y * 1.3 + 97.0, px, n % 2 == 0)
            }
            o if o <= 0.0 => texture(u, y, px, false),
            o if o >= 1.0 => texture(u, y, px, true),
            o => texture(u, y, px, false) * (1.0 - o) + texture(u, y, px, true) * o,
        };
        // the square crossing the other way, with a darker heart
        let left = match self.take {
            Take::Wave => 840.0 + 500.0 * (std::f64::consts::TAU * 1.5 * seconds).sin(),
            _ => 700.0 + 200.0 * seconds + jump,
        };
        let outer = cover(x, px, left, left + 240.0) * cover(y, px, 440.0, 680.0);
        let inner = cover(x, px, left + 70.0, left + 170.0) * cover(y, px, 510.0, 610.0);
        v += (0.92 - v) * outer;
        v += (0.25 - v) * inner;
        let (fl, ft, fr, fb) = FENCE;
        if x > fl - px && x < fr + px {
            let post = cover((x - fl).rem_euclid(28.0), px, 12.0, 16.0) * cover(x, px, fl, fr) * cover(y, px, ft, fb);
            v += (0.03 - v) * post;
        }
        v += (1.0 - v) * text(x, y, px);
        match self.take {
            Take::FromBlack { at } if seconds < at => 0.0,
            Take::ToBlack { at } if seconds >= at => 0.0,
            Take::Exposure { at, before, after } => v * if seconds >= at { after } else { before },
            Take::FadeIn { from, to } => v * ((seconds - from) / (to - from)).clamp(0.0, 1.0),
            Take::Lamp if ((seconds * 20.0 + 1e-6).floor() as i64).rem_euclid(2) == 1 => v * 0.7,
            Take::Flash { from, to } if seconds >= from && seconds < to => 0.97,
            _ => v,
        }
    }

    /// Row `y` of the picture of the moment `seconds`, RGBA. `number` is written along the top.
    pub fn row(&self, seconds: f64, number: u32, y: usize, row: &mut [u8]) {
        let px = self.px();
        let ry = (y as f64 + 0.5) * px;
        for (x, out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let rx = (x as f64 + 0.5) * px;
            let v = if ry < STRIP {
                let block = (rx / 160.0) as usize;
                let inside = block < BITS && rx.rem_euclid(160.0) < 130.0 && ry < 80.0;
                if !inside { 0.5 } else { f64::from((number >> block) & 1) }
            } else {
                self.value(rx, ry, seconds)
            };
            // a fade takes the number with it: a whole picture goes to black
            let v = match self.take {
                Take::FadeIn { from, to } if ry < STRIP => v * ((seconds - from) / (to - from)).clamp(0.0, 1.0),
                _ => v,
            };
            let g = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            *out = [g, g, g, 255];
        }
    }

    /// True where the fixed text has its ink.
    pub fn on_text(&self, x: usize, y: usize) -> bool {
        let px = self.px();
        text((x as f64 + 0.5) * px, (y as f64 + 0.5) * px, px) > 0.5
    }

    /// The pixel in the middle of the number's block `bit`.
    pub fn block(&self, bit: usize) -> (usize, usize) {
        let px = self.px();
        (((bit as f64 * 160.0 + 65.0) / px) as usize, (40.0 / px) as usize)
    }
}

/// A grey picture (0..255, display levels) to measure.
#[derive(Clone, Debug, PartialEq)]
pub struct Grey {
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

/// A part of the picture to measure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// Everything below the number.
    Picture,
    Text,
}

impl Grey {
    fn at(&self, x: usize, y: usize) -> f32 {
        self.px.get(y * self.w + x).copied().unwrap_or(0.0)
    }

    fn bounds(&self, (l, t, r, b): Area) -> (usize, usize, usize, usize) {
        let k = self.w as f64 / 1920.0;
        let at = |v: f64, max: usize| ((v * k).round() as usize).min(max);
        (at(l, self.w), at(t, self.h), at(r, self.w), at(b, self.h))
    }

    fn part(&self, part: Part) -> (usize, usize, usize, usize) {
        match part {
            Part::Picture => self.bounds((0.0, STRIP, 1920.0, 1080.0)),
            Part::Text => self.bounds(TEXT),
        }
    }

    /// Likeness to `other` in decibels (peak signal to noise); 99 for equal pictures.
    pub fn likeness(&self, other: &Grey, part: Part) -> f64 {
        let (l, t, r, b) = self.part(part);
        let mut sum = 0.0;
        for y in t..b {
            for x in l..r {
                sum += f64::from(self.at(x, y) - other.at(x, y)).powi(2);
            }
        }
        let mse = sum / ((r - l) * (b - t)).max(1) as f64;
        if mse <= 0.0 { 99.0 } else { (10.0 * (255.0f64 * 255.0 / mse).log10()).min(99.0) }
    }

    /// How sharp the picture is: the mean step between neighbouring pixels.
    pub fn edges(&self) -> f64 {
        let (l, t, r, b) = self.part(Part::Picture);
        let mut sum = 0.0;
        for y in t..b.saturating_sub(1) {
            for x in l..r.saturating_sub(1) {
                let v = self.at(x, y);
                sum += f64::from((self.at(x + 1, y) - v).abs() + (self.at(x, y + 1) - v).abs());
            }
        }
        sum / ((r - l) * (b - t)).max(1) as f64
    }

    /// How far the sliding texture moved from `before` to this picture, in pixels to the left
    /// (0 up to a fortieth of the width).
    pub fn step_from(&self, before: &Grey) -> f64 {
        let (l, t, r, b) = self.bounds(OPEN);
        let reach = (self.w / 40).max(2);
        let error: Vec<f64> = (0..=reach)
            .map(|s| {
                let mut sum = 0.0;
                for y in t..b {
                    for x in l..r {
                        sum += f64::from(self.at(x, y) - before.at(x + s, y)).powi(2);
                    }
                }
                sum
            })
            .collect();
        let Some(best) = (0..error.len()).min_by(|a, b| error[*a].total_cmp(&error[*b])) else { return 0.0 };
        if best == 0 || best + 1 >= error.len() {
            return best as f64;
        }
        // a parabola through the three errors round the best whole step
        let (a, c, d) = (error[best - 1], error[best], error[best + 1]);
        let bend = a - 2.0 * c + d;
        best as f64 + if bend > 0.0 { 0.5 * (a - d) / bend } else { 0.0 }
    }
}

/// Spread of `values` divided by their mean: 0 for steps that are all alike.
pub fn unevenness(values: &[f64]) -> f64 {
    let n = values.len().max(1) as f64;
    let mean = values.iter().sum::<f64>() / n;
    (values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n).sqrt() / mean.abs().max(1e-9)
}

/// From the lowest to the highest of `values`, divided by their mean.
pub fn swing(values: &[f64]) -> f64 {
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (high - low) / (values.iter().sum::<f64>() / values.len().max(1) as f64).abs().max(1e-9)
}

/// The amplitude, as a share of the mean, of the part of `values` that repeats `hertz` times a
/// second when they are `rate` a second.
pub fn pulse(values: &[f64], rate: f64, hertz: f64) -> f64 {
    let n = values.len().max(1) as f64;
    let mean = values.iter().sum::<f64>() / n;
    let (mut re, mut im) = (0.0, 0.0);
    for (i, v) in values.iter().enumerate() {
        let a = std::f64::consts::TAU * hertz * i as f64 / rate;
        re += (v - mean) * a.cos();
        im += (v - mean) * a.sin();
    }
    2.0 * re.hypot(im) / n / mean.abs().max(1e-9)
}
