//! Paragraph layout: font fallback, bidi (UAX #9), shaping (OpenType via harfrust: kerning,
//! ligatures, mark positioning, complex scripts), line breaking (UAX #14), alignment, leading,
//! tracking, baseline shift, all caps / small caps, underline, strikethrough. Results are cached.
//!
//! **Per-character styles** ([`layout_rich`]): [`StyleRun`]s give byte ranges their own
//! [`TextStyle`] (font, size, tracking, baseline shift, faux bold / italic, caps, underline,
//! strikethrough).
//! Runs split shaping items, lines grow to fit the largest run, and every [`Glyph`] carries the
//! index of the style it was set in (`run`: 0 = the base style, `i + 1` = `runs[i]`), so renderers
//! can colour runs.
//!
//! Coordinates are pixels, y down. For **point text** (`ParagraphStyle::width == None`) the
//! origin is the alignment point on the first baseline: x = 0 is the left edge (left / justify),
//! the centre (centre) or the right edge (right). For **area text** (`width == Some(w)`) the
//! origin is the top-left of the text box and lines wrap at `w`.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

use harfrust::{Direction, Feature, Tag, UnicodeBuffer};
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;

use crate::fonts::{self, FaceId, Resolved};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Caps {
    #[default]
    Normal,
    All,
    Small,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

/// Character formatting.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub family: String,
    pub style: String,
    /// Font size in pixels.
    pub size: f32,
    /// Tracking in 1/1000 em (added after every cluster).
    pub tracking: f32,
    /// Metric kerning (`kern`).
    pub kerning: bool,
    /// Standard ligatures (`liga`, `clig`).
    pub ligatures: bool,
    /// Baseline shift in pixels (positive = up).
    pub baseline_shift: f32,
    pub faux_bold: bool,
    pub faux_italic: bool,
    pub caps: Caps,
    pub underline: bool,
    pub strikethrough: bool,
    /// 縦中横 (horizontal in vertical): in vertical text, 2–4 consecutive half-width characters of
    /// a run set with this are laid side by side across the column in one cell instead of one cell
    /// each. Ignored in horizontal text.
    pub tate_chu_yoko: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            family: fonts::DEFAULT_FAMILY.into(),
            style: "Regular".into(),
            size: 100.0,
            tracking: 0.0,
            kerning: true,
            ligatures: true,
            baseline_shift: 0.0,
            faux_bold: false,
            faux_italic: false,
            caps: Caps::Normal,
            underline: false,
            strikethrough: false,
            tate_chu_yoko: false,
        }
    }
}

/// Paragraph formatting.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParagraphStyle {
    pub align: Align,
    /// Extra line spacing in pixels added to the font's natural line height (Premiere's Leading).
    pub leading: f32,
    /// Wrap width (area text); None = point text.
    pub width: Option<f32>,
    /// Box height (area text only): lines that end below it are left out, except the first.
    /// None = as tall as the text.
    pub height: Option<f32>,
    /// Base direction: None = from the first strong character.
    pub rtl: Option<bool>,
    /// Vertical text: characters stack top to bottom, paragraphs are columns laid out right to
    /// left. Alignment applies along the column (Left = top, Center, Right = bottom).
    pub vertical: bool,
}

fn hf(h: &mut impl Hasher, v: f32) {
    v.to_bits().hash(h);
}

impl Hash for TextStyle {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.family.hash(h);
        self.style.hash(h);
        hf(h, self.size);
        hf(h, self.tracking);
        hf(h, self.baseline_shift);
        (self.kerning, self.ligatures, self.faux_bold, self.faux_italic, self.caps, self.underline, self.strikethrough, self.tate_chu_yoko).hash(h);
    }
}

impl Hash for ParagraphStyle {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.align.hash(h);
        hf(h, self.leading);
        self.width.map(f32::to_bits).hash(h);
        self.height.map(f32::to_bits).hash(h);
        self.rtl.hash(h);
        self.vertical.hash(h);
    }
}

/// A positioned glyph. `(x, y)` is the glyph origin on its baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub face: FaceId,
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub size: f32,
    /// Byte offset of the cluster in the source text.
    pub cluster: usize,
    pub synth_bold: bool,
    pub synth_italic: bool,
    /// Style the glyph was set in: 0 = the base style, `i + 1` = `runs[i]` of [`layout_rich`].
    pub run: u16,
}

/// A byte range of the text set in its own style ([`layout_rich`]). Later runs win where runs
/// overlap; ranges are clamped to the text.
#[derive(Clone, Debug, PartialEq)]
pub struct StyleRun {
    pub range: Range<usize>,
    pub style: TextStyle,
}

impl Hash for StyleRun {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.range.hash(h);
        self.style.hash(h);
    }
}

/// The styles of one layout: `list[0]` is the base style, `list[i + 1]` is run `i`.
struct Styles<'a> {
    list: Vec<&'a TextStyle>,
    prim: Vec<Resolved>,
    /// Style index of every byte (None = all base style).
    per_byte: Option<Vec<u16>>,
}

impl<'a> Styles<'a> {
    fn new(text: &str, base: &'a TextStyle, runs: &'a [StyleRun]) -> Self {
        let mut list = vec![base];
        list.extend(runs.iter().map(|r| &r.style));
        let prim = list.iter().map(|s| fonts::resolve(&s.family, &s.style)).collect();
        let per_byte = (!runs.is_empty()).then(|| {
            // The last run covering a byte wins. Walking the runs backwards and painting each byte
            // once (`next` jumps over painted bytes) keeps overlapping runs from rewriting bytes.
            let n = text.len();
            let mut v = vec![0u16; n + 1];
            let mut next: Vec<usize> = (0..=n + 1).collect();
            let find = |next: &mut Vec<usize>, mut x: usize| {
                let mut root = x;
                while next[root] != root {
                    root = next[root];
                }
                while next[x] != root {
                    x = std::mem::replace(&mut next[x], root);
                }
                root
            };
            for (i, r) in runs.iter().enumerate().rev() {
                let (a, b) = (r.range.start.min(n), r.range.end.min(n));
                let mut x = find(&mut next, a);
                while x < b {
                    v[x] = (i + 1).min(u16::MAX as usize) as u16;
                    next[x] = x + 1;
                    x = find(&mut next, x + 1);
                }
            }
            v
        });
        Styles { list, prim, per_byte }
    }
    fn at(&self, byte: usize) -> usize {
        self.per_byte.as_ref().and_then(|v| v.get(byte)).map_or(0, |&i| i as usize)
    }
    fn rich(&self) -> bool {
        self.per_byte.is_some()
    }
}

