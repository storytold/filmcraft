//! Caption layout and burn-in.
//!
//! [`overlay`] lays out the caption showing on a track at a time with the track's
//! [`CaptionStyle`] (font style, size relative to a 1080-line frame, colour, background box, outline,
//! alignment, anchor and margin; WebVTT `line:N%` and `align:` cue settings override the style)
//! and rasterises it into a small premultiplied linear-light RGBA [`Overlay`] positioned in the
//! frame. Renderers composite overlays over the finished picture.

use filmcraft_color::srgb_to_linear;
use filmcraft_project::{Caption, CaptionAlign, CaptionAnchor, CaptionAnimation, CaptionAnimationMode, CaptionDirection, CaptionStyle, CaptionTrack, Sequence};
use filmcraft_time::Tick;

use filmcraft_text::{ParagraphStyle, TextStyle, layout, render};

/// Caption overlays are transient render resources, not source images. Keep one cue from
/// materialising an unbounded mask or RGBA buffer.
const MAX_OVERLAY_PIXELS: usize = 16 << 20;
const MAX_CAPTION_SIZE_1080: f32 = 256.0;
const MAX_OUTLINE_RADIUS: f32 = 64.0;

/// A rendered caption: premultiplied linear-light RGBA f32 pixels at `(x, y)` in the frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

impl Overlay {
    /// Composite over a premultiplied RGBA f32 canvas of `cw`×`ch` pixels.
    pub fn composite_onto(&self, canvas: &mut [f32], cw: usize, ch: usize) {
        for y in 0..self.h {
            let cy = self.y + y as i32;
            if cy < 0 || cy >= ch as i32 {
                continue;
            }
            for x in 0..self.w {
                let cx = self.x + x as i32;
                if cx < 0 || cx >= cw as i32 {
                    continue;
                }
                let s = &self.px[(y * self.w + x) * 4..(y * self.w + x) * 4 + 4];
                if s[3] <= 0.0 {
                    continue;
                }
                let i = (cy as usize * cw + cx as usize) * 4;
                let k = 1.0 - s[3];
                for c in 0..4 {
                    canvas[i + c] = s[c] + canvas[i + c] * k;
                }
            }
        }
    }
}

/// The caption face: the track's font family (Inter when empty or not installed) in the track's
/// font style (SemiBold when empty) at `px`.
fn caption_style(font: &str, font_style: &str, px: f32) -> TextStyle {
    let family = if font.trim().is_empty() { filmcraft_text::fonts::DEFAULT_FAMILY } else { font.trim() };
    let style = if font_style.trim().is_empty() { "SemiBold" } else { font_style.trim() };
    TextStyle { family: family.into(), style: style.into(), size: px, ..Default::default() }
}

fn lin(c: [u8; 4]) -> [f32; 4] {
    let a = c[3] as f32 / 255.0;
    [srgb_to_linear(c[0] as f32 / 255.0) * a, srgb_to_linear(c[1] as f32 / 255.0) * a, srgb_to_linear(c[2] as f32 / 255.0) * a, a]
}

/// Word-wrap one line to `max_w` pixels.
fn wrap(line: &str, ts: &TextStyle, max_w: f32) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in line.split(' ') {
        let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
        if !cur.is_empty() && filmcraft_text::measure(&cand, ts) > max_w {
            out.push(std::mem::take(&mut cur));
            cur = word.to_string();
        } else {
            cur = cand;
        }
    }
    out.push(cur);
    out
}