/// One laid-out line.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Byte range in the source text (without the terminating newline).
    pub range: Range<usize>,
    pub baseline: f32,
    /// Left edge and width of the line's content (trailing spaces excluded).
    pub x: f32,
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
    pub glyphs: Range<usize>,
    /// Caret stops `(byte offset, x)` for every character boundary in the line, by byte offset.
    pub carets: Vec<(usize, f32)>,
    /// Byte ranges and direction of the visual runs, in visual order.
    pub runs: Vec<(Range<usize>, bool)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub glyphs: Vec<Glyph>,
    pub lines: Vec<Line>,
    /// Decoration rectangles `[x0, y0, x1, y1]`: per line its underlines, then its strikethroughs.
    pub underlines: Vec<[f32; 4]>,
    /// Style index of each decoration (parallel to `underlines`; see [`Glyph::run`]).
    pub underline_runs: Vec<u16>,
    /// Logical bounds `[x0, y0, x1, y1]` (line boxes; area text spans the box width).
    pub bounds: [f32; 4],
    /// The face requested was missing (substituted).
    pub missing_font: bool,
    /// Lines were left out because they do not fit the box height.
    pub overflow: bool,
    pub text_len: usize,
    /// Laid out vertically (one line per grapheme; columns right to left).
    pub vertical: bool,
}

impl Layout {
    /// Line index for a caret at byte `pos`.
    pub fn line_of(&self, pos: usize) -> usize {
        let mut li = 0;
        for (i, l) in self.lines.iter().enumerate() {
            if l.range.start <= pos {
                li = i;
            }
        }
        li
    }
    /// Caret position `(x, baseline, line)` for byte offset `pos`.
    pub fn caret(&self, pos: usize) -> (f32, f32, usize) {
        let li = self.line_of(pos);
        let Some(l) = self.lines.get(li) else { return (0.0, 0.0, 0) };
        let x = l.carets.iter().min_by_key(|(b, _)| b.abs_diff(pos)).map_or(l.x, |c| c.1);
        (x, l.baseline, li)
    }
    /// Nearest caret byte offset to point `(x, y)`.
    pub fn hit(&self, x: f32, y: f32) -> usize {
        let d = |l: &Line| {
            if self.vertical {
                let dx = if x < l.x { l.x - x } else { (x - l.x - l.width).max(0.0) };
                line_dist(l, y) + dx
            } else {
                line_dist(l, y)
            }
        };
        let Some(l) = self.lines.iter().min_by(|a, b| d(a).total_cmp(&d(b))) else {
            return 0;
        };
        if self.vertical {
            // A 縦中横 cell sets its characters side by side like horizontal text, so a click picks
            // the caret stop nearest in x, not the one before or after the whole cell.
            if l.range.end - l.range.start > 1 {
                l.carets.iter().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(l.range.start, |c| c.0)
            } else if y < l.baseline + (l.descent - l.ascent) / 2.0 {
                l.range.start
            } else {
                l.range.end
            }
        } else {
            l.carets.iter().min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs())).map_or(l.range.start, |c| c.0)
        }
    }
    /// Selection highlight rectangles `[x0, y0, x1, y1]` for the byte range `a..b`.
    pub fn selection_rects(&self, a: usize, b: usize) -> Vec<[f32; 4]> {
        let (a, b) = (a.min(b), a.max(b));
        let mut out = Vec::new();
        for l in &self.lines {
            let s = a.max(l.range.start);
            let e = b.min(l.range.end);
            if s > e || (s == e && !(a < l.range.start && b > l.range.end)) {
                continue;
            }
            let xs: Vec<f32> = l.carets.iter().filter(|(p, _)| *p >= s && *p <= e).map(|c| c.1).collect();
            if xs.len() < 2 && b <= l.range.end {
                continue;
            }
            let x0 = xs.iter().copied().fold(f32::MAX, f32::min);
            let mut x1 = xs.iter().copied().fold(f32::MIN, f32::max);
            if b > l.range.end {
                x1 += l.ascent * 0.25; // selected newline
            }
            if xs.len() < 2 {
                // part of a 縦中横 cell: a caret-width sliver instead of a wide bracket
                x1 = x0 + l.ascent * 0.25;
            }
            out.push([x0.min(x1), l.baseline - l.ascent, x1, l.baseline + l.descent]);
        }
        out
    }
}

fn line_dist(l: &Line, y: f32) -> f32 {
    let (t, b) = (l.baseline - l.ascent, l.baseline + l.descent);
    if y < t {
        t - y
    } else if y > b {
        y - b
    } else {
        0.0
    }
}

struct ShapedGlyph {
    face: FaceId,
    id: u32,
    cluster: usize,
    adv: f32,
    dx: f32,
    dy: f32,
    size: f32,
}

struct Item {
    range: Range<usize>,
    rtl: bool,
    glyphs: Vec<ShapedGlyph>,
    /// Indices of `glyphs` ordered by cluster, so the glyphs of a byte range are found by search.
    by_cluster: Vec<u32>,
    /// Style index ([`Styles`]).
    style: usize,
}

fn upper_single(c: char) -> char {
    let mut u = c.to_uppercase();
    match (u.next(), u.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

const SMALL_CAPS_SCALE: f32 = 0.78;

fn uses_vertical_form(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFE10..=0xFE1F | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

fn shape_item(text: &str, chars: &[(usize, char, char)], rtl: bool, face: FaceId, size: f32, style: &TextStyle, vertical: bool) -> Vec<ShapedGlyph> {
    let f = fonts::face(face);
    let (Some(font), Some(data)) = (f.font(), f.shaper_data()) else { return Vec::new() };
    let shaper = data.shaper(&font).build();
    let mut buf = UnicodeBuffer::new();
    for &(b, _, sc) in chars {
        buf.add(if sc == '\t' { ' ' } else { sc }, b as u32);
    }
    buf.set_direction(if rtl { Direction::RightToLeft } else { Direction::LeftToRight });
    buf.guess_segment_properties();
    let mut feats = Vec::new();
    if vertical && chars.first().is_some_and(|c| uses_vertical_form(c.1)) {
        feats.push(Feature::new(Tag::new(b"vert"), 1, ..));
        feats.push(Feature::new(Tag::new(b"vrt2"), 1, ..));
    }
    if !style.kerning {
        feats.push(Feature::new(Tag::new(b"kern"), 0, ..));
    }
    if !style.ligatures {
        feats.push(Feature::new(Tag::new(b"liga"), 0, ..));
        feats.push(Feature::new(Tag::new(b"clig"), 0, ..));
    }
    let out = shaper.shape(buf, harfrust::ShapeOptions::new().features(&feats));
    let k = size / f.units_per_em();
    let _ = text;
    out.glyph_infos()
        .iter()
        .zip(out.glyph_positions())
        .map(|(i, p)| ShapedGlyph {
            face,
            id: i.glyph_id,
            cluster: i.cluster as usize,
            adv: p.x_advance as f32 * k,
            dx: p.x_offset as f32 * k,
            dy: p.y_offset as f32 * k,
            size,
        })
        .collect()
}

struct ParaLine {
    range: Range<usize>,
    runs: Vec<(Range<usize>, bool)>,
    glyphs: Vec<Glyph>,
    carets: Vec<(usize, f32)>,
    content: f32,
    left_trim: f32,
    /// Width of the trailing whitespace that counts into the alignment width: a hard line end (the last line of a
    /// paragraph) keeps its spaces, a soft-wrapped line lets them hang.
    trail: f32,
    ascent: f32,
    descent: f32,
    /// Underlined segments `(x0, x1, style)` in line coordinates (rich layouts only).
    underlines: Vec<(f32, f32, u16)>,
    /// Struck-through segments, like `underlines`.
    strikes: Vec<(f32, f32, u16)>,
}

/// One character of a paragraph with the properties that decide which shaping run it joins.
struct CharInfo {
    byte: usize,
    ch: char,
    /// The character as shaped (case-mapped for caps styles).
    shaped: char,
    face: FaceId,
    rtl: bool,
    small: bool,
    /// Style index ([`Styles`]).
    style: usize,
}

/// Horizontal extent of a cluster within a line: `(x0, x1, rtl)`.
type Extents = HashMap<usize, (f32, f32, bool)>;

/// A paragraph being laid out: its text, resolved characters, shaped items and cluster advances.
struct Para<'a> {
    text: &'a str,
    /// Byte offset of `text` in the whole string.
    base: usize,
    sty: &'a Styles<'a>,
    style: &'a ParagraphStyle,
    bidi: BidiInfo<'a>,
    chars: Vec<CharInfo>,
    items: Vec<Item>,
    /// Advance per char byte (at its cluster start).
    char_adv: Vec<f32>,
}

/// Lay out one paragraph (no newlines) whose text starts at byte `base` of the whole string.
fn paragraph(text: &str, base: usize, sty: &Styles, para: &ParagraphStyle) -> Vec<ParaLine> {
    if text.is_empty() {
        let primary = sty.prim[0];
        let pm = fonts::face(primary.face).metrics(sty.list[0].size);
        return vec![ParaLine {
            range: base..base,
            runs: Vec::new(),
            glyphs: vec![],
            carets: vec![(base, 0.0)],
            content: 0.0,
            left_trim: 0.0,
            trail: 0.0,
            ascent: pm.ascent,
            descent: pm.descent,
            underlines: Vec::new(),
            strikes: Vec::new(),
        }];
    }
    let default_level = para.rtl.map(|r| if r { Level::rtl() } else { Level::ltr() });
    let bidi = BidiInfo::new(text, default_level);
    let chars = classify_chars(text, base, sty, &bidi);
    let items = shape_items(text, &chars, sty, para);
    let mut char_adv = vec![0.0f32; text.len() + 1];
    for it in &items {
        for g in &it.glyphs {
            char_adv[g.cluster.min(text.len())] += g.adv;
        }
    }
    let p = Para { text, base, sty, style: para, bidi, chars, items, char_adv };
    let ranges = p.line_ranges();
    let nlines = ranges.len();
    ranges.into_iter().enumerate().map(|(li, r)| p.line(li, nlines, r)).collect()
}

/// Resolve each character's style, shaped form, face and bidi direction.
fn classify_chars(text: &str, base: usize, sty: &Styles, bidi: &BidiInfo) -> Vec<CharInfo> {
    text.char_indices()
        .map(|(b, c)| {
            let si = sty.at(base + b);
            let (sc, small) = match sty.list[si].caps {
                Caps::Normal => (c, false),
                Caps::All => (upper_single(c), false),
                Caps::Small if c.is_lowercase() => (upper_single(c), true),
                Caps::Small => (c, false),
            };
            let pf = sty.prim[si].face;
            let face = if sc.is_whitespace() { pf } else { fonts::fallback_for(sc, pf) };
            CharInfo { byte: b, ch: c, shaped: sc, face, rtl: bidi.levels[b].is_rtl(), small, style: si }
        })
        .collect()
}

/// Shape runs of equal (face, rtl, small, style) into items.
fn shape_items(text: &str, chars: &[CharInfo], sty: &Styles, para: &ParagraphStyle) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (face, rtl, small, si) = (chars[i].face, chars[i].rtl, chars[i].small, chars[i].style);
        let mut j = i + 1;
        while j < chars.len() && chars[j].face == face && chars[j].rtl == rtl && chars[j].small == small && chars[j].style == si {
            j += 1;
        }
        let st = sty.list[si];
        let sub: Vec<(usize, char, char)> = chars[i..j].iter().map(|c| (c.byte, c.ch, c.shaped)).collect();
        let size = if small { st.size * SMALL_CAPS_SCALE } else { st.size };
        let mut glyphs = shape_item(text, &sub, rtl, face, size, st, para.vertical);
        // tracking after each cluster
        if st.tracking != 0.0 {
            let t = st.tracking * st.size / 1000.0;
            for k in 0..glyphs.len() {
                if k + 1 == glyphs.len() || glyphs[k + 1].cluster != glyphs[k].cluster {
                    glyphs[k].adv += t;
                }
            }
        }
        let end = if j < chars.len() { chars[j].byte } else { text.len() };
        let mut by_cluster: Vec<u32> = (0..glyphs.len() as u32).collect();
        by_cluster.sort_by_key(|&k| glyphs[k as usize].cluster);
        items.push(Item { range: chars[i].byte..end, rtl, glyphs, by_cluster, style: si });
        i = j;
    }
    items
}