/// Placement overrides from WebVTT cue settings.
fn vtt_overrides(settings: &str) -> (Option<f32>, Option<CaptionAlign>) {
    let mut line = None;
    let mut align = None;
    for kv in settings.split_whitespace() {
        let Some((k, v)) = kv.split_once(':') else { continue };
        match k {
            "line" => {
                let v = v.split(',').next().unwrap_or("");
                if let Some(p) = v.strip_suffix('%').and_then(|p| p.parse::<f32>().ok()) {
                    line = Some((p / 100.0).clamp(0.0, 1.0));
                }
            }
            "align" => {
                align = match v {
                    "start" | "left" => Some(CaptionAlign::Left),
                    "end" | "right" => Some(CaptionAlign::Right),
                    "center" | "middle" => Some(CaptionAlign::Center),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    (line, align)
}

/// Lay out and rasterise one caption for a `w`×`h` frame.
pub fn render_caption(c: &Caption, style: &CaptionStyle, w: usize, h: usize) -> Option<Overlay> {
    render_caption_at(c, style, w, h, None)
}

/// Kana and CJK ideographs (the supplementary planes' too): scripts written without spaces
/// between words.
fn unspaced(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{30ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{ff66}'..='\u{ff9f}'
            | '\u{20000}'..='\u{2fa1f}'
            | '\u{30000}'..='\u{323af}'
    )
}

/// The words of `line` as (byte range, character count), a character being what is drawn as
/// one (a grapheme cluster: "か" with a combining dakuten is one). Any whitespace separates words
/// (a tab is laid out as a space). Japanese and Chinese have no spaces between words and nothing
/// finer is stored, so each kana or ideograph counts as one: the highlight then moves through
/// such text a character at a time.
fn word_ranges(line: &str) -> Vec<(std::ops::Range<usize>, usize)> {
    use unicode_segmentation::UnicodeSegmentation;
    let mut out = Vec::new();
    let mut start: Option<(usize, usize)> = None; // (byte start, characters so far)
    for (b, g) in line.grapheme_indices(true) {
        let c = g.chars().next().unwrap_or(' ');
        if c.is_whitespace() || unspaced(c) {
            if let Some((s, n)) = start.take() {
                out.push((s..b, n));
            }
            if unspaced(c) {
                out.push((b..b + g.len(), 1));
            }
        } else {
            start = Some(start.map_or((b, 1), |(s, n)| (s, n + 1)));
        }
    }
    if let Some((s, n)) = start {
        out.push((s..line.len(), n));
    }
    out
}

/// The words of `lines` with their timing weight: `(line, byte range, characters + 1)`.
fn caption_words(lines: &[String]) -> Vec<(usize, std::ops::Range<usize>, f32)> {
    let mut words: Vec<(usize, std::ops::Range<usize>, f32)> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        for (r, chars) in word_ranges(l) {
            words.push((i, r, (chars + 1) as f32));
        }
    }
    words
}

/// The word being spoken `progress` (0 … 1) of the way through a caption of `lines`, and how far
/// playback is through that word (0 … 1). Words are timed in proportion to their length (plus one
/// for the space), as nothing finer is stored.
fn spoken_word_at(lines: &[String], progress: f32) -> Option<(usize, std::ops::Range<usize>, f32)> {
    let words = caption_words(lines);
    let total: f32 = words.iter().map(|w| w.2).sum();
    if total <= 0.0 || !progress.is_finite() {
        return None;
    }
    let target = progress.clamp(0.0, 1.0) * total;
    let mut acc = 0.0;
    for (i, r, wt) in &words {
        if target < acc + *wt {
            return Some((*i, r.clone(), ((target - acc) / wt).clamp(0.0, 1.0)));
        }
        acc += *wt;
    }
    words.last().map(|(i, r, _)| (*i, r.clone(), 1.0))
}

/// The word being spoken `progress` (0 … 1) of the way through a caption of `lines`.
/// Returns (line, byte range of the word in that line).
#[cfg(test)]
fn spoken_word(lines: &[String], progress: f32) -> Option<(usize, std::ops::Range<usize>)> {
    spoken_word_at(lines, progress).map(|(line, range, _)| (line, range))
}

/// How much of each line of `lines` the karaoke sweep has filled at `progress` (0 … 1): lines
/// fill in reading order, each word taking its share of the caption's duration.
fn karaoke_fills(lines: &[String], progress: f32) -> Vec<f32> {
    let weights: Vec<f32> = lines.iter().map(|l| word_ranges(l).iter().map(|(_, n)| (*n + 1) as f32).sum()).collect();
    let total: f32 = weights.iter().sum();
    let mut out = vec![0.0; lines.len()];
    if total <= 0.0 || !progress.is_finite() {
        return out;
    }
    let mut target = progress.clamp(0.0, 1.0) * total;
    for (i, w) in weights.iter().enumerate() {
        if *w > 0.0 {
            out[i] = (target / *w).clamp(0.0, 1.0);
        }
        target = (target - *w).max(0.0);
    }
    out
}

/// A layout holding only the glyphs of `l` that `keep` selects.
fn only_glyphs(l: &filmcraft_text::Layout, keep: impl Fn(&filmcraft_text::Glyph) -> bool) -> filmcraft_text::Layout {
    filmcraft_text::Layout { glyphs: l.glyphs.iter().filter(|g| keep(g)).copied().collect(), ..Default::default() }
}

/// Centre of the ink of a word layout (glyph origins are relative to the line's baseline), in
/// frame coordinates.
fn word_center(l: &filmcraft_text::Layout, x: f32, y: f32) -> (f32, f32) {
    let (mut x0, mut x1, mut y0, mut y1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for g in &l.glyphs {
        x0 = x0.min(g.x);
        x1 = x1.max(g.x + g.size * 0.5);
        y0 = y0.min(g.y - g.size * 0.8);
        y1 = y1.max(g.y + g.size * 0.2);
    }
    if x0 > x1 {
        return (x, y);
    }
    ((x0 + x1) / 2.0 + x, (y0 + y1) / 2.0 + y)
}

/// The pixel rectangle of one caption overlay in the frame.
#[derive(Clone, Copy)]
struct OverlayGeom {
    ox: i32,
    oy: i32,
    ow: usize,
    oh: usize,
}

/// How much of a word's time an entry-mode animation takes to play.
const ENTRY_FRACTION: f32 = 0.35;

/// How far through its motion a word is: across the whole word (Continuous) or during its first
/// [`ENTRY_FRACTION`] only, then held at the end of the motion (Entry).
fn motion_t(within: f32, mode: CaptionAnimationMode) -> f32 {
    match mode {
        CaptionAnimationMode::Continuous => within.clamp(0.0, 1.0),
        CaptionAnimationMode::Entry => (within / ENTRY_FRACTION).clamp(0.0, 1.0),
    }
}

fn clamped_intensity(style: &CaptionStyle) -> f32 {
    if style.animation_intensity.is_finite() { style.animation_intensity.clamp(0.0, 3.0) } else { 1.0 }
}

fn clamped_speed(style: &CaptionStyle) -> f32 {
    if style.animation_speed.is_finite() { style.animation_speed.clamp(0.1, 5.0) } else { 1.0 }
}

/// Animations whose spoken word is drawn only in the highlight layer (so it can move, scale or
/// fade without its plain copy showing): its glyphs are left out of the plain text and the
/// highlight mask is merged back into the text coverage for the outline and compositing.
fn moves_spoken_word(a: CaptionAnimation) -> bool {
    matches!(
        a,
        CaptionAnimation::Pop
            | CaptionAnimation::Zoom
            | CaptionAnimation::Bounce
            | CaptionAnimation::Slide
            | CaptionAnimation::Shake
            | CaptionAnimation::Spin
            | CaptionAnimation::Pulse
    )
}

/// Animations that paint a decoration in the highlight colour behind the text.
fn draws_decoration(a: CaptionAnimation) -> bool {
    matches!(a, CaptionAnimation::Pill | CaptionAnimation::Glow | CaptionAnimation::Underline)
}

/// Typewriter reveal at `progress` (0 … 1): per line the byte end of the characters typed so far,
/// and the grapheme just typed `(line, byte range)`, tinted in the highlight colour.
fn typewriter_state(lines: &[String], progress: f32) -> (Vec<usize>, Option<(usize, std::ops::Range<usize>)>) {
    use unicode_segmentation::UnicodeSegmentation;
    let total: usize = lines.iter().map(|l| l.graphemes(true).count()).sum();
    let mut cutoffs = vec![0usize; lines.len()];
    if total == 0 || !progress.is_finite() {
        return (cutoffs, None);
    }
    let mut remaining = (progress.clamp(0.0, 1.0) * total as f32).ceil() as usize;
    let mut active = None;
    for (i, l) in lines.iter().enumerate() {
        for (b, g) in l.grapheme_indices(true) {
            if remaining == 0 {
                return (cutoffs, active);
            }
            cutoffs[i] = b + g.len();
            active = Some((i, b..b + g.len()));
            remaining -= 1;
        }
    }
    (cutoffs, active)
}

/// Extra overlay margin `(x, y)` in pixels an active animation can paint outside the plain text
/// box: scaled, shifted or rotated words, glow, pills and underlines.
fn animation_margin(style: &CaptionStyle, max_line_w: f32, px: f32, active: bool) -> (f32, f32) {
    if !active {
        return (0.0, 0.0);
    }
    let i = clamped_intensity(style);
    match style.animation {
        CaptionAnimation::Pop | CaptionAnimation::Zoom => (max_line_w * 0.18 * i + px * 0.1, px * 0.22 * i + px * 0.1),
        CaptionAnimation::Bounce => (0.0, px * 0.4 * i + px * 0.05),
        CaptionAnimation::Slide => {
            let d = px * 0.9 * i + 2.0;
            (d, d)
        }
        CaptionAnimation::Shake => {
            let a = px * 0.1 * i + 1.0;
            (a, a)
        }
        CaptionAnimation::Spin => {
            let a = px * 0.3 * i + 2.0;
            (a, a)
        }
        CaptionAnimation::Pill => (px * 0.1, px * 0.12),
        CaptionAnimation::Glow => {
            let r = px * 0.15 * i + 2.0;
            (r, r)
        }
        CaptionAnimation::Underline => (0.0, px * 0.12),
        _ => (0.0, 0.0),
    }
}

/// What one line contributes to the animated layers at the current time.
struct LineHighlight<'a> {
    line: &'a filmcraft_text::Layout,
    /// The glyphs of the word (or grapheme) taking part in the animation on this line.
    word: Option<&'a filmcraft_text::Layout>,
    /// Byte range of that word in the line's text.
    word_range: Option<&'a std::ops::Range<usize>>,
    animation: CaptionAnimation,
    /// Frame position of the line's baseline origin.
    at: (f32, f32),
    line_width: f32,
    /// How far through the spoken word playback is.
    within: f32,
    /// How much of the line is filled (Karaoke).
    fill: f32,
    /// Font size in pixels at this frame height.
    font_px: f32,
    intensity: f32,
    speed: f32,
    direction: CaptionDirection,
    mode: CaptionAnimationMode,
}

/// Masks one line contributes: `tint` is the highlight-coloured share of the text coverage, and
/// `deco` a decoration drawn behind the text in the highlight colour (pill, underline or glow).
#[derive(Default)]
struct LineMasks {
    tint: Option<filmcraft_text::Mask>,
    deco: Option<filmcraft_text::Mask>,
}

fn empty_mask(g: OverlayGeom) -> filmcraft_text::Mask {
    filmcraft_text::Mask { w: g.ow, h: g.oh, a: vec![0.0; g.ow * g.oh] }
}

/// The glyphs of line `i` drawn as plain text: Reveal leaves out words not spoken yet; Typewriter
/// leaves out characters not typed yet; Pop, Zoom, Bounce, Slide, Shake, Spin and Pulse leave out
/// the spoken word (it draws only in the highlight mask); other cases draw the line as it is.
/// None means the whole line.
fn plain_glyphs(
    l: &filmcraft_text::Layout,
    i: usize,
    animation: CaptionAnimation,
    timed: bool,
    spoken: Option<&(usize, std::ops::Range<usize>, f32)>,
    type_cutoffs: Option<&[usize]>,
) -> Option<filmcraft_text::Layout> {
    if !timed {
        return None;
    }
    match animation {
        CaptionAnimation::Reveal => Some(only_glyphs(l, |g| match spoken {
            Some((si, r, _)) => i < *si || (i == *si && g.cluster < r.end),
            None => true,
        })),
        CaptionAnimation::Typewriter => {
            let cutoff = type_cutoffs.and_then(|c| c.get(i)).copied().unwrap_or(usize::MAX);
            Some(only_glyphs(l, |g| g.cluster < cutoff))
        }
        CaptionAnimation::Pop
        | CaptionAnimation::Zoom
        | CaptionAnimation::Bounce
        | CaptionAnimation::Slide
        | CaptionAnimation::Shake
        | CaptionAnimation::Spin
        | CaptionAnimation::Pulse => match spoken {
            Some((si, r, _)) if i == *si => Some(only_glyphs(l, |g| !r.contains(&g.cluster))),
            _ => None,
        },
        _ => None,
    }
}

fn draw_word(word: &filmcraft_text::Layout, m: &filmcraft_text::Xform, g: OverlayGeom) -> filmcraft_text::Mask {
    let mut mask = empty_mask(g);
    render::draw(word, m, &mut mask, (g.ox, g.oy));
    mask
}

fn scaled_about(at: (f32, f32), word: &filmcraft_text::Layout, scale: f32) -> filmcraft_text::Xform {
    let (cx, cy) = word_center(word, at.0, at.1);
    let about: filmcraft_text::Xform = [scale, 0.0, 0.0, scale, cx * (1.0 - scale), cy * (1.0 - scale)];
    filmcraft_text::raster::compose(&about, &render::at(at.0, at.1))
}

fn rotated_about(at: (f32, f32), word: &filmcraft_text::Layout, angle: f32) -> filmcraft_text::Xform {
    let (cx, cy) = word_center(word, at.0, at.1);
    let (s, c) = angle.sin_cos();
    let about: filmcraft_text::Xform = [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy];
    filmcraft_text::raster::compose(&about, &render::at(at.0, at.1))
}

/// The spoken word drawn with the motion of `h.animation` at motion time `t` (0 … 1), scaled or
/// faded as the style asks. None for animations that leave the word where the line placed it.
fn moved_word_mask(h: &LineHighlight<'_>, word: &filmcraft_text::Layout, t: f32, g: OverlayGeom) -> Option<filmcraft_text::Mask> {
    let pi = std::f32::consts::PI;
    let (m, gain) = match h.animation {
        CaptionAnimation::Pop => (scaled_about(h.at, word, 1.0 + 0.30 * h.intensity * (pi * t).sin().max(0.0)), 1.0),
        CaptionAnimation::Zoom => (scaled_about(h.at, word, 1.0 + 0.25 * h.intensity * t), 1.0),
        CaptionAnimation::Bounce => (render::at(h.at.0, h.at.1 - h.font_px * 0.38 * h.intensity * (pi * t).sin()), 1.0),
        CaptionAnimation::Slide => {
            let ease = 1.0 - (1.0 - t).powi(3);
            let d = h.font_px * 0.9 * h.intensity * (1.0 - ease);
            let (dx, dy) = match h.direction {
                CaptionDirection::Bottom => (0.0, d),
                CaptionDirection::Top => (0.0, -d),
                CaptionDirection::Left => (-d, 0.0),
                CaptionDirection::Right => (d, 0.0),
            };
            (render::at(h.at.0 + dx, h.at.1 + dy), ease)
        }
        CaptionAnimation::Shake => {
            let cycles = (2.0 * h.speed).round().max(1.0);
            let amp = h.font_px * 0.09 * h.intensity;
            let phase = 2.0 * pi * cycles * t;
            (render::at(h.at.0 + amp * phase.sin(), h.at.1 + amp * 0.6 * (2.0 * phase).sin()), 1.0)
        }
        CaptionAnimation::Spin => {
            let cycles = h.speed.round().max(1.0);
            let angle = 12.0_f32.to_radians() * h.intensity * (2.0 * pi * cycles * t).sin();
            (rotated_about(h.at, word, angle), 1.0)
        }
        CaptionAnimation::Pulse => {
            let cycles = (2.0 * h.speed).round().max(1.0);
            let gain = 0.35 + 0.65 * (0.5 + 0.5 * (2.0 * pi * cycles * t).cos());
            (render::at(h.at.0, h.at.1), gain)
        }
        _ => return None,
    };
    let mut mask = draw_word(word, &m, g);
    if gain < 1.0 {
        for a in &mut mask.a {
            *a *= gain;
        }
    }
    Some(mask)
}

/// Antialiased coverage of a rounded rectangle `[x0, y0, x1, y1]` in frame pixels.
fn rounded_rect_mask(x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, g: OverlayGeom) -> filmcraft_text::Mask {
    let mut mask = empty_mask(g);
    let r = radius.clamp(0.0, ((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0));
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
    let gx0 = (x0.floor() as i32).max(g.ox);
    let gx1 = (x1.ceil() as i32).min(g.ox + g.ow as i32);
    let gy0 = (y0.floor() as i32).max(g.oy);
    let gy1 = (y1.ceil() as i32).min(g.oy + g.oh as i32);
    for y in gy0..gy1 {
        for x in gx0..gx1 {
            let px = x as f32 + 0.5 - cx;
            let py = y as f32 + 0.5 - cy;
            let qx = px.abs() - hx;
            let qy = py.abs() - hy;
            let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
            let inside = qx.max(qy).min(0.0);
            let coverage = (0.5 - (outside + inside - r)).clamp(0.0, 1.0);
            if coverage > 0.0 {
                mask.a[(y - g.oy) as usize * g.ow + (x - g.ox) as usize] = coverage;
            }
        }
    }
    mask
}

/// Horizontal extent `(left, right)` of byte range `r` on the line, in frame coordinates.
fn word_extent(line: &filmcraft_text::Layout, r: &std::ops::Range<usize>, at: (f32, f32)) -> Option<(f32, f32)> {
    let ln = line.lines.first()?;
    let caret = |b: usize| ln.carets.iter().min_by_key(|(c, _)| c.abs_diff(b)).map(|(_, x)| *x);
    let x0 = caret(r.start)?;
    let x1 = caret(r.end)?;
    Some((at.0 + x0.min(x1), at.0 + x0.max(x1)))
}

/// The rounded highlight-coloured pill behind the spoken word (Pill).
fn pill_mask(h: &LineHighlight<'_>, g: OverlayGeom) -> Option<filmcraft_text::Mask> {
    let range = h.word_range?;
    let (left, right) = word_extent(h.line, range, h.at)?;
    let ln = h.line.lines.first()?;
    let pad_x = h.font_px * 0.22;
    let pad_y = h.font_px * 0.06;
    Some(rounded_rect_mask(left - pad_x, h.at.1 - ln.ascent - pad_y, right + pad_x, h.at.1 + ln.descent + pad_y, h.font_px * 0.2, g))
}

/// The underline beneath the spoken word, grown to `t` (0 … 1) of the word's width.
fn underline_mask(h: &LineHighlight<'_>, t: f32, g: OverlayGeom) -> Option<filmcraft_text::Mask> {
    let range = h.word_range?;
    let (left, right) = word_extent(h.line, range, h.at)?;
    let ln = h.line.lines.first()?;
    let rtl = ln.runs.first().is_some_and(|(_, rtl)| *rtl);
    let thickness = (h.font_px * 0.09).max(1.5);
    let y0 = h.at.1 + ln.descent * 0.45;
    let (x0, x1) = if rtl { (right - (right - left) * t, right) } else { (left, left + (right - left) * t) };
    if x1 <= x0 {
        return None;
    }
    Some(rounded_rect_mask(x0, y0, x1, y0 + thickness, thickness * 0.5, g))
}

/// The animated layers one line contributes: a karaoke sweep, a pill, underline or glow, or the
/// spoken word drawn in the highlight colour as the animation chooses.
fn line_highlight(h: &LineHighlight<'_>, g: OverlayGeom) -> LineMasks {
    let t = motion_t(h.within, h.mode);
    let mut out = LineMasks::default();
    match h.animation {
        CaptionAnimation::Karaoke => {
            if h.fill > 0.0 {
                let mut mask = empty_mask(g);
                render::draw(h.line, &render::at(h.at.0, h.at.1), &mut mask, (g.ox, g.oy));
                if h.fill < 1.0 {
                    let rtl = h.line.lines.first().and_then(|ln| ln.runs.first()).is_some_and(|(_, rtl)| *rtl);
                    let feather = (h.font_px * 0.04).max(1.0);
                    let boundary = if rtl { h.at.0 + h.line_width * (1.0 - h.fill) } else { h.at.0 + h.line_width * h.fill };
                    sweep(&mut mask, boundary, rtl, feather, g);
                }
                out.tint = Some(mask);
            }
        }
        CaptionAnimation::Pill => out.deco = pill_mask(h, g),
        CaptionAnimation::Rainbow => {}
        _ => {
            let Some(word) = h.word else { return out };
            if let Some(mask) = moved_word_mask(h, word, t, g) {
                out.tint = Some(mask);
            } else {
                let mask = draw_word(word, &render::at(h.at.0, h.at.1), g);
                if h.animation == CaptionAnimation::Glow {
                    // the word keeps the text colour in front of its halo
                    let radius = h.font_px * 0.15 * h.intensity;
                    if radius > 0.0 {
                        out.deco = Some(filmcraft_text::Mask { w: g.ow, h: g.oh, a: dilate(&mask.a, g.ow, g.oh, radius) });
                    }
                    return out;
                }
                if h.animation == CaptionAnimation::Underline {
                    out.deco = underline_mask(h, t, g);
                }
                out.tint = Some(mask);
            }
        }
    }
    out
}

/// Keep only the part of `mask` a karaoke sweep has reached: left of `boundary`, or right of it
/// in a right-to-left line, with a soft antialiased edge `feather` pixels wide.
fn sweep(mask: &mut filmcraft_text::Mask, boundary: f32, rtl: bool, feather: f32, g: OverlayGeom) {
    for y in 0..g.oh {
        for x in 0..g.ow {
            let j = y * g.ow + x;
            if mask.a[j] <= 0.0 {
                continue;
            }
            let fx = (g.ox + x as i32) as f32 + 0.5;
            let k = if rtl { (fx - boundary) / feather + 0.5 } else { (boundary - fx) / feather + 0.5 };
            mask.a[j] *= k.clamp(0.0, 1.0);
        }
    }
}

/// A fully saturated colour `turns` around the colour wheel, linear-light RGBA (alpha 1).
fn rainbow(turns: f32) -> [f32; 4] {
    let h = turns.rem_euclid(1.0) * 6.0;
    let sector = (h.floor() as i32) % 6;
    let f = h - h.floor();
    let (r, g, b) = match sector {
        0 => (1.0, f, 0.0),
        1 => (1.0 - f, 1.0, 0.0),
        2 => (0.0, 1.0, f),
        3 => (0.0, 1.0 - f, 1.0),
        4 => (f, 0.0, 1.0),
        _ => (1.0, 0.0, 1.0 - f),
    };
    [srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b), 1.0]
}

/// The masks and colours the final pixel pass composites, bottom layer first: background box,
/// decoration behind the text (pill, underline, glow), outline, then the text with its
/// highlight-coloured share.
struct CompositeInput<'a> {
    ow: usize,
    background_box: &'a [f32],
    decoration: &'a [f32],
    stroke: &'a [f32],
    cover: &'a [f32],
    hi: &'a [f32],
    background: [f32; 4],
    highlight: Option<[f32; 4]>,
    outline: [f32; 4],
    text: [f32; 4],
    rainbow_phase: Option<f32>,
}

fn composite_layer(m: &CompositeInput<'_>) -> Vec<f32> {
    let mut out = vec![0.0f32; m.cover.len() * 4];
    let over = |p: &mut [f32; 4], c: [f32; 4], a: f32| {
        if a > 0.0 {
            for k in 0..4 {
                p[k] = c[k] * a + p[k] * (1.0 - c[3] * a);
            }
        }
    };
    for j in 0..m.cover.len() {
        let mut p = [0.0f32; 4];
        over(&mut p, m.background, m.background_box[j]);
        if let Some(hc) = m.highlight
            && let Some(&a) = m.decoration.get(j)
        {
            over(&mut p, hc, a);
        }
        if !m.stroke.is_empty() {
            over(&mut p, m.outline, m.stroke[j]);
        }
        if let Some(phase) = m.rainbow_phase {
            let c = rainbow(phase + (j % m.ow) as f32 / m.ow as f32);
            over(&mut p, c, m.cover[j]);
        } else {
            // the spoken word's share of the text's coverage takes the highlight colour, in one
            // composite: antialiased edges keep the text's own coverage
            match (m.highlight, m.hi.get(j).copied()) {
                (Some(hc), Some(a)) if a > 0.0 && m.cover[j] > 0.0 => {
                    let w = (a / m.cover[j]).min(1.0);
                    let mut c = [0.0f32; 4];
                    for k in 0..4 {
                        c[k] = m.text[k] * (1.0 - w) + hc[k] * w;
                    }
                    over(&mut p, c, m.cover[j]);
                }
                _ => over(&mut p, m.text, m.cover[j]),
            }
        }
        out[j * 4..j * 4 + 4].copy_from_slice(&p);
    }
    out
}

/// [`render_caption`] `progress` (0 … 1) of the way through the caption: with a highlight colour
/// in the style, the caption animates as `style.animation` chooses (the spoken word in the
/// highlight colour by default); without one nothing changes.
pub fn render_caption_at(c: &Caption, style: &CaptionStyle, w: usize, h: usize, progress: Option<f32>) -> Option<Overlay> {
    if w == 0 || h == 0 {
        return None;
    }
    let scale = h as f32 / 1080.0;
    let px = (style.size.clamp(4.0, MAX_CAPTION_SIZE_1080) * scale).clamp(4.0f32.min(h as f32), h as f32);
    let max_w = w as f32 * 0.9;
    let ts = caption_style(&style.font, &style.font_style, px);
    let mut lines: Vec<String> = Vec::new();
    // (speaker names are metadata; like Premiere, they are not burned in)
    for l in c.plain_lines() {
        lines.extend(wrap(l.trim(), &ts, max_w));
    }
    lines.retain(|l| !l.is_empty());
    if lines.is_empty() {
        return None;
    }
    let vm = filmcraft_text::fonts::face(filmcraft_text::resolve(&ts.family, &ts.style).face).metrics(px);
    let (asc, desc) = (vm.ascent, vm.descent);
    let lh = px * style.line_spacing.clamp(0.8, 4.0);
    let pad_x = (px * 0.3).round();
    let block_h = lh * lines.len() as f32;
    let (line_override, align_override) = vtt_overrides(&c.settings);
    let align = align_override.unwrap_or(style.align);
    let margin = style.margin.clamp(0.0, 0.45) * h as f32;
    let top = match (line_override, style.anchor) {
        (Some(f), _) => (f * h as f32).min(h as f32 - block_h),
        (None, CaptionAnchor::Top) => margin,
        (None, CaptionAnchor::Middle) => (h as f32 - block_h) / 2.0,
        (None, CaptionAnchor::Bottom) => h as f32 - margin - block_h,
    }
    .max(0.0)
    .round();
    let side = w as f32 * 0.05;
    let widths: Vec<f32> = lines.iter().map(|l| filmcraft_text::measure(l, &ts)).collect();
    let xs: Vec<f32> = widths
        .iter()
        .map(|&lw| match align {
            CaptionAlign::Left => side + pad_x,
            CaptionAlign::Right => w as f32 - side - pad_x - lw,
            CaptionAlign::Center => (w as f32 - lw) / 2.0,
        })
        .collect();
    let outline = (style.outline * scale).clamp(0.0, MAX_OUTLINE_RADIUS);
    let grow = outline.ceil() + 1.0;
    let active = style.highlight.is_some() && progress.is_some_and(|f| f.is_finite());
    let (extra_x, extra_y) = animation_margin(style, widths.iter().copied().fold(0.0f32, f32::max), px, active);
    let bx0 = xs.iter().zip(&widths).map(|(x, _)| x - pad_x - grow - extra_x).fold(f32::MAX, f32::min).floor();
    let bx1 = xs.iter().zip(&widths).map(|(x, lw)| x + lw + pad_x + grow + extra_x).fold(f32::MIN, f32::max).ceil();
    let by0 = (top - grow - extra_y).floor();
    let by1 = (top + block_h + grow + extra_y).ceil();
    // Text can be wider than the frame (an unbroken imported WebVTT word, for example). Raster
    // only the visible intersection; `draw` receives the original coordinates and clips into it.
    // The overlay's edges keep their own names: they used to shadow `left`/`top` above, and the
    // lines were then laid out from `top - grow`, which raised the text and the box by the outline
    // grow and left the bottom margin short by that much (#3363).
    let ov_left = bx0.clamp(0.0, w as f32);
    let ov_top = by0.clamp(0.0, h as f32);
    let ov_right = bx1.clamp(0.0, w as f32);
    let ov_bottom = by1.clamp(0.0, h as f32);
    if ov_right <= ov_left || ov_bottom <= ov_top {
        return None;
    }
    let (ox, oy) = (ov_left as i32, ov_top as i32);
    let (ow, oh) = ((ov_right - ov_left) as usize, (ov_bottom - ov_top) as usize);
    if ow.checked_mul(oh).is_none_or(|pixels| pixels > MAX_OVERLAY_PIXELS) {
        return None;
    }
    let mut cover = vec![0.0f32; ow * oh];
    let mut bg = vec![0.0f32; ow * oh];
    // An animated caption: the spoken word (or karaoke sweep, pill, underline or glow) is drawn
    // into its own mask so it can take the highlight colour, move, fade or stay hidden.
    let timing = style.highlight.zip(progress).filter(|(_, f)| f.is_finite());
    let animation = style.animation;
    let intensity = clamped_intensity(style);
    let speed = clamped_speed(style);
    let spoken = timing.and_then(|(_, f)| spoken_word_at(&lines, f));
    let karaoke = match timing {
        Some((_, f)) if animation == CaptionAnimation::Karaoke => karaoke_fills(&lines, f),
        _ => Vec::new(),
    };
    let typewriter = match timing {
        Some((_, f)) if animation == CaptionAnimation::Typewriter => Some(typewriter_state(&lines, f)),
        _ => None,
    };
    let rainbow_phase = match timing {
        Some((_, f)) if animation == CaptionAnimation::Rainbow => Some(f * speed),
        _ => None,
    };
    let type_cutoffs = typewriter.as_ref().map(|(c, _)| c.as_slice());
    let mut hi = if timing.is_some() { vec![0.0f32; ow * oh] } else { Vec::new() };
    let mut deco = if timing.is_some() && draws_decoration(animation) { vec![0.0f32; ow * oh] } else { Vec::new() };
    let layouts: Vec<std::sync::Arc<filmcraft_text::Layout>> = lines.iter().map(|line| layout(line, &ts, &ParagraphStyle::default())).collect();
    let geom = OverlayGeom { ox, oy, ow, oh };
    for i in 0..lines.len() {
        let lt = top + lh * i as f32;
        if style.background && style.background_color[3] > 0 {
            let (x0, x1) = (xs[i] - pad_x, xs[i] + widths[i] + pad_x);
            let (y0, y1) = (lt, lt + lh);
            for y in (y0.floor() as i32).max(oy)..(y1.ceil() as i32).min(oy + oh as i32) {
                let fy = ((y as f32 + 1.0).min(y1) - (y as f32).max(y0)).clamp(0.0, 1.0);
                for x in (x0.floor() as i32).max(ox)..(x1.ceil() as i32).min(ox + ow as i32) {
                    let fx = ((x as f32 + 1.0).min(x1) - (x as f32).max(x0)).clamp(0.0, 1.0);
                    let j = (y - oy) as usize * ow + (x - ox) as usize;
                    bg[j] = (bg[j] + fx * fy).min(1.0);
                }
            }
        }
        let baseline = lt + (lh - (asc + desc)) / 2.0 + asc;
        let l = layouts[i].as_ref();
        // Which glyphs draw as plain text: Reveal, Typewriter and the moved-word styles leave out
        // what the animation draws in the highlight layer (see `plain_glyphs`).
        let plain_layout = plain_glyphs(l, i, animation, timing.is_some(), spoken.as_ref(), type_cutoffs);
        let plain = plain_layout.as_ref().unwrap_or(l);
        let mut m = filmcraft_text::Mask { w: ow, h: oh, a: std::mem::take(&mut cover) };
        render::draw(plain, &render::at(xs[i], baseline.round()), &mut m, (ox, oy));
        cover = m.a;
        if timing.is_none() {
            continue;
        }
        // the word's own glyphs, where the line placed them: right-to-left lines put a logically
        // later word on the left, so its place is not a prefix width
        let active_range: Option<(usize, &std::ops::Range<usize>)> = match animation {
            CaptionAnimation::Typewriter => typewriter.as_ref().and_then(|(_, a)| a.as_ref()).filter(|t| t.0 == i).map(|t| (t.0, &t.1)),
            _ => spoken.as_ref().filter(|t| t.0 == i).map(|t| (t.0, &t.1)),
        };
        let word = active_range.map(|(_, r)| only_glyphs(l, |g| r.contains(&g.cluster)));
        let highlight = LineHighlight {
            line: l,
            word: word.as_ref(),
            word_range: active_range.map(|(_, r)| r),
            animation,
            at: (xs[i], baseline.round()),
            line_width: widths[i],
            within: spoken.as_ref().filter(|t| t.0 == i).map_or(0.0, |t| t.2),
            fill: karaoke.get(i).copied().unwrap_or(0.0),
            font_px: px,
            intensity,
            speed,
            direction: style.animation_direction,
            mode: style.animation_mode,
        };
        let layer = line_highlight(&highlight, geom);
        if let Some(mask) = layer.tint {
            for (h, v) in hi.iter_mut().zip(&mask.a) {
                *h = h.max(*v);
            }
        }
        if let Some(mask) = layer.deco {
            for (d, v) in deco.iter_mut().zip(&mask.a) {
                *d = d.max(*v);
            }
        }
    }
    // Styles that move, scale or fade the spoken word drew it only in the highlight layer: it is
    // part of the text for the outline and the compositing below.
    if timing.is_some() && moves_spoken_word(animation) {
        for (c, h) in cover.iter_mut().zip(&hi) {
            *c = c.max(*h);
        }
    }
    let stroke = if outline > 0.0 { dilate(&cover, ow, oh, outline) } else { Vec::new() };
    let input = CompositeInput {
        ow,
        background_box: &bg,
        decoration: &deco,
        stroke: &stroke,
        cover: &cover,
        hi: &hi,
        background: lin(style.background_color),
        highlight: style.highlight.map(lin),
        outline: lin(style.outline_color),
        text: lin(style.color),
        rainbow_phase,
    };
    let out = composite_layer(&input);
    Some(Overlay { x: ox, y: oy, w: ow, h: oh, px: out })
}

/// Upper bound on outline work for one caption: covered source pixels times disc offsets.
/// Typical captions stay far below it (1080p text with a 3 px outline is a few million); a
/// huge outline over a frame-sized block of text gets a thinner outline instead of stalling.
const MAX_OUTLINE_WORK: usize = 1 << 28;

/// The disc of radius `r`: `(dx, dy, weight)` with anti-aliased weights at the rim.
fn disc(r: f32) -> Vec<(i32, i32, f32)> {
    let ri = r.ceil() as i32;
    let mut offs = Vec::new();
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            if d <= r + 0.5 {
                offs.push((dx, dy, (r + 0.5 - d).clamp(0.0, 1.0)));
            }
        }
    }
    offs
}