impl Para<'_> {
    fn range_w(&self, r: Range<usize>) -> f32 {
        self.char_adv[r].iter().sum()
    }

    /// End of `r` without its trailing whitespace, and that whitespace's width.
    fn trailing_ws(&self, r: &Range<usize>) -> (usize, f32) {
        let mut end = r.end;
        let mut w = 0.0;
        for (b, c) in self.text[r.clone()].char_indices().rev() {
            if !c.is_whitespace() {
                break;
            }
            end = r.start + b;
            w += self.char_adv[r.start + b];
        }
        (end, w)
    }

    /// Line breaking: byte ranges of the lines at the paragraph width.
    fn line_ranges(&self) -> Vec<Range<usize>> {
        let text = self.text;
        let Some(maxw) = self.style.width else { return std::iter::once(0..text.len()).collect() };
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let mut start = 0usize;
        let mut last_ok: Option<usize> = None;
        for (p, _) in unicode_linebreak::linebreaks(text) {
            loop {
                let r = start..p;
                let (ce, _) = self.trailing_ws(&r);
                let w = self.range_w(start..ce);
                if w <= maxw || last_ok.is_none() {
                    last_ok = Some(p);
                    break;
                }
                let Some(b) = last_ok.take() else { break };
                ranges.push(start..b);
                start = b;
            }
        }
        ranges.push(start..text.len());
        ranges.retain(|r| !r.is_empty());
        if ranges.is_empty() {
            ranges.push(0..text.len());
        }
        ranges
    }

    /// Extra width per space that justifies line `li` of `nlines` (zero unless justifying a
    /// non-final line).
    fn space_extra(&self, li: usize, nlines: usize, r: &Range<usize>, ce: usize, content: f32) -> f32 {
        if self.style.align == Align::Justify
            && li + 1 < nlines
            && let Some(maxw) = self.style.width
        {
            let spaces = self.text[r.start..ce].chars().filter(|c| *c == ' ').count();
            if spaces > 0 {
                return ((maxw - content) / spaces as f32).max(0.0);
            }
        }
        0.0
    }

    /// Place the glyphs of the visual runs of line `r`; returns them, each cluster's extent and the
    /// final pen position.
    fn place_glyphs(&self, r: &Range<usize>, ce: usize, space_extra: f32) -> (Vec<Glyph>, Extents, f32, Vec<(Range<usize>, bool)>) {
        let (items, sty, text) = (&self.items, self.sty, self.text);
        let (levels, runs) = self.bidi.visual_runs(&self.bidi.paragraphs[0], r.clone());
        let mut pen = 0.0f32;
        let mut glyphs = Vec::new();
        let mut extents: Extents = HashMap::new();
        let mut visual = Vec::new();
        for run in runs {
            let rtl = levels[run.start].is_rtl();
            visual.push((self.base + run.start..self.base + run.end, rtl));
            // items are consecutive and ascending, so those meeting the run are a contiguous stretch
            let first = items.partition_point(|it| it.range.end <= run.start);
            let last = first + items[first..].partition_point(|it| it.range.start < run.end);
            let mut idx: Vec<usize> = (first..last).collect();
            if rtl {
                idx.reverse();
            }
            for k in idx {
                let si = items[k].style;
                let (st, pr) = (sty.list[si], sty.prim[si]);
                let it = &items[k];
                let by = &it.by_cluster;
                let lo = by.partition_point(|&g| it.glyphs[g as usize].cluster < run.start);
                let hi = by.partition_point(|&g| it.glyphs[g as usize].cluster < run.end);
                let mut inside: Vec<u32> = by[lo..hi].to_vec();
                inside.sort_unstable(); // back to the shaped (visual) order
                for g in inside.into_iter().map(|g| &it.glyphs[g as usize]) {
                    let x0 = pen;
                    glyphs.push(Glyph {
                        face: g.face,
                        id: g.id,
                        x: pen + g.dx,
                        y: -g.dy - st.baseline_shift,
                        size: g.size,
                        cluster: self.base + g.cluster,
                        synth_bold: pr.synth_bold || st.faux_bold,
                        synth_italic: pr.synth_italic || st.faux_italic,
                        run: si as u16,
                    });
                    pen += g.adv;
                    if space_extra > 0.0 && text[g.cluster..].starts_with(' ') && g.cluster < ce {
                        pen += space_extra;
                    }
                    let e = extents.entry(g.cluster).or_insert((x0, pen, items[k].rtl));
                    e.0 = e.0.min(x0);
                    e.1 = e.1.max(pen);
                }
            }
        }
        (glyphs, extents, pen, visual)
    }

    /// Caret stops for each char boundary in line `r`, interpolated within multi-char clusters.
    fn caret_stops(&self, r: &Range<usize>, extents: &Extents, cluster_starts: &[usize]) -> Vec<(usize, f32)> {
        let mut carets = Vec::new();
        let char_bytes: Vec<usize> = self.text[r.clone()].char_indices().map(|(b, _)| r.start + b).collect();
        let mut first_member = 0usize;
        for (ci, &cs) in cluster_starts.iter().enumerate() {
            let (x0, x1, rtl) = extents[&cs];
            let next = cluster_starts.get(ci + 1).copied().unwrap_or(r.end);
            while first_member < char_bytes.len() && char_bytes[first_member] < cs {
                first_member += 1;
            }
            let member_start = first_member;
            while first_member < char_bytes.len() && char_bytes[first_member] < next {
                first_member += 1;
            }
            let members = &char_bytes[member_start..first_member];
            let n = members.len().max(1) as f32;
            for (mi, b) in members.iter().enumerate() {
                let f = mi as f32 / n;
                let x = if rtl { x1 - (x1 - x0) * f } else { x0 + (x1 - x0) * f };
                carets.push((self.base + b, x));
            }
        }
        carets
    }

    /// Decorated segments of rich layouts: clusters set in a style for which `on` holds
    /// (underlined, struck-through), merged.
    fn decoration_segments(&self, ce: usize, extents: &Extents, cluster_starts: &[usize], on: fn(&TextStyle) -> bool) -> Vec<(f32, f32, u16)> {
        let mut merged: Vec<(f32, f32, u16)> = Vec::new();
        if !self.sty.rich() {
            return merged;
        }
        let mut segs: Vec<(f32, f32, u16)> = cluster_starts
            .iter()
            .filter(|&&cs| cs < ce)
            .filter_map(|&cs| {
                let si = self.sty.at(self.base + cs);
                on(self.sty.list[si]).then(|| (extents[&cs].0, extents[&cs].1, si as u16))
            })
            .collect();
        segs.sort_by(|a, b| a.0.total_cmp(&b.0));
        for sg in segs {
            match merged.last_mut() {
                Some(l) if l.2 == sg.2 && (sg.0 - l.1).abs() < 0.01 => l.1 = l.1.max(sg.1),
                _ => merged.push(sg),
            }
        }
        merged
    }

    /// Caret position at the end of line `r`: past its last character's cluster.
    fn end_caret_x(&self, r: &Range<usize>, extents: &Extents, cluster_starts: &[usize], pen: f32) -> f32 {
        let Some(c) = self.chars.iter().rev().find(|c| c.byte < r.end && c.byte >= r.start) else { return 0.0 };
        let cs = cluster_starts.iter().rev().find(|s| **s <= c.byte).copied();
        match cs.and_then(|s| extents.get(&s)) {
            Some(&(x0, x1, rtl)) => {
                if rtl {
                    x0
                } else {
                    x1
                }
            }
            None => pen,
        }
    }

    /// Line ascent and descent: the primary font's, grown by any fallback or larger-run glyph.
    fn line_metrics(&self, glyphs: &[Glyph]) -> (f32, f32) {
        let style = self.sty.list[0];
        let primary = self.sty.prim[0];
        let pm = fonts::face(primary.face).metrics(style.size);
        let mut asc = pm.ascent;
        let mut desc = pm.descent;
        for g in glyphs {
            if g.face != primary.face || (self.sty.rich() && g.size != style.size) {
                let m = fonts::face(g.face).metrics(g.size);
                asc = asc.max(m.ascent);
                desc = desc.max(m.descent);
            }
        }
        (asc, desc)
    }

    /// Lay out line `li` of `nlines`, covering bytes `r` of the paragraph.
    fn line(&self, li: usize, nlines: usize, r: Range<usize>) -> ParaLine {
        let (ce, tw) = self.trailing_ws(&r);
        let content = self.range_w(r.start..ce);
        let space_extra = self.space_extra(li, nlines, &r, ce, content);
        let (glyphs, extents, pen, runs) = self.place_glyphs(&r, ce, space_extra);
        let mut cluster_starts: Vec<usize> = extents.keys().copied().collect();
        cluster_starts.sort_unstable();
        let mut carets = self.caret_stops(&r, &extents, &cluster_starts);
        let underlines = self.decoration_segments(ce, &extents, &cluster_starts, |s| s.underline);
        let strikes = self.decoration_segments(ce, &extents, &cluster_starts, |s| s.strikethrough);
        let end_x = self.end_caret_x(&r, &extents, &cluster_starts, pen);
        carets.push((self.base + r.end, end_x));
        carets.sort_by_key(|c| c.0);
        carets.dedup_by_key(|c| c.0);
        let (ascent, descent) = self.line_metrics(&glyphs);
        let content_w = if space_extra > 0.0 { self.style.width.unwrap_or(content) } else { content };
        let base_rtl = self.bidi.paragraphs[0].level.is_rtl();
        ParaLine {
            range: self.base + r.start..self.base + r.end,
            runs,
            glyphs,
            carets,
            content: content_w,
            left_trim: if base_rtl { tw } else { 0.0 },
            trail: if li + 1 == nlines { tw } else { 0.0 },
            ascent,
            descent,
            underlines,
            strikes,
        }
    }
}