/// Max-filter a coverage mask with a disc of radius `r`.
///
/// Only covered pixels contribute (the disc is symmetric, so spreading each covered pixel over
/// it gives the same maximum as gathering it at every output pixel), and the radius shrinks
/// until covered pixels times disc offsets fit [`MAX_OUTLINE_WORK`].
fn dilate(m: &[f32], w: usize, h: usize, r: f32) -> Vec<f32> {
    let covered = m.iter().filter(|&&v| v > 0.0).count();
    let mut r = r;
    let mut offs = disc(r);
    while r > 0.0 && covered.saturating_mul(offs.len()) > MAX_OUTLINE_WORK {
        r = (r - 1.0).max(0.0);
        offs = disc(r);
    }
    let mut out = vec![0.0f32; w * h];
    for sy in 0..h as i32 {
        for sx in 0..w as i32 {
            let v = m[sy as usize * w + sx as usize];
            if v <= 0.0 {
                continue;
            }
            for &(dx, dy, wgt) in &offs {
                let (x, y) = (sx + dx, sy + dy);
                if x >= 0 && y >= 0 && x < w as i32 && y < h as i32 {
                    let o = &mut out[y as usize * w + x as usize];
                    *o = o.max(v * wgt);
                }
            }
        }
    }
    out
}

/// The overlay for a caption track at timeline time `t` (None when nothing shows).
pub fn track_overlay(track: &CaptionTrack, t: Tick, w: usize, h: usize) -> Option<Overlay> {
    if !track.enabled {
        return None;
    }
    let c = track.caption_at(t)?;
    let progress = (c.duration > Tick::ZERO).then(|| ((t - c.start).0 as f64 / c.duration.0 as f64) as f32);
    render_caption_at(c, &track.style, w, h, progress)
}

/// Overlays of every visible caption track of a sequence at `t`, bottom track first.
pub fn sequence_overlays(seq: &Sequence, t: Tick, w: usize, h: usize) -> Vec<Overlay> {
    seq.caption_tracks.iter().rev().filter_map(|tr| track_overlay(tr, t, w, h)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::{CaptionFormat, ClipId, TrackId};

    fn cap(text: &str) -> Caption {
        Caption { id: ClipId(1), start: Tick(0), duration: Tick(100), text: text.into(), speaker: None, cue_id: None, settings: String::new(), script: None }
    }

    /// Pixels of `o` tinted in the yellow highlight colour.
    fn tinted(o: &Overlay) -> Vec<usize> {
        (0..o.w * o.h).filter(|&j| o.px[j * 4 + 3] > 0.05 && o.px[j * 4 + 2] < 0.5 * o.px[j * 4]).collect()
    }

    /// A plain caption with the yellow highlight colour and `animation`.
    fn animated(animation: CaptionAnimation) -> CaptionStyle {
        CaptionStyle { background: false, highlight: Some([255, 200, 0, 255]), animation, ..Default::default() }
    }

    /// Frame coordinates `(x, y)` of pixel index `j` of `o`.
    fn frame_xy(o: &Overlay, j: usize) -> (i32, i32) {
        (o.x + (j % o.w) as i32, o.y + (j / o.w) as i32)
    }

    /// Mean frame position of the pixels `px` of `o`.
    fn mean_frame(o: &Overlay, px: &[usize]) -> (f32, f32) {
        let (mut sx, mut sy) = (0.0f32, 0.0f32);
        for &j in px {
            let (x, y) = frame_xy(o, j);
            sx += x as f32;
            sy += y as f32;
        }
        (sx / px.len() as f32, sy / px.len() as f32)
    }

    /// Frame-space bounding box `[x0, y0, x1, y1]` of the pixels `px` of `o`.
    fn frame_bounds(o: &Overlay, px: &[usize]) -> [i32; 4] {
        let mut b = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        for &j in px {
            let (x, y) = frame_xy(o, j);
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
        b
    }

    #[test]
    fn bottom_centre_with_box() {
        let st = CaptionStyle::default();
        let o = render_caption(&cap("Hello world"), &st, 1920, 1080).unwrap();
        // centred horizontally, in the lower part of the frame
        let cx = o.x as f32 + o.w as f32 / 2.0;
        assert!((cx - 960.0).abs() < 4.0, "centre {cx}");
        assert!(o.y > 800 && (o.y as usize + o.h) < 1080, "y {} h {}", o.y, o.h);
        // white text pixels exist and the box is dark translucent
        let mut white = 0;
        let mut boxy = 0;
        for p in o.px.chunks(4) {
            if p[3] > 0.99 && p[0] > 0.9 {
                white += 1;
            } else if p[3] > 0.7 && p[0] < 0.01 {
                boxy += 1;
            }
        }
        assert!(white > 500, "{white}");
        assert!(boxy > 1000, "{boxy}");
    }

    #[test]
    fn top_anchor_and_vtt_line() {
        let st = CaptionStyle { anchor: CaptionAnchor::Top, ..Default::default() };
        let o = render_caption(&cap("Top"), &st, 1280, 720).unwrap();
        assert!(o.y < 100);
        let mut c = cap("Line");
        c.settings = "line:50% align:start".into();
        let o = render_caption(&c, &CaptionStyle::default(), 1280, 720).unwrap();
        assert!((o.y - 360).abs() < 4, "{}", o.y);
        assert!(o.x < 120, "{}", o.x);
    }

    #[test]
    fn margin_is_a_fraction_of_frame_height() {
        // #1542: on a portrait sequence, a bottom-anchored caption with margin 0.31 sits with
        // its bottom edge 0.31 of the frame height above the bottom; the top anchor mirrors it.
        let st = CaptionStyle { anchor: CaptionAnchor::Bottom, margin: 0.31, size: 78.0, ..Default::default() };
        let o = render_caption(&cap("Hello world"), &st, 1080, 1920).unwrap();
        // the overlay pads the content by the outline grow (the default outline is 0, so by 1 px)
        let bottom = (o.y as usize + o.h) as f32;
        let expected = 1920.0 - 0.31 * 1920.0;
        assert!((bottom - expected).abs() <= 2.0, "bottom edge {bottom}, expected {expected}");
        let st = CaptionStyle { anchor: CaptionAnchor::Top, margin: 0.31, size: 78.0, ..Default::default() };
        let o = render_caption(&cap("Hello world"), &st, 1080, 1920).unwrap();
        assert!((o.y as f32 - 0.31 * 1920.0).abs() <= 2.0, "top edge {}, expected {}", o.y, 0.31 * 1920.0);
        // margin 0 and the 0.45 clamp stay inside the frame
        for margin in [0.0, 0.31, 0.45, 9.0] {
            let st = CaptionStyle { anchor: CaptionAnchor::Bottom, margin, size: 78.0, ..Default::default() };
            let o = render_caption(&cap("Hello world"), &st, 1080, 1920).unwrap();
            // the outline-grow padding plus ceil rounding may reach 2 px past the edge; the
            // composite clips it
            assert!(o.y >= 0 && o.y as usize + o.h <= 1922, "margin {margin}: y {} h {}", o.y, o.h);
        }
    }

    /// #3363: the box sits on the margin whatever the outline. The overlay's clipped edge used to
    /// shadow the computed `top`, so the lines were laid out from `top - grow` and both the text and
    /// the box rose by the outline grow. Both the text and the outline colour are transparent here,
    /// so the box is the only thing that paints and the lowest painted row is its bottom edge.
    #[test]
    fn the_box_sits_on_the_margin_whatever_the_outline() {
        for outline in [0.0f32, 2.0, 6.0] {
            let st = CaptionStyle {
                anchor: CaptionAnchor::Bottom,
                margin: 0.08,
                size: 54.0,
                outline,
                color: [255, 255, 255, 0],
                outline_color: [0, 0, 0, 0],
                background: true,
                background_color: [0, 0, 0, 255],
                ..Default::default()
            };
            let o = render_caption(&cap("Hello box"), &st, 960, 540).unwrap();
            let last = (0..o.h).rev().find(|&row| (0..o.w).any(|col| o.px[(row * o.w + col) * 4 + 3] > 0.0)).expect("the box is painted");
            let bottom = (o.y + last as i32) as f32 + 1.0;
            let want = 540.0 - 0.08 * 540.0;
            assert!((bottom - want).abs() <= 0.5, "outline {outline}: the box ends at {bottom}, the margin says {want}");
        }
    }

    #[test]
    fn a_frame_shorter_than_four_pixels_does_not_panic() {
        // The shared output-size contract allows heights from one pixel, but the font-size clamp
        // below used to take 4.0 and the frame height as its bounds and panic from one to three.
        for h in [1usize, 2, 3] {
            let o = render_caption(&cap("Short"), &CaptionStyle::default(), 1080, h);
            if let Some(o) = o {
                assert!(o.w <= 1080 && o.h <= h, "h {h}: {}x{}", o.w, o.h);
            }
        }
        // Four pixels is the shortest frame that keeps the four-pixel minimum, and it still renders.
        assert!(render_caption(&cap("Short"), &CaptionStyle::default(), 1080, 4).is_some());
    }

    #[test]
    fn wraps_and_composites() {
        let long = "word ".repeat(60);
        let o = render_caption(&cap(&long), &CaptionStyle::default(), 640, 360).unwrap();
        assert!(o.w <= 640 && o.h > 40, "{}x{}", o.w, o.h);
        let mut canvas = vec![0.0f32; 640 * 360 * 4];
        o.composite_onto(&mut canvas, 640, 360);
        assert!(canvas.chunks(4).any(|p| p[0] > 0.9));
    }

    #[test]
    fn overlay_is_clipped_to_the_frame_for_an_unbroken_word() {
        let o = render_caption(&cap(&"W".repeat(10_000)), &CaptionStyle::default(), 640, 360).unwrap();
        assert!(o.x >= 0 && o.y >= 0);
        assert!(o.w <= 640 && o.h <= 360, "{}x{}", o.w, o.h);
        assert!(o.w.checked_mul(o.h).unwrap() <= MAX_OVERLAY_PIXELS);
    }

    #[test]
    fn hostile_outline_is_bounded() {
        let st = CaptionStyle { outline: 1_000_000.0, ..Default::default() };
        let o = render_caption(&cap("Safe"), &st, 640, 360).unwrap();
        assert!(o.w <= 640 && o.h <= 360, "{}x{}", o.w, o.h);
    }

    /// The disc max-filter `dilate` used to be: every output pixel gathers every disc offset.
    fn reference_dilate(m: &[f32], w: usize, h: usize, r: f32) -> Vec<f32> {
        let offs = disc(r);
        let mut out = vec![0.0f32; w * h];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let mut v = 0.0f32;
                for &(dx, dy, wgt) in &offs {
                    let (sx, sy) = (x + dx, y + dy);
                    if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                        v = v.max(m[sy as usize * w + sx as usize] * wgt);
                    }
                }
                out[y as usize * w + x as usize] = v;
            }
        }
        out
    }

    #[test]
    fn dilate_matches_the_gathering_max_filter() {
        let (w, h) = (37, 23);
        let m: Vec<f32> = (0..w * h).map(|i| if (i * 7919) % 11 < 3 { ((i % 5) as f32 + 1.0) / 5.0 } else { 0.0 }).collect();
        for r in [0.5, 1.0, 2.3, 4.0, 9.7] {
            assert_eq!(dilate(&m, w, h, r), reference_dilate(&m, w, h, r), "radius {r}");
        }
    }

    #[test]
    fn outline_work_is_bounded() {
        // A fully covered 4K-sized mask with the largest radius would be ~10^11 disc visits.
        let (w, h) = (3840, 2160);
        let m = vec![1.0f32; w * h];
        let started = std::time::Instant::now();
        let out = dilate(&m, w, h, MAX_OUTLINE_RADIUS);
        assert!(out.iter().all(|&v| v == 1.0));
        assert!(started.elapsed() < std::time::Duration::from_secs(60), "{:?}", started.elapsed());
    }

    #[test]
    fn outline_work_reduces_radius_for_a_mixed_mask() {
        // 55,536 covered pixels times the r=64 disc exceeds the work cap, so the radius shrinks
        // to roughly 39: the hole's center (50 px from its edge) stays clear, its rim does not.
        let (w, h) = (256, 256);
        let mut m = vec![1.0f32; w * h];
        for y in 78..178 {
            for x in 78..178 {
                m[y * w + x] = 0.0;
            }
        }
        let out = dilate(&m, w, h, MAX_OUTLINE_RADIUS);
        assert_eq!(out[128 * w + 128], 0.0);
        assert!(out[128 * w + 108] > 0.0);
    }

    #[test]
    fn outline_draws_around_text() {
        let st = CaptionStyle { background: false, outline: 4.0, outline_color: [255, 0, 0, 255], ..Default::default() };
        let o = render_caption(&cap("O"), &st, 1920, 1080).unwrap();
        assert!(o.px.chunks(4).any(|p| p[0] > 0.9 && p[1] < 0.05 && p[3] > 0.9), "red outline pixels");
    }

    #[test]
    fn track_font_is_used() {
        // the style's font used to be ignored (always Inter)
        let inter = render_caption(&cap("Hello world"), &CaptionStyle::default(), 1920, 1080).unwrap();
        let serif = CaptionStyle { font: "Noto Serif".into(), ..Default::default() };
        let serif = render_caption(&cap("Hello world"), &serif, 1920, 1080).unwrap();
        assert_ne!((inter.w, &inter.px), (serif.w, &serif.px), "Noto Serif renders like Inter");
        let mono = CaptionStyle { font: "jetbrains mono".into(), ..Default::default() };
        let mono = render_caption(&cap("Hello world"), &mono, 1920, 1080).unwrap();
        assert_ne!((inter.w, &inter.px), (mono.w, &mono.px), "JetBrains Mono renders like Inter");
    }

    #[test]
    fn unknown_or_empty_font_falls_back_to_inter() {
        let inter = render_caption(&cap("Hello"), &CaptionStyle::default(), 1280, 720).unwrap();
        for font in ["", "  ", "No Such Font 123"] {
            let st = CaptionStyle { font: font.into(), ..Default::default() };
            assert_eq!(render_caption(&cap("Hello"), &st, 1280, 720), Some(inter.clone()), "font {font:?}");
        }
    }

    /// A second copy of `render_caption` with the SemiBold face inlined, so an edit to the real one
    /// that nobody mirrors breaks the identity test and has to be explained. It is not a stored
    /// golden: both copies are code, so a defect they share is invisible here, which is how #3363
    /// survived 240 cases. Mirrored for the caption box settings (#3354-#3358) and for the margin fix
    /// (#3363), each time with a note saying that the difference is intended.
    #[allow(clippy::needless_range_loop)]
    fn reference_render_caption(c: &Caption, style: &CaptionStyle, w: usize, h: usize) -> Option<Overlay> {
        if w == 0 || h == 0 {
            return None;
        }
        let scale = h as f32 / 1080.0;
        let px = (style.size.clamp(4.0, MAX_CAPTION_SIZE_1080) * scale).clamp(4.0f32.min(h as f32), h as f32);
        let max_w = w as f32 * 0.9;
        let family = if style.font.trim().is_empty() { filmcraft_text::fonts::DEFAULT_FAMILY } else { style.font.trim() };
        let ts = TextStyle { family: family.into(), style: "SemiBold".into(), size: px, ..Default::default() };
        let mut lines: Vec<String> = Vec::new();
        // (speaker names are metadata; like Premiere, they are not burned in)
        for l in c.plain_lines() {
            lines.extend(wrap(l.trim(), &ts, max_w));
        }
        lines.retain(|l| !l.is_empty());
        if lines.is_empty() {
            return None;
        }
        let vm = filmcraft_text::fonts::face(filmcraft_text::resolve(&ts.family, &ts.style).face).metrics(px);
        let (asc, desc) = (vm.ascent, vm.descent);
        let lh = px * style.line_spacing.clamp(0.8, 4.0);
        let pad_x = (px * 0.3).round();
        let block_h = lh * lines.len() as f32;
        let (line_override, align_override) = vtt_overrides(&c.settings);
        let align = align_override.unwrap_or(style.align);
        let margin = style.margin.clamp(0.0, 0.45) * h as f32;
        let top = match (line_override, style.anchor) {
            (Some(f), _) => (f * h as f32).min(h as f32 - block_h),
            (None, CaptionAnchor::Top) => margin,
            (None, CaptionAnchor::Middle) => (h as f32 - block_h) / 2.0,
            (None, CaptionAnchor::Bottom) => h as f32 - margin - block_h,
        }
        .max(0.0)
        .round();
        let side = w as f32 * 0.05;
        let widths: Vec<f32> = lines.iter().map(|l| filmcraft_text::measure(l, &ts)).collect();
        let xs: Vec<f32> = widths
            .iter()
            .map(|&lw| match align {
                CaptionAlign::Left => side + pad_x,
                CaptionAlign::Right => w as f32 - side - pad_x - lw,
                CaptionAlign::Center => (w as f32 - lw) / 2.0,
            })
            .collect();
        let outline = (style.outline * scale).clamp(0.0, MAX_OUTLINE_RADIUS);
        let grow = outline.ceil() + 1.0;
        let bx0 = xs.iter().zip(&widths).map(|(x, _)| x - pad_x - grow).fold(f32::MAX, f32::min).floor();
        let bx1 = xs.iter().zip(&widths).map(|(x, lw)| x + lw + pad_x + grow).fold(f32::MIN, f32::max).ceil();
        let by0 = (top - grow).floor();
        let by1 = (top + block_h + grow).ceil();
        // Text can be wider than the frame (an unbroken imported WebVTT word, for example). Raster
        // only the visible intersection; `draw` receives the original coordinates and clips into it.
        // Mirrored at #3363: the lines used to be laid out from this shadowed `top`, which raised
        // the text and the box by the outline grow. That shift is the intended change of that fix,
        // and this copy is here so the next edit to `render_caption` has to say so out loud.
        let ov_left = bx0.clamp(0.0, w as f32);
        let ov_top = by0.clamp(0.0, h as f32);
        let ov_right = bx1.clamp(0.0, w as f32);
        let ov_bottom = by1.clamp(0.0, h as f32);
        if ov_right <= ov_left || ov_bottom <= ov_top {
            return None;
        }
        let (ox, oy) = (ov_left as i32, ov_top as i32);
        let (ow, oh) = ((ov_right - ov_left) as usize, (ov_bottom - ov_top) as usize);
        if ow.checked_mul(oh).is_none_or(|pixels| pixels > MAX_OVERLAY_PIXELS) {
            return None;
        }
        let mut cover = vec![0.0f32; ow * oh];
        let mut bg = vec![0.0f32; ow * oh];
        for (i, line) in lines.iter().enumerate() {
            let lt = top + lh * i as f32;
            if style.background && style.background_color[3] > 0 {
                let (x0, x1) = (xs[i] - pad_x, xs[i] + widths[i] + pad_x);
                let (y0, y1) = (lt, lt + lh);
                for y in (y0.floor() as i32).max(oy)..(y1.ceil() as i32).min(oy + oh as i32) {
                    let fy = ((y as f32 + 1.0).min(y1) - (y as f32).max(y0)).clamp(0.0, 1.0);
                    for x in (x0.floor() as i32).max(ox)..(x1.ceil() as i32).min(ox + ow as i32) {
                        let fx = ((x as f32 + 1.0).min(x1) - (x as f32).max(x0)).clamp(0.0, 1.0);
                        let j = (y - oy) as usize * ow + (x - ox) as usize;
                        bg[j] = (bg[j] + fx * fy).min(1.0);
                    }
                }
            }
            let baseline = lt + (lh - (asc + desc)) / 2.0 + asc;
            let l = layout(line, &ts, &ParagraphStyle::default());
            let mut m = filmcraft_text::Mask { w: ow, h: oh, a: std::mem::take(&mut cover) };
            render::draw(&l, &render::at(xs[i], baseline.round()), &mut m, (ox, oy));
            cover = m.a;
        }
        let stroke = if outline > 0.0 { dilate(&cover, ow, oh, outline) } else { Vec::new() };
        let (tc, bc, oc) = (lin(style.color), lin(style.background_color), lin(style.outline_color));
        let mut out = vec![0.0f32; ow * oh * 4];
        for j in 0..ow * oh {
            let mut p = [0.0f32; 4];
            let over = |p: &mut [f32; 4], c: [f32; 4], a: f32| {
                if a > 0.0 {
                    for k in 0..4 {
                        p[k] = c[k] * a + p[k] * (1.0 - c[3] * a);
                    }
                }
            };
            over(&mut p, bc, bg[j]);
            if !stroke.is_empty() {
                over(&mut p, oc, stroke[j]);
            }
            over(&mut p, tc, cover[j]);
            out[j * 4..j * 4 + 4].copy_from_slice(&p);
        }
        Some(Overlay { x: ox, y: oy, w: ow, h: oh, px: out })
    }

    /// Styles and captions existing projects use, at the frame sizes they are drawn at.
    fn reference_cases() -> Vec<(Caption, CaptionStyle, usize, usize)> {
        let (long, unbroken) = ("word ".repeat(40), "x".repeat(300));
        let texts = ["Hello world", "Two\nlines here", long.as_str(), unbroken.as_str(), "<i>Styled</i> &amp; done"];
        let styles = [
            CaptionStyle::default(),
            CaptionStyle { anchor: CaptionAnchor::Top, align: CaptionAlign::Left, size: 40.0, ..Default::default() },
            CaptionStyle { anchor: CaptionAnchor::Middle, align: CaptionAlign::Right, line_spacing: 1.6, ..Default::default() },
            CaptionStyle { outline: 3.0, background_color: [20, 40, 200, 128], margin: 0.31, ..Default::default() },
            CaptionStyle { background: false, font: "Noto Serif".into(), ..Default::default() },
            CaptionStyle { size: 200.0, margin: 0.0, anchor: CaptionAnchor::Top, ..Default::default() },
        ];
        let mut out = Vec::new();
        for (w, h) in [(1920, 1080), (1280, 720), (1080, 1920), (640, 360)] {
            for st in &styles {
                for t in texts {
                    let mut c = cap(t);
                    out.push((c.clone(), st.clone(), w, h));
                    c.settings = "line:30% align:end".into();
                    out.push((c, st.clone(), w, h));
                }
            }
        }
        out
    }

    #[test]
    fn default_style_renders_like_the_reference() {
        for (c, st, w, h) in reference_cases() {
            assert_eq!(render_caption(&c, &st, w, h), reference_render_caption(&c, &st, w, h), "{:?} {w}x{h} {st:?}", c.text);
        }
    }

    #[test]
    fn font_style_is_used() {
        // two styles of one family differ; an empty style is the default SemiBold
        let semi = render_caption(&cap("Hello world"), &CaptionStyle::default(), 1920, 1080).unwrap();
        for style in ["Regular", "Bold"] {
            let st = CaptionStyle { font_style: style.into(), ..Default::default() };
            let o = render_caption(&cap("Hello world"), &st, 1920, 1080).unwrap();
            assert_ne!((o.w, &o.px), (semi.w, &semi.px), "{style} renders like SemiBold");
        }
        let empty = CaptionStyle { font_style: " ".into(), ..Default::default() };
        assert_eq!(render_caption(&cap("Hello world"), &empty, 1920, 1080), Some(semi.clone()));
        // a style the family lacks falls back to the nearest weight, like graphic text
        let missing = CaptionStyle { font_style: "No Such Style".into(), ..Default::default() };
        assert!(render_caption(&cap("Hello world"), &missing, 1920, 1080).is_some());
    }

    /// Words are split on any whitespace (a tab too), and unspaced scripts a character at a time.
    #[test]
    fn words_split_on_whitespace_and_unspaced_scripts() {
        let lines = |s: &str| vec![s.to_string()];
        assert_eq!(spoken_word(&lines("one\ttwo"), 0.25), Some((0, 0..3)));
        assert_eq!(spoken_word(&lines("one\ttwo"), 0.75), Some((0, 4..7)));
        let ja = "\u{4eca}\u{65e5}\u{306f}";
        assert_eq!(spoken_word(&lines(ja), 0.1), Some((0, 0..3)));
        assert_eq!(spoken_word(&lines(ja), 0.9), Some((0, 6..9)));
        assert_eq!(word_ranges("a  b\u{3000}c"), vec![(0..1, 1), (3..4, 1), (7..8, 1)]);
        assert_eq!(word_ranges(""), vec![]);
        assert_eq!(word_ranges(" \t "), vec![]);
    }

    /// Ideographs outside the Basic Multilingual Plane are timed one at a time, like the others.
    #[test]
    fn supplementary_ideographs_are_timed_one_at_a_time() {
        let line = vec!["\u{20bb7}\u{20bb7}\u{91ce}".to_string()];
        assert_eq!(spoken_word(&line, 0.4), Some((0, 4..8)));
        assert_eq!(word_ranges("\u{20bb7}\u{20bb7}"), vec![(0..4, 1), (4..8, 1)]);
    }

    /// A combining mark stays with its base: "が" and "か" + U+3099 are one character each, so the
    /// same progress highlights the same "は" in both spellings.
    #[test]
    fn a_combining_mark_is_timed_with_its_base() {
        for text in ["\u{304c}\u{306f}", "\u{304b}\u{3099}\u{306f}"] {
            let line = vec![text.to_string()];
            let (_, r) = spoken_word(&line, 0.6).unwrap_or_default();
            assert_eq!(text.get(r), Some("\u{306f}"), "{text:?}");
        }
        // in spaced text too: an accent written as a combining mark counts once
        assert_eq!(word_ranges("cafe\u{301} au"), vec![(0..6, 4), (7..9, 2)]);
    }

    /// A highlight in the text's own colour draws exactly what plain captions draw: the word's
    /// edges are not composited twice.
    #[test]
    fn a_highlight_in_the_text_colour_changes_nothing() {
        let c = cap("one two three");
        let plain = CaptionStyle { background: false, outline: 0.0, ..Default::default() };
        let same = CaptionStyle { highlight: Some(plain.color), ..plain.clone() };
        assert_eq!(render_caption_at(&c, &same, 1280, 720, Some(0.5)), render_caption(&c, &plain, 1280, 720));
    }

    /// In a right-to-left line the logically last word is drawn on the left: the highlight
    /// follows the word as drawn, not its logical position.
    #[test]
    fn the_highlight_follows_right_to_left_text() {
        let c = cap("\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}");
        let st = CaptionStyle { background: false, highlight: Some([255, 200, 0, 255]), ..Default::default() };
        let o = render_caption_at(&c, &st, 1280, 720, Some(0.9)).unwrap();
        let cols = |hl: bool| -> Vec<usize> {
            (0..o.w * o.h).filter(|j| o.px[j * 4 + 3] > 0.5 && (o.px[j * 4 + 2] < 0.5 * o.px[j * 4]) == hl).map(|j| j % o.w).collect()
        };
        let (hl, rest) = (cols(true), cols(false));
        assert!(!hl.is_empty() && !rest.is_empty());
        let mean = |v: &[usize]| v.iter().sum::<usize>() as f64 / v.len() as f64;
        assert!(mean(&hl) < mean(&rest), "the last word of a Hebrew line is on its left");
    }

    /// Animated captions: with a highlight colour the word being spoken
    /// is drawn in it, moving through the caption as it plays; without one nothing changes.
    #[test]
    fn the_spoken_word_is_highlighted_as_the_caption_plays() {
        let c = cap("one two three four");
        let plain = CaptionStyle { background: false, ..Default::default() };
        let animated = CaptionStyle { highlight: Some([255, 200, 0, 255]), ..plain.clone() };
        let (w, h) = (1280, 720);
        assert_eq!(render_caption_at(&c, &plain, w, h, Some(0.5)), render_caption(&c, &plain, w, h), "no colour: plain captions");
        let yellow =
            |o: &Overlay| -> Vec<usize> { (0..o.w * o.h).filter(|j| o.px[j * 4 + 3] > 0.5 && o.px[j * 4 + 2] < 0.5 * o.px[j * 4]).map(|j| j % o.w).collect() };
        let early = render_caption_at(&c, &animated, w, h, Some(0.05)).unwrap();
        let late = render_caption_at(&c, &animated, w, h, Some(0.95)).unwrap();
        let (e, l) = (yellow(&early), yellow(&late));
        assert!(!e.is_empty() && !l.is_empty(), "a word is highlighted");
        let mean = |v: &[usize]| v.iter().sum::<usize>() as f32 / v.len() as f32;
        assert!(mean(&e) + 40.0 < mean(&l), "the highlight moves right as the caption plays");
        // the coloured word covers the word itself: no white of it shows beside the highlight
        // (it was drawn a space to the left)
        let white_right_of =
            |o: &Overlay, x0: usize| (0..o.w * o.h).filter(|j| j % o.w > x0 && o.px[j * 4 + 3] > 0.5 && o.px[j * 4 + 2] > 0.8 * o.px[j * 4]).count();
        let last_x = *l.iter().max().unwrap();
        assert_eq!(white_right_of(&late, last_x + 2), 0, "the last word is entirely highlighted");
        assert_eq!(spoken_word(&["one two".into()], 0.0), Some((0, 0..3)));
        assert_eq!(spoken_word(&["one two".into()], 1.0), Some((0, 4..7)));
        assert_eq!(spoken_word(&["one".into(), "two".into()], 0.99), Some((1, 0..3)));
        for f in [f32::NAN, f32::INFINITY, -1.0, 2.0] {
            let _ = render_caption_at(&c, &animated, w, h, Some(f));
        }
        assert_eq!(spoken_word(&[], 0.5), None);
        assert_eq!(spoken_word(&["  ".into()], 0.5), None);
    }

    /// Without a highlight colour no style animates: every animation draws plain captions, and
    /// odd progress values are harmless in every style.
    #[test]
    fn animation_styles_need_a_highlight_colour() {
        let c = cap("one two three");
        let plain = CaptionStyle { background: false, ..Default::default() };
        let (w, h) = (1280, 720);
        for animation in CaptionAnimation::ALL {
            let st = CaptionStyle { animation, ..plain.clone() };
            assert_eq!(render_caption_at(&c, &st, w, h, Some(0.5)), render_caption(&c, &plain, w, h), "{animation:?}");
            let animated = CaptionStyle { highlight: Some([255, 200, 0, 255]), ..st };
            for f in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 2.0] {
                let _ = render_caption_at(&c, &animated, w, h, Some(f));
            }
        }
    }

    /// Karaoke fills each line progressively in reading order instead of lighting a single word:
    /// the tinted region reaches further right as the caption plays, and nothing is tinted at the
    /// start.
    #[test]
    fn karaoke_sweeps_the_highlight_across_the_line() {
        let c = cap("one two three");
        let plain = CaptionStyle { background: false, ..Default::default() };
        let karaoke = CaptionStyle { highlight: Some([255, 200, 0, 255]), animation: CaptionAnimation::Karaoke, ..plain.clone() };
        let (w, h) = (1280, 720);
        assert_eq!(render_caption_at(&c, &karaoke, w, h, Some(0.0)), render_caption(&c, &plain, w, h), "at the start nothing is tinted");
        let early = render_caption_at(&c, &karaoke, w, h, Some(0.35)).unwrap();
        let late = render_caption_at(&c, &karaoke, w, h, Some(0.85)).unwrap();
        let (e, l) = (tinted(&early), tinted(&late));
        assert!(!e.is_empty() && !l.is_empty(), "the sweep tints text");
        let rightmost = |px: &[usize], ow: usize| px.iter().map(|&j| j % ow).max().unwrap_or(0);
        assert!(rightmost(&e, early.w) + 20 < rightmost(&l, late.w), "the tinted edge moves right");
        assert!(l.len() > e.len() * 2, "more of the line is tinted later: {} vs {}", e.len(), l.len());
        // right-to-left lines fill from the right
        let he = cap("\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}");
        let mean_x = |o: &Overlay| {
            let px = tinted(o);
            assert!(!px.is_empty());
            px.iter().map(|&j| (j % o.w) as f32).sum::<f32>() / px.len() as f32
        };
        let rtl_early = render_caption_at(&he, &karaoke, w, h, Some(0.3)).unwrap();
        let rtl_late = render_caption_at(&he, &karaoke, w, h, Some(0.8)).unwrap();
        assert!(mean_x(&rtl_late) < mean_x(&rtl_early), "a right-to-left line fills from the right");
        assert_eq!(karaoke_fills(&["a b".into(), "c d".into()], 0.0), vec![0.0, 0.0]);
        let half = karaoke_fills(&["a b".into(), "c d".into()], 0.5);
        assert!((half[0] - 1.0).abs() < 1e-6 && half[1].abs() < 1e-6, "{half:?}");
        let three_quarters = karaoke_fills(&["a b".into(), "c d".into()], 0.75);
        assert!((three_quarters[1] - 0.5).abs() < 1e-6, "{three_quarters:?}");
    }

    /// Pop enlarges the spoken word around its own centre mid-word, then settles back.
    #[test]
    fn pop_enlarges_the_spoken_word_mid_word() {
        let c = cap("Pop");
        let plain = CaptionStyle { background: false, ..Default::default() };
        let (w, h) = (1280, 720);
        let style = |animation| CaptionStyle { highlight: Some([255, 200, 0, 255]), animation, ..plain.clone() };
        let extent = |o: &Overlay| -> (usize, usize) {
            let px = tinted(o);
            assert!(!px.is_empty());
            let xs: Vec<usize> = px.iter().map(|&j| j % o.w).collect();
            let ys: Vec<usize> = px.iter().map(|&j| j / o.w).collect();
            (xs.iter().max().unwrap() - xs.iter().min().unwrap(), ys.iter().max().unwrap() - ys.iter().min().unwrap())
        };
        let highlight = render_caption_at(&c, &style(CaptionAnimation::Highlight), w, h, Some(0.5)).unwrap();
        let pop = render_caption_at(&c, &style(CaptionAnimation::Pop), w, h, Some(0.5)).unwrap();
        let (hw, hh) = extent(&highlight);
        let (pw, ph) = extent(&pop);
        assert!(pw > hw && ph > hh, "the spoken word grows: {pw}x{ph} vs {hw}x{hh}");
    }

    /// Reveal shows the words already spoken and hides the ones still to come.
    #[test]
    fn reveal_hides_words_not_yet_spoken() {
        let c = cap("one two three");
        let plain = CaptionStyle { background: false, ..Default::default() };
        let (w, h) = (1280, 720);
        let style = |animation| CaptionStyle { highlight: Some([255, 200, 0, 255]), animation, ..plain.clone() };
        let ink = |o: &Overlay| o.px.chunks(4).filter(|p| p[3] > 0.05).count();
        let rightmost = |o: &Overlay| -> usize { (0..o.w * o.h).filter(|&j| o.px[j * 4 + 3] > 0.05).map(|j| j % o.w).max().unwrap_or(0) };
        let early = render_caption_at(&c, &style(CaptionAnimation::Reveal), w, h, Some(0.1)).unwrap();
        let mid = render_caption_at(&c, &style(CaptionAnimation::Reveal), w, h, Some(0.5)).unwrap();
        let full = render_caption_at(&c, &style(CaptionAnimation::Reveal), w, h, Some(1.0)).unwrap();
        let highlight = render_caption_at(&c, &style(CaptionAnimation::Highlight), w, h, Some(0.5)).unwrap();
        assert!(ink(&mid) < ink(&highlight), "words not yet spoken are hidden");
        assert!(ink(&full) > ink(&mid), "more words appear as the caption plays");
        assert!(rightmost(&early) + 20 < rightmost(&full), "later words stay hidden until spoken");
    }

    /// Pulse fades the spoken word down mid-pulse and back up; each pulse starts at full opacity.
    #[test]
    fn pulse_fades_the_spoken_word_in_and_out() {
        let c = cap("Pulse");
        let plain = CaptionStyle { background: false, ..Default::default() };
        let (w, h) = (1280, 720);
        let st = CaptionStyle { highlight: Some([255, 200, 0, 255]), animation: CaptionAnimation::Pulse, ..plain.clone() };
        let peak = |progress: f32| -> f32 { render_caption_at(&c, &st, w, h, Some(progress)).unwrap().px.chunks(4).map(|p| p[3]).fold(0.0f32, f32::max) };
        // "Pulse" has five characters and a weight of six: a quarter of the caption is a quarter through the word
        let dim = peak(0.25);
        let bright = peak(0.5);
        assert!(bright > 0.9, "at its peak the word is opaque: {bright}");
        assert!(dim < bright * 0.6, "mid-pulse the word is faded: {dim} vs {bright}");
        assert!((peak(0.0) - 1.0).abs() < 0.01, "a pulse starts at full opacity");
        // Speed sets the cycles per word: at twice the speed the quarter point is a bright peak.
        let fast = CaptionStyle { animation_speed: 2.0, ..st.clone() };
        let fast_peak = render_caption_at(&c, &fast, w, h, Some(0.25)).unwrap().px.chunks(4).map(|p| p[3]).fold(0.0f32, f32::max);
        assert!(fast_peak > dim * 2.0, "speed changes the pulse rate: {fast_peak} vs {dim}");
    }

    /// Bounce lifts the spoken word and settles back; intensity scales the lift and Entry mode
    /// plays the bounce at the word's start and rests at its normal height for the rest.
    #[test]
    fn bounce_lifts_the_spoken_word_by_intensity_and_mode() {
        let c = cap("Bounce");
        let (w, h) = (1920, 1080);
        let top = |o: &Overlay| frame_bounds(o, &tinted(o))[1];
        let highlight = render_caption_at(&c, &animated(CaptionAnimation::Highlight), w, h, Some(0.5)).unwrap();
        let bounce = render_caption_at(&c, &animated(CaptionAnimation::Bounce), w, h, Some(0.5)).unwrap();
        assert!(top(&bounce) + 8 < top(&highlight), "the spoken word bounces up: {} vs {}", top(&bounce), top(&highlight));
        let strong = CaptionStyle { animation_intensity: 2.0, ..animated(CaptionAnimation::Bounce) };
        let stronger = render_caption_at(&c, &strong, w, h, Some(0.5)).unwrap();
        assert!(top(&stronger) + 5 < top(&bounce), "intensity scales the bounce: {} vs {}", top(&stronger), top(&bounce));
        // At mid-word the Entry-mode bounce has finished and the word rests at its normal height.
        let entry = CaptionStyle { animation_mode: CaptionAnimationMode::Entry, ..animated(CaptionAnimation::Bounce) };
        let settled = render_caption_at(&c, &entry, w, h, Some(0.5)).unwrap();
        assert!((top(&settled) - top(&highlight)).abs() <= 1, "entry mode rests after the word starts: {} vs {}", top(&settled), top(&highlight));
    }

    /// A pill sits as a rounded highlight-coloured backdrop behind the spoken word, which keeps
    /// the text colour; the highlight style instead tints the word itself.
    #[test]
    fn pill_draws_a_backdrop_behind_plain_text() {
        let c = cap("Pill");
        let (w, h) = (1280, 720);
        let highlight = render_caption_at(&c, &animated(CaptionAnimation::Highlight), w, h, Some(0.5)).unwrap();
        let pill = render_caption_at(&c, &animated(CaptionAnimation::Pill), w, h, Some(0.5)).unwrap();
        let white = |o: &Overlay| {
            (0..o.w * o.h)
                .filter(|&j| {
                    let p = &o.px[j * 4..j * 4 + 4];
                    p[3] > 0.9 && p[2] > 0.7 * p[0]
                })
                .count()
        };
        assert_eq!(white(&highlight), 0, "the highlighted word itself has no white");
        assert!(white(&pill) > 100, "the pill keeps the text colour: {}", white(&pill));
        let (hy, py) = (tinted(&highlight), tinted(&pill));
        assert!(py.len() > hy.len() * 2, "the pill paints a backdrop: {} vs {}", py.len(), hy.len());
        let (hb, pb) = (frame_bounds(&highlight, &hy), frame_bounds(&pill, &py));
        assert!(pb[2] - pb[0] > hb[2] - hb[0] && pb[3] - pb[1] > hb[3] - hb[1], "the pill surrounds the word: {pb:?} vs {hb:?}");
    }

    /// Typewriter reveals characters one at a time; the newest character is tinted and later
    /// characters stay hidden until their turn.
    #[test]
    fn typewriter_reveals_characters_in_order() {
        let c = cap("abc def");
        let st = animated(CaptionAnimation::Typewriter);
        let (w, h) = (1920, 1080);
        let ink = |o: &Overlay| (0..o.w * o.h).filter(|&j| o.px[j * 4 + 3] > 0.05).collect::<Vec<_>>();
        let start = render_caption_at(&c, &st, w, h, Some(0.0)).unwrap();
        assert!(ink(&start).is_empty(), "nothing is typed at the start");
        let early = render_caption_at(&c, &st, w, h, Some(0.3)).unwrap();
        let full = render_caption_at(&c, &st, w, h, Some(1.0)).unwrap();
        let (ei, fi) = (ink(&early), ink(&full));
        assert!(!ei.is_empty() && fi.len() > ei.len(), "more characters appear as the caption plays: {} vs {}", fi.len(), ei.len());
        assert!(frame_bounds(&early, &ei)[2] + 20 < frame_bounds(&full, &fi)[2], "the line grows to the right");
        let (et, ft) = (tinted(&early), tinted(&full));
        assert!(!et.is_empty() && !ft.is_empty(), "the newest character is tinted");
        assert!(mean_frame(&early, &et).0 + 20.0 < mean_frame(&full, &ft).0, "the tint follows the typing");
    }

    /// Slide brings the spoken word in from the chosen side, fading in; at the end of the word it
    /// rests opaque in its normal place.
    #[test]
    fn slide_enters_from_the_chosen_side_and_fades_in() {
        let c = cap("Slide");
        let (w, h) = (1920, 1080);
        let highlight = render_caption_at(&c, &animated(CaptionAnimation::Highlight), w, h, Some(0.25)).unwrap();
        let hp = tinted(&highlight);
        let (hx, hy) = mean_frame(&highlight, &hp);
        let slide = |direction| {
            let st = CaptionStyle { animation_direction: direction, ..animated(CaptionAnimation::Slide) };
            render_caption_at(&c, &st, w, h, Some(0.25)).unwrap()
        };
        for (direction, assert_side) in
            [(CaptionDirection::Bottom, 0usize), (CaptionDirection::Top, 1), (CaptionDirection::Left, 2), (CaptionDirection::Right, 3)]
        {
            let o = slide(direction);
            let px = tinted(&o);
            assert!(!px.is_empty(), "{direction:?}");
            let (x, y) = mean_frame(&o, &px);
            let delta = |a: f32, b: f32| if assert_side == 0 || assert_side == 3 { a - b } else { b - a };
            let moved = match assert_side {
                0 => delta(y, hy),
                1 => delta(y, hy),
                2 => delta(x, hx),
                _ => delta(x, hx),
            };
            assert!(moved > 10.0, "{direction:?}: enters from its side ({moved} px)");
            let peak = o.px.chunks(4).map(|p| p[3]).fold(0.0f32, f32::max);
            assert!(peak > 0.2 && peak < 0.85, "{direction:?}: fading in ({peak})");
        }
        // At the end of the word the slide has finished.
        let st = animated(CaptionAnimation::Slide);
        let start = render_caption_at(&c, &st, w, h, Some(0.0)).unwrap();
        assert!(tinted(&start).is_empty(), "the word starts faded out");
        let done = render_caption_at(&c, &st, w, h, Some(1.0)).unwrap();
        let normal = render_caption_at(&c, &animated(CaptionAnimation::Highlight), w, h, Some(1.0)).unwrap();
        let (dx, dy) = mean_frame(&done, &tinted(&done));
        let (nx, ny) = mean_frame(&normal, &tinted(&normal));
        assert!((dx - nx).abs() < 2.0 && (dy - ny).abs() < 2.0, "the slide settles at the word's place: ({dx},{dy}) vs ({nx},{ny})");
    }

    /// Zoom grows the spoken word as it is spoken; at zero intensity it is the plain highlighted
    /// word.
    #[test]
    fn zoom_grows_the_spoken_word_with_intensity() {
        let c = cap("Zoom");
        let (w, h) = (1920, 1080);
        let width = |o: &Overlay| {
            let b = frame_bounds(o, &tinted(o));
            b[2] - b[0]
        };
        let highlight = render_caption_at(&c, &animated(CaptionAnimation::Highlight), w, h, Some(0.5)).unwrap();
        let half = render_caption_at(&c, &animated(CaptionAnimation::Zoom), w, h, Some(0.5)).unwrap();
        let end = render_caption_at(&c, &animated(CaptionAnimation::Zoom), w, h, Some(1.0)).unwrap();
        assert!(width(&half) > width(&highlight) + 1, "the spoken word grows: {} vs {}", width(&half), width(&highlight));
        assert!(width(&end) > width(&half) + 1, "it keeps growing: {} vs {}", width(&end), width(&half));
        let zero = CaptionStyle { animation_intensity: 0.0, ..animated(CaptionAnimation::Zoom) };
        let still = render_caption_at(&c, &zero, w, h, Some(1.0)).unwrap();
        assert_eq!(width(&still), width(&highlight), "zero intensity turns the motion off");
    }

    /// Shake jitters the spoken word side to side; speed sets how many shakes fit in the word.
    #[test]
    fn shake_jitters_the_spoken_word_at_the_set_speed() {
        let c = cap("Shake");
        let (w, h) = (1920, 1080);
        let mean_x = |o: &Overlay| mean_frame(o, &tinted(o)).0;
        let highlight = render_caption_at(&c, &animated(CaptionAnimation::Highlight), w, h, Some(0.125)).unwrap();
        let base = mean_x(&highlight);
        let right = render_caption_at(&c, &animated(CaptionAnimation::Shake), w, h, Some(0.125)).unwrap();
        let left = render_caption_at(&c, &animated(CaptionAnimation::Shake), w, h, Some(0.375)).unwrap();
        assert!(mean_x(&right) > base + 2.0, "first half of the shake moves right: {} vs {base}", mean_x(&right));
        assert!(mean_x(&left) < base - 2.0, "second half moves left: {} vs {base}", mean_x(&left));
        let fast = CaptionStyle { animation_speed: 2.0, ..animated(CaptionAnimation::Shake) };
        let centered = render_caption_at(&c, &fast, w, h, Some(0.125)).unwrap();
        assert!((mean_x(&centered) - base).abs() < 1.5, "twice the speed has swayed back by the same moment: {} vs {base}", mean_x(&centered));
    }

    /// Glow paints a halo in the highlight colour around the spoken word, which keeps the text
    /// colour; zero intensity leaves the plain word with no halo.
    #[test]
    fn glow_halo_surrounds_the_spoken_word() {
        let c = cap("Glow");
        let (w, h) = (1920, 1080);
        let highlight = render_caption_at(&c, &animated(CaptionAnimation::Highlight), w, h, Some(0.5)).unwrap();
        let glow = render_caption_at(&c, &animated(CaptionAnimation::Glow), w, h, Some(0.5)).unwrap();
        let white = |o: &Overlay| {
            (0..o.w * o.h)
                .filter(|&j| {
                    let p = &o.px[j * 4..j * 4 + 4];
                    p[3] > 0.9 && p[2] > 0.7 * p[0]
                })
                .count()
        };
        let (hp, gp) = (tinted(&highlight), tinted(&glow));
        assert!(!hp.is_empty() && white(&highlight) == 0, "the highlight style tints the word itself");
        assert!(!gp.is_empty(), "the halo is tinted");
        assert!(white(&glow) > 100, "the word keeps the text colour in front of its halo");
        let (hb, gb) = (frame_bounds(&highlight, &hp), frame_bounds(&glow, &gp));
        assert!(gb[2] - gb[0] > hb[2] - hb[0] && gb[3] - gb[1] > hb[3] - hb[1], "the halo extends past the word: {gb:?} vs {hb:?}");
        let off = CaptionStyle { animation_intensity: 0.0, ..animated(CaptionAnimation::Glow) };
        let still = render_caption_at(&c, &off, w, h, Some(0.5)).unwrap();
        assert!(tinted(&still).is_empty(), "zero intensity leaves no halo");
        assert!(white(&still) > 100, "and the plain text remains");
    }

    /// An underline grows beneath the spoken word over the word's time.
    #[test]
    fn underline_grows_beneath_the_spoken_word() {
        let c = cap("Underline");
        let (w, h) = (1920, 1080);
        let highlight = render_caption_at(&c, &animated(CaptionAnimation::Highlight), w, h, Some(0.5)).unwrap();
        let below = frame_bounds(&highlight, &tinted(&highlight))[3] + 1;
        let count_below = |o: &Overlay| tinted(o).into_iter().filter(|&j| frame_xy(o, j).1 > below).count();
        let half = render_caption_at(&c, &animated(CaptionAnimation::Underline), w, h, Some(0.5)).unwrap();
        let full = render_caption_at(&c, &animated(CaptionAnimation::Underline), w, h, Some(1.0)).unwrap();
        let (h_count, f_count) = (count_below(&half), count_below(&full));
        assert!(h_count > 0, "an underline is drawn below the text");
        assert!(f_count > h_count * 3 / 2, "the underline grows with the word: {f_count} vs {h_count}");
    }

    /// Spin rocks the spoken word around its centre: one side dips early and lifts late.
    #[test]
    fn spin_rocks_the_spoken_word_around_its_centre() {
        let c = cap("Spin");
        let (w, h) = (1920, 1080);
        let right_edge_y = |o: &Overlay| {
            let px = tinted(o);
            let max_x = px.iter().map(|&j| frame_xy(o, j).0).max().unwrap_or(0);
            let edge: Vec<usize> = px.into_iter().filter(|&j| frame_xy(o, j).0 >= max_x - 3).collect();
            assert!(!edge.is_empty());
            mean_frame(o, &edge).1
        };
        let tilted_right = render_caption_at(&c, &animated(CaptionAnimation::Spin), w, h, Some(0.25)).unwrap();
        let tilted_left = render_caption_at(&c, &animated(CaptionAnimation::Spin), w, h, Some(0.75)).unwrap();
        assert!(
            right_edge_y(&tilted_right) > right_edge_y(&tilted_left) + 2.0,
            "the word rocks around its centre: {} vs {}",
            right_edge_y(&tilted_right),
            right_edge_y(&tilted_left)
        );
    }

    /// Rainbow paints the caption through the colour wheel along the line, independent of the
    /// highlight colour, and moves with time.
    #[test]
    fn rainbow_colours_the_text_along_the_line_and_over_time() {
        let c = cap("rainbow colours");
        let (w, h) = (1920, 1080);
        let st = animated(CaptionAnimation::Rainbow);
        let o = render_caption_at(&c, &st, w, h, Some(0.2)).unwrap();
        let count = |which: usize| {
            o.px.chunks(4)
                .filter(|p| {
                    let (a, b) = (p[(which + 1) % 3], p[(which + 2) % 3]);
                    p[3] > 0.9 && p[which] > 1.5 * a && p[which] > 1.5 * b
                })
                .count()
        };
        let (r, g, b) = (count(0), count(1), count(2));
        assert!(r > 20 && g > 20 && b > 20, "red, green and blue hues all appear: {r}, {g}, {b}");
        let other = CaptionStyle { highlight: Some([255, 0, 255, 255]), ..st.clone() };
        assert_eq!(render_caption_at(&c, &other, w, h, Some(0.2)), Some(o.clone()), "rainbow does not use the highlight colour");
        assert_ne!(render_caption_at(&c, &st, w, h, Some(0.6)).unwrap(), o, "the colours advance with time");
    }

    #[test]
    fn hidden_track_draws_nothing() {
        let mut t = CaptionTrack::new(TrackId(1), "S".into(), CaptionFormat::Subtitle);
        t.captions.push(cap("x"));
        assert!(track_overlay(&t, Tick(5), 100, 100).is_some());
        t.enabled = false;
        assert!(track_overlay(&t, Tick(5), 100, 100).is_none());
    }
}