/// The paragraphs of `text` with the byte offset each starts at: the text split at every
/// mandatory line break of UAX #14 (classes BK, CR, LF and NL: LF, VT, FF, CR, NEL, LINE
/// SEPARATOR, PARAGRAPH SEPARATOR), CR LF counting as one break. The breaks themselves belong to
/// no paragraph.
pub fn hard_paragraphs(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let mut next = i + c.len_utf8();
        match c {
            '\r' => {
                if chars.next_if(|&(_, n)| n == '\n').is_some() {
                    next += 1;
                }
            }
            '\n' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}' => {}
            _ => continue,
        }
        out.push((start, text.get(start..i).unwrap_or_default()));
        start = next;
    }
    out.push((start, text.get(start..).unwrap_or_default()));
    out
}

/// Lay out `text` (paragraphs separated by mandatory line breaks: `\n`, `\r\n`, U+2028…; see
/// [`hard_paragraphs`]).
pub fn layout_uncached(text: &str, style: &TextStyle, para: &ParagraphStyle) -> Layout {
    layout_rich_uncached(text, style, &[], para)
}

/// Lay out `text` with per-character style runs (see [`StyleRun`]); `style` is the base style.
pub fn layout_rich_uncached(text: &str, style: &TextStyle, runs: &[StyleRun], para: &ParagraphStyle) -> Layout {
    let sty = Styles::new(text, style, runs);
    let pm = fonts::face(sty.prim[0].face).metrics(style.size);
    let line_h = (pm.ascent + pm.descent + pm.line_gap).max(style.size * 0.5) + para.leading;
    let mut lay = Layout { missing_font: sty.prim.iter().any(|p| p.missing), text_len: text.len(), ..Default::default() };
    if para.vertical {
        return layout_vertical(text, &sty, para, line_h, lay);
    }
    let mut plines = Vec::new();
    for (base, p) in hard_paragraphs(text) {
        plines.extend(paragraph(p, base, &sty, para));
    }
    let rich = sty.rich();
    let first_baseline = match (para.width.is_some(), rich) {
        (false, _) => 0.0,
        (true, false) => pm.ascent,
        (true, true) => plines.first().map_or(pm.ascent, |l| l.ascent),
    };
    let mut baseline = first_baseline;
    let mut prev_desc = 0.0f32;
    let box_h = para.width.and(para.height);
    for (i, pl) in plines.into_iter().enumerate() {
        if i > 0 {
            // rich text: a line holding a larger run pushes its baseline down
            baseline += if rich { line_h.max(prev_desc + pl.ascent + para.leading) } else { line_h };
            if box_h.is_some_and(|h| baseline + pl.descent > h + 0.01) {
                lay.overflow = true;
                break;
            }
        }
        prev_desc = pl.descent;
        // spaces at a hard line end count into the width the line is aligned by; in a right-to-left paragraph they
        // sit left of the content, so the block starts at the aligned position instead of the content; left and
        // justified lines keep the content at the edge
        let aw = pl.content + pl.trail;
        let hang = if matches!(para.align, Align::Center | Align::Right) { pl.trail } else { 0.0 };
        let shift = match (para.width, para.align) {
            (None, Align::Left | Align::Justify) => 0.0,
            (None, Align::Center) => -aw / 2.0,
            (None, Align::Right) => -aw,
            (Some(_), Align::Left | Align::Justify) => 0.0,
            (Some(w), Align::Center) => (w - aw) / 2.0,
            (Some(w), Align::Right) => w - aw,
        } - if pl.left_trim > 0.0 { pl.left_trim - hang } else { 0.0 };
        let g0 = lay.glyphs.len();
        lay.glyphs.extend(pl.glyphs.into_iter().map(|mut g| {
            g.x += shift;
            g.y += baseline;
            g
        }));
        let x = shift + pl.left_trim;
        if rich {
            for (x0, x1, si) in &pl.underlines {
                let st = sty.list[*si as usize];
                let um = fonts::face(sty.prim[*si as usize].face).metrics(st.size);
                let y = baseline - st.baseline_shift + um.underline_pos;
                lay.underlines.push([x0 + shift, y, x1 + shift, y + um.underline_thickness]);
                lay.underline_runs.push(*si);
            }
            for (x0, x1, si) in &pl.strikes {
                let st = sty.list[*si as usize];
                let sm = fonts::face(sty.prim[*si as usize].face).metrics(st.size);
                let y = baseline - st.baseline_shift + sm.strikethrough_pos;
                lay.underlines.push([x0 + shift, y, x1 + shift, y + sm.strikethrough_thickness]);
                lay.underline_runs.push(*si);
            }
        } else if pl.content > 0.0 {
            if style.underline {
                let y = baseline - style.baseline_shift + pm.underline_pos;
                lay.underlines.push([x, y, x + pl.content, y + pm.underline_thickness]);
                lay.underline_runs.push(0);
            }
            if style.strikethrough {
                let y = baseline - style.baseline_shift + pm.strikethrough_pos;
                lay.underlines.push([x, y, x + pl.content, y + pm.strikethrough_thickness]);
                lay.underline_runs.push(0);
            }
        }
        lay.lines.push(Line {
            range: pl.range,
            runs: pl.runs,
            baseline,
            x,
            width: pl.content,
            ascent: pl.ascent,
            descent: pl.descent,
            glyphs: g0..lay.glyphs.len(),
            carets: pl.carets.into_iter().map(|(b, cx)| (b, cx + shift)).collect(),
        });
    }
    let (mut x0, mut x1) = (f32::MAX, f32::MIN);
    for l in &lay.lines {
        x0 = x0.min(l.x);
        x1 = x1.max(l.x + l.width);
    }
    if let Some(w) = para.width {
        x0 = 0.0;
        x1 = x1.max(w);
    }
    if let (Some(first), Some(last)) = (lay.lines.first(), lay.lines.last()) {
        lay.bounds = [x0, first.baseline - first.ascent, x1.max(x0), last.baseline + last.descent];
    }
    if let Some(h) = box_h {
        // a sized box is its own bounds, however much text it holds
        lay.bounds[1] = 0.0;
        lay.bounds[3] = h.max(0.0);
    }
    lay
}

/// Vertical layout: each grapheme is its own line (so carets, hit testing and selection work
/// unchanged), stacked top to bottom and centred on its column; columns run right to left.
/// 縦中横 groups 2–4 consecutive half-width characters into one of those lines.
fn layout_vertical(text: &str, sty: &Styles, para: &ParagraphStyle, col_w: f32, mut lay: Layout) -> Layout {
    let style = sty.list[0];
    let pm = fonts::face(sty.prim[0].face).metrics(style.size);
    let row = (pm.ascent + pm.descent).max(style.size * 0.5) + style.tracking * style.size / 1000.0;
    let flat = ParagraphStyle { vertical: true, ..Default::default() };
    lay.vertical = true;
    let mut ncols = 0usize;
    for (c, (base, p_clean)) in hard_paragraphs(text).into_iter().enumerate() {
        ncols = c + 1;
        let mut cells: Vec<ParaLine> = Vec::new();
        if p_clean.is_empty() {
            cells.extend(paragraph("", base, sty, &flat));
        }
        for (off, cluster) in p_clean.grapheme_indices(true) {
            cells.extend(paragraph(cluster, base + off, sty, &flat));
        }
        // 縦中横: 2–4 consecutive half-width characters of a `tate_chu_yoko` style share one cell,
        // so the column is that much shorter and the text after them moves up with it.
        let mut rows: Vec<(usize, usize)> = Vec::new();
        let mut ci = 0usize;
        while ci < cells.len() {
            let count = tate_chu_yoko_run(&cells, ci, sty, text);
            rows.push((ci, count));
            ci += count;
        }
        let h = row * rows.len() as f32;
        let y0 = match para.align {
            Align::Center => -h / 2.0,
            Align::Right => -h,
            _ => 0.0,
        };
        let cx = -(c as f32) * col_w;
        for (k, (first, count)) in rows.into_iter().enumerate() {
            // Where the line sits in its column: the column's centre, the row height and the
            // baseline every glyph of the cell is set on.
            let geom = CellGeom { cx, baseline: y0 + row * k as f32, row, rich: sty.rich() };
            let line = if count == 1 {
                let Some(pl) = cells.get_mut(first) else { continue };
                place_single_cell(&mut lay, pl, sty, geom, text)
            } else {
                let group = cells.get_mut(first..first + count).unwrap_or(&mut []);
                place_group_cell(&mut lay, group, sty, geom, base)
            };
            lay.lines.push(line);
        }
    }
    let (mut y0, mut y1) = (f32::MAX, f32::MIN);
    for l in &lay.lines {
        y0 = y0.min(l.baseline - l.ascent);
        y1 = y1.max(l.baseline + l.descent);
    }
    // The columns set the horizontal extent, but a 縦中横 group wider than its column runs past
    // it into the neighbouring ones (it is never condensed), so every line widens the bounds too.
    let (mut bx0, mut bx1) = (-(ncols.max(1) as f32 - 0.5) * col_w, col_w / 2.0);
    for l in &lay.lines {
        bx0 = bx0.min(l.x);
        bx1 = bx1.max(l.x + l.width);
    }
    lay.bounds = [bx0, y0, bx1, y1.max(y0)];
    lay
}

/// How many cells from `first` make one 縦中横 cell: 2–4 consecutive half-width printable ASCII
/// characters whose style sets `tate_chu_yoko` (1 = no group).
fn tate_chu_yoko_run(cells: &[ParaLine], first: usize, sty: &Styles, text: &str) -> usize {
    const MAX: usize = 4;
    let mut n = 0;
    for pl in cells.iter().skip(first).take(MAX) {
        if pl.range.start >= pl.range.end {
            break;
        }
        let Some(cluster) = text.get(pl.range.start..pl.range.end) else { break };
        let Some(st) = sty.list.get(sty.at(pl.range.start)) else { break };
        if !st.tate_chu_yoko || !cluster.chars().all(|c| c.is_ascii_graphic()) {
            break;
        }
        n += 1;
    }
    if n >= 2 { n } else { 1 }
}

/// Where one line of a vertical column goes: the column's centre, the line's baseline, the row
/// (cell) height, and whether the paragraph sets rich text (per-run underlines and strikes) or the
/// base style's.
#[derive(Clone, Copy)]
struct CellGeom {
    cx: f32,
    baseline: f32,
    row: f32,
    rich: bool,
}

/// Places one single-character cell of a vertical column: shifts its glyphs into the column and
/// onto the baseline, adds its underlines and strikethroughs, and returns the line describing it.
fn place_single_cell(lay: &mut Layout, pl: &mut ParaLine, sty: &Styles<'_>, geom: CellGeom, text: &str) -> Line {
    let g0 = lay.glyphs.len();
    let shift = geom.cx - pl.content / 2.0 - pl.left_trim;
    let cell_ascent = pl.ascent;
    for mut g in std::mem::take(&mut pl.glyphs) {
        g.x += shift;
        place_vertical_glyph(&mut g, geom.baseline, cell_ascent, text);
        lay.glyphs.push(g);
    }
    // Underline runs down the column, to the right of the cell (the "below" side of vertical-rl);
    // strikethrough runs down the middle of the cell.
    let y_top = geom.baseline - pl.ascent;
    if geom.rich {
        for (_x0, x1, si) in &pl.underlines {
            let st = sty.list[*si as usize];
            let um = fonts::face(sty.prim[*si as usize].face).metrics(st.size);
            let x = *x1 + shift - st.baseline_shift + um.underline_pos;
            lay.underlines.push([x, y_top, x + um.underline_thickness, y_top + geom.row]);
            lay.underline_runs.push(*si);
        }
        for (x0, x1, si) in &pl.strikes {
            let st = sty.list[*si as usize];
            let t = fonts::face(sty.prim[*si as usize].face).metrics(st.size).strikethrough_thickness;
            let x = (x0 + x1 - t) / 2.0 + shift - st.baseline_shift;
            lay.underlines.push([x, y_top, x + t, y_top + geom.row]);
            lay.underline_runs.push(*si);
        }
    } else if pl.content > 0.0 {
        let style = sty.list[0];
        let pm = fonts::face(sty.prim[0].face).metrics(style.size);
        if style.underline {
            let x = shift + pl.left_trim + pl.content + pm.underline_pos;
            lay.underlines.push([x, y_top, x + pm.underline_thickness, y_top + geom.row]);
            lay.underline_runs.push(0);
        }
        if style.strikethrough {
            let t = pm.strikethrough_thickness;
            let x = shift + pl.left_trim + (pl.content - t) / 2.0;
            lay.underlines.push([x, y_top, x + t, y_top + geom.row]);
            lay.underline_runs.push(0);
        }
    }
    // the cell's own bidi run (right to left for an Arabic or Hebrew letter); an empty cell is one
    // empty left-to-right run
    let runs = if pl.runs.is_empty() { vec![(pl.range.clone(), false)] } else { std::mem::take(&mut pl.runs) };
    Line {
        runs,
        range: pl.range.clone(),
        baseline: geom.baseline,
        x: shift + pl.left_trim,
        width: pl.content,
        ascent: pl.ascent,
        descent: pl.descent,
        glyphs: g0..lay.glyphs.len(),
        carets: pl.carets.iter().map(|(b, x)| (*b, x + shift)).collect(),
    }
}

/// Moves one glyph of a single-character vertical cell onto the line's baseline. The alternate
/// glyph hangs from its vertical origin: a horizontal ascent is not the top bearing of a vertical
/// punctuation glyph (OpenType VORG/vmtx), so the cluster's first character decides.
fn place_vertical_glyph(g: &mut Glyph, baseline: f32, cell_ascent: f32, text: &str) {
    let font = fonts::face(g.face);
    if text.get(g.cluster..).and_then(|s| s.chars().next()).is_some_and(uses_vertical_form)
        && let Some(origin) = font.vertical_origin(g.id, g.size)
    {
        g.y += baseline - cell_ascent + origin;
    } else {
        g.y += baseline;
    }
}

/// Places one 縦中横 cell of a vertical column: its characters stand side by side across the
/// column, centred in it, sharing the cell's height. Their carets stay one per character boundary,
/// so a caret or a click still lands between two of them. Each underlined or struck member keeps
/// its own rule at its own slot in the cell; `fallback` is the range for an empty group.
fn place_group_cell(lay: &mut Layout, group: &mut [ParaLine], sty: &Styles<'_>, geom: CellGeom, fallback: usize) -> Line {
    let g0 = lay.glyphs.len();
    let total: f32 = group.iter().map(|pl| pl.content).sum();
    let x0 = geom.cx - total / 2.0;
    let mut cum = 0.0f32;
    let mut carets = Vec::new();
    let mut ascent = 0.0f32;
    let mut descent = 0.0f32;
    // The cell's bidi runs: each member's own runs in visual (reading) order, so the text layer
    // (PDF, copy) still emits the characters in their logical order; a member without runs is one
    // left-to-right run.
    let mut runs: Vec<(Range<usize>, bool)> = Vec::new();
    for pl in group.iter_mut() {
        if pl.runs.is_empty() {
            runs.push((pl.range.clone(), false));
        } else {
            runs.append(&mut pl.runs);
        }
        let slot = x0 + cum;
        for mut g in std::mem::take(&mut pl.glyphs) {
            g.x += slot;
            g.y += geom.baseline;
            lay.glyphs.push(g);
        }
        carets.extend(pl.carets.iter().map(|(b, x)| (*b, x + slot)));
        ascent = ascent.max(pl.ascent);
        descent = descent.max(pl.descent);
        cum += pl.content;
    }
    carets.sort_by_key(|c| c.0);
    carets.dedup_by_key(|c| c.0);
    // One underline down the column for each underlined member, at that member's slot in the cell:
    // the underline runs to the right of the characters it covers, as in a single-character cell.
    // A strikethrough runs down the middle of the member's own slot, likewise.
    let y_top = geom.baseline - ascent;
    if geom.rich {
        let mut slot = x0;
        for pl in group.iter() {
            for (_x0, x1, si) in &pl.underlines {
                let (Some(st), Some(prim)) = (sty.list.get(*si as usize), sty.prim.get(*si as usize)) else { continue };
                let um = fonts::face(prim.face).metrics(st.size);
                let ux = slot + *x1 - st.baseline_shift + um.underline_pos;
                lay.underlines.push([ux, y_top, ux + um.underline_thickness, y_top + geom.row]);
                lay.underline_runs.push(*si);
            }
            for (sx0, sx1, si) in &pl.strikes {
                let (Some(st), Some(prim)) = (sty.list.get(*si as usize), sty.prim.get(*si as usize)) else { continue };
                let t = fonts::face(prim.face).metrics(st.size).strikethrough_thickness;
                let sx = slot + (sx0 + sx1 - t) / 2.0 - st.baseline_shift;
                lay.underlines.push([sx, y_top, sx + t, y_top + geom.row]);
                lay.underline_runs.push(*si);
            }
            slot += pl.content;
        }
    } else if total > 0.0 {
        let style = sty.list[0];
        let pm = fonts::face(sty.prim[0].face).metrics(style.size);
        if style.underline {
            let ux = x0 + total + pm.underline_pos;
            lay.underlines.push([ux, y_top, ux + pm.underline_thickness, y_top + geom.row]);
            lay.underline_runs.push(0);
        }
        if style.strikethrough {
            let t = pm.strikethrough_thickness;
            let mut slot = x0;
            for pl in group.iter() {
                let sx = slot + (pl.content - t) / 2.0;
                lay.underlines.push([sx, y_top, sx + t, y_top + geom.row]);
                lay.underline_runs.push(0);
                slot += pl.content;
            }
        }
    }
    Line {
        runs,
        range: group.first().map(|pl| pl.range.start).unwrap_or(fallback)..group.last().map(|pl| pl.range.end).unwrap_or(fallback),
        baseline: geom.baseline,
        x: x0,
        width: total,
        ascent,
        descent,
        glyphs: g0..lay.glyphs.len(),
        carets,
    }
}

fn cache() -> &'static Mutex<HashMap<u64, (u64, Arc<Layout>)>> {
    static C: OnceLock<Mutex<HashMap<u64, (u64, Arc<Layout>)>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Lay out `text` (cached by text and styles).
pub fn layout(text: &str, style: &TextStyle, para: &ParagraphStyle) -> Arc<Layout> {
    layout_rich(text, style, &[], para)
}

/// Lay out `text` with per-character style runs (cached by text, styles and runs).
pub fn layout_rich(text: &str, style: &TextStyle, runs: &[StyleRun], para: &ParagraphStyle) -> Arc<Layout> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    crate::fonts::generation().hash(&mut h);
    text.hash(&mut h);
    style.hash(&mut h);
    para.hash(&mut h);
    runs.hash(&mut h);
    let key = h.finish();
    static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = CLOCK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Some(e) = cache().lock().unwrap_or_else(|e| e.into_inner()).get_mut(&key) {
        e.0 = now;
        return e.1.clone();
    }
    let l = Arc::new(layout_rich_uncached(text, style, runs, para));
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if c.len() >= 512 {
        // evict the oldest quarter
        let mut ages: Vec<u64> = c.values().map(|v| v.0).collect();
        ages.sort_unstable();
        let cut = ages[ages.len() / 4];
        c.retain(|_, v| v.0 > cut);
    }
    c.insert(key, (now, l.clone()));
    l
}

/// Width of a single line of `text` (no wrapping).
pub fn measure(text: &str, style: &TextStyle) -> f32 {
    let l = layout(text, style, &ParagraphStyle::default());
    l.lines.iter().map(|l| l.width).fold(0.0, f32::max)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod trailing_space_tests {
    use super::*;

    fn lines(text: &str, width: Option<f32>) -> Vec<Line> {
        let st = TextStyle { size: 40.0, ..Default::default() };
        let para = ParagraphStyle { align: Align::Center, width, ..Default::default() };
        layout_uncached(text, &st, &para).lines
    }

    #[test]
    fn trailing_spaces_at_a_hard_line_end_shift_a_centred_line() {
        let plain = lines("ab\ncd", None);
        let spaced = lines("ab   \ncd", None);
        let space_w = lines("a b", None)[0].width - lines("ab", None)[0].width;
        assert!(space_w > 0.0);
        // the content moves left by half of the three spaces' width; the width of the content itself is unchanged
        let dx = plain[0].x - spaced[0].x;
        assert!((dx - 1.5 * space_w).abs() < 0.01, "dx {dx}, space {space_w}");
        assert_eq!(plain[0].width, spaced[0].width);
        assert_eq!(plain[1].x, spaced[1].x);
    }

    #[test]
    fn soft_wrapped_lines_still_let_their_trailing_space_hang() {
        let wrapped = lines("ab cd", Some(lines("ab", None)[0].width + 4.0));
        let alone = lines("ab", Some(lines("ab", None)[0].width + 4.0));
        assert_eq!(wrapped.len(), 2);
        assert_eq!(wrapped[0].x, alone[0].x);
    }

    fn aligned(text: &str, align: Align, width: Option<f32>) -> Vec<Line> {
        let st = TextStyle { size: 40.0, ..Default::default() };
        let para = ParagraphStyle { align, width, ..Default::default() };
        layout_uncached(text, &st, &para).lines
    }

    fn space_width() -> f32 {
        lines("a b", None)[0].width - lines("ab", None)[0].width
    }

    #[test]
    fn rtl_left_and_justified_lines_keep_their_content_at_the_edge() {
        for align in [Align::Left, Align::Justify] {
            for width in [None, Some(400.0)] {
                let plain = aligned("\u{5d0}\u{5d1}", align, width);
                let spaced = aligned("\u{5d0}\u{5d1}   ", align, width);
                assert_eq!(plain[0].x, spaced[0].x, "{align:?} {width:?}");
                assert_eq!(plain[0].width, spaced[0].width, "{align:?} {width:?}");
            }
        }
    }

    #[test]
    fn trailing_spaces_shift_a_right_aligned_last_line_by_their_full_width() {
        let plain = aligned("ab\ncd", Align::Right, Some(400.0));
        let spaced = aligned("ab\ncd   ", Align::Right, Some(400.0));
        assert_eq!(plain[0].x, spaced[0].x);
        let dx = plain[1].x - spaced[1].x;
        assert!((dx - 3.0 * space_width()).abs() < 0.01, "dx {dx}");
    }

    #[test]
    fn empty_and_spaces_only_paragraphs_lay_out_sanely() {
        for align in [Align::Left, Align::Center, Align::Right, Align::Justify] {
            for width in [None, Some(400.0)] {
                for text in ["", "   ", "ab\n", "ab\n   "] {
                    for l in aligned(text, align, width) {
                        assert!(l.x.is_finite() && l.width.is_finite() && l.width >= 0.0, "{text:?} {align:?}");
                    }
                }
            }
        }
        let empty = aligned("", Align::Center, Some(400.0));
        assert!(empty.iter().all(|l| l.width == 0.0));
    }
}

#[cfg(test)]
mod hostile_layout_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn overlapping_runs_style_each_byte_by_the_last_run() {
        let text = "abcdefghij";
        let base = TextStyle::default();
        let runs: Vec<StyleRun> = [(0, 10), (2, 6), (4, 8), (5, 5), (9, 40), (3, 4)]
            .iter()
            .map(|&(a, b)| StyleRun { range: a..b, style: TextStyle { size: 20.0 + a as f32, ..base.clone() } })
            .collect();
        let sty = Styles::new(text, &base, &runs);
        for byte in 0..=text.len() {
            let want = runs.iter().rposition(|r| r.range.start.min(10) <= byte && byte < r.range.end.min(10)).map_or(0, |i| i + 1);
            assert_eq!(sty.at(byte), want, "byte {byte}");
        }
    }

    #[test]
    fn many_overlapping_runs_and_many_bidi_runs_stay_fast() {
        let t = Instant::now();
        let text = "x".repeat(20_000);
        let runs: Vec<StyleRun> = (0..5_000).map(|_| StyleRun { range: 0..text.len(), style: TextStyle::default() }).collect();
        let _ = layout_rich_uncached(&text, &TextStyle::default(), &runs, &ParagraphStyle::default());
        // alternating directions: one visual run per word, one shaping item per run
        let mixed = "a \u{5d0} ".repeat(4_000);
        let _ = layout_uncached(&mixed, &TextStyle::default(), &ParagraphStyle { width: Some(300.0), ..Default::default() });
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
    }
}
