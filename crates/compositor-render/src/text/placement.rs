use effectcraft_geom::{Mat3, vec2};
use effectcraft_keyframe::TextDoc;
use effectcraft_text::TextLayout;
use kurbo::Point;

pub(super) struct Placed {
    pub layout: TextLayout,
    pub frames: Vec<Option<Mat3>>,
    pub fallback: Mat3,
    pub on_path: bool,
}

/// A text layer's characters where they are drawn: its unanimated [`TextLayout`], and for each
/// character the map from that layout to where animators and Path Options put it (layer space).
/// Carets, selections and hits read it, so they land on the drawn characters.
#[derive(Clone, Debug)]
pub struct TextPlacement {
    pub layout: TextLayout,
    frames: Vec<Option<Mat3>>,
    shared_frames: Vec<Mat3>,
    cells: Vec<Option<[Point; 4]>>,
    fallback: Mat3,
    straight: bool,
    paragraph: Option<[f64; 4]>,
    on_path: bool,
}

const POINT_TEXT_PAD: f64 = 6.0;

#[cfg(test)]
thread_local! {
    /// Single-character queries of the layout's selection made by [`TextPlacement::selection_quads`],
    /// which a character with its own cell does not make.
    pub(super) static LAYOUT_QUERIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn note_layout_query() {
    #[cfg(test)]
    LAYOUT_QUERIES.with(|c| c.set(c.get() + 1));
}

impl TextPlacement {
    pub(super) fn new(doc: &TextDoc, placed: Placed) -> Self {
        let Placed { layout, frames, fallback, on_path } = placed;
        let straight = fallback == Mat3::IDENTITY && frames.iter().flatten().all(|m| *m == Mat3::IDENTITY);
        let (shared_frames, cells) = if straight { (Vec::new(), Vec::new()) } else { (shared_frames(&layout, &frames, fallback), layout_cells(&layout)) };
        let paragraph = doc.box_size.map(|b| [doc.box_pos[0], doc.box_pos[1], doc.box_pos[0] + b[0], doc.box_pos[1] + b[1]]);
        Self { layout, frames, shared_frames, cells, fallback, straight, paragraph, on_path }
    }

    /// `layout` drawn where it is laid out: no animator moves it and it is not on a path.
    pub fn straight(doc: &TextDoc, layout: TextLayout) -> Self {
        let frames = vec![Some(Mat3::IDENTITY); layout.chars];
        Self::new(doc, Placed { layout, frames, fallback: Mat3::IDENTITY, on_path: false })
    }

    /// Whether every character is drawn where the layout puts it.
    pub fn is_straight(&self) -> bool {
        self.straight
    }

    fn frame(&self, ci: usize) -> Option<Mat3> {
        self.frames.get(ci).copied().flatten()
    }

    /// The map for character `ci`: its own, else the nearest earlier then later character's on its
    /// line (a ligature's later characters, a line's newline), else the text's start.
    fn frame_or_neighbour(&self, ci: usize) -> Mat3 {
        self.shared_frames.get(ci).copied().unwrap_or(self.fallback)
    }

    /// The caret at character boundary `ci` as (top, bottom): the map of one character on its line,
    /// so the caret sits on that character. It is the character after the boundary if that is drawn
    /// beside it, else the one before it.
    pub fn caret(&self, ci: usize) -> (Point, Point) {
        let (top, bottom) = self.layout.caret(ci);
        if self.straight {
            return (top, bottom);
        }
        let line = self.layout.line_of_char(ci);
        let base = top.midpoint(bottom);
        let beside = |k: usize| {
            k < self.layout.chars
                && self.layout.line_of_char(k) == line
                && self.cells.get(k).copied().flatten().is_some_and(|cell| edge_distance(&cell, base) < 0.5)
        };
        // A neighbour scaled to nothing would collapse the caret to a point: take the other
        // character beside it, and if every map collapses it (a 0% Scale on the whole text) stand
        // the laid-out caret at the point it collapsed to.
        let keeps_caret = |m: &Mat3| apply(m, top).distance(apply(m, bottom)) > 1e-9;
        let own = [Some(ci), ci.checked_sub(1)].into_iter().flatten().filter(|&k| beside(k)).filter_map(|k| self.frame(k)).find(keeps_caret);
        let neighbour = self.frame_or_neighbour(ci.min(self.layout.chars.saturating_sub(1)));
        let m = own
            .or_else(|| keeps_caret(&neighbour).then_some(neighbour))
            .unwrap_or_else(|| Mat3::translate(vec2(apply(&neighbour, base).x - base.x, apply(&neighbour, base).y - base.y)));
        (apply(&m, top), apply(&m, bottom))
    }

    /// Selection highlight quads (layer space) for characters `a..b`, each turned with its character.
    /// A character's cell is its own, so a selection costs one pass over the characters rather than
    /// a pass over the lines for each.
    pub fn selection_quads(&self, a: usize, b: usize) -> Vec<[Point; 4]> {
        if self.straight {
            return self.layout.selection_quads(a, b);
        }
        let (a, b) = (a.min(b), a.max(b).min(self.layout.chars));
        let mut out = Vec::new();
        for ci in a..b {
            let m = self.frame_or_neighbour(ci);
            match self.cells.get(ci).copied().flatten() {
                Some(cell) => out.push(cell.map(|p| apply(&m, p))),
                // A character with no cell (a line break at the end of a line) has the layout's own quad.
                None => {
                    note_layout_query();
                    out.extend(self.layout.selection_quads(ci, ci + 1).into_iter().map(|q| q.map(|p| apply(&m, p))));
                }
            }
        }
        out
    }

    /// The character boundary nearest a layer-space point. The point is found on the drawn character
    /// nearest to it, taken back into that character's own space, and the layout's caret stops decide
    /// the boundary there: so a boundary at a change of direction (the far end of a right-to-left run
    /// beside left-to-right text) is picked where it is drawn, not only the two either side of the
    /// character under the pointer.
    pub fn hit(&self, p: Point) -> usize {
        if self.straight {
            return self.layout.hit(p);
        }
        // Distances are measured on the drawn cells, so a character's animated scale does not
        // change how far from it a click still picks it.
        let nearest = self
            .placed_cells()
            .filter_map(|(_, m, cell)| {
                let q = apply(&m.inverse()?, p);
                Some((q, cell_distance(&cell.map(|c| apply(&m, c)), p)))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        match nearest {
            Some((q, _)) => self.layout.hit(q),
            None => self.layout.hit(p),
        }
    }

    /// Whether a layer-space point is on the text: within `pad` of a drawn character, inside the
    /// paragraph box unless the text runs along a path, and for straight text inside the laid-out
    /// lines grown by `pad`, as before animators and paths were followed.
    pub fn contains(&self, p: Point) -> bool {
        if let Some(r) = self.paragraph
            && !self.on_path
            && inside_rect(r, p)
        {
            return true;
        }
        if self.straight {
            return self.paragraph.is_none() && inside_rect(self.static_bounds(), p);
        }
        if self.layout.chars == 0 {
            let (t, b) = self.caret(0);
            return segment_distance(t, b, p) <= POINT_TEXT_PAD;
        }
        // Every character is scaled to nothing (a 0% Scale): nothing is drawn to point at, so the
        // laid-out text stands for it, as it did before animators were followed.
        if self.placed_cells().all(|(_, m, _)| m.inverse().is_none()) {
            return inside_rect(self.static_bounds(), p);
        }
        self.placed_cells().any(|(_, m, cell)| cell_distance(&cell.map(|c| apply(&m, c)), p) <= POINT_TEXT_PAD)
    }

    /// The text's region (layer space) as `[x0, y0, x1, y1]`: the paragraph box or the laid-out
    /// lines for straight text, else around the drawn characters.
    pub fn bounds(&self) -> [f64; 4] {
        if self.straight {
            return self.paragraph.unwrap_or_else(|| self.static_bounds());
        }
        let (t, b) = self.caret(0);
        let pts = self.placed_cells().flat_map(|(_, m, cell)| cell.map(|p| apply(&m, p))).chain([t, b]);
        let mut r = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for q in pts {
            r = [r[0].min(q.x), r[1].min(q.y), r[2].max(q.x), r[3].max(q.y)];
        }
        [r[0] - POINT_TEXT_PAD, r[1] - POINT_TEXT_PAD, r[2] + POINT_TEXT_PAD, r[3] + POINT_TEXT_PAD]
    }

    /// A quad (layer space) whose centre is on the text, to point at it: [`Self::bounds`] for
    /// straight text, else the drawn cell of the character nearest the middle of the text, as
    /// text bent round a path can leave the middle of its bounds empty.
    pub fn pointing_quad(&self) -> [Point; 4] {
        let middle = self.layout.chars / 2;
        let cell = if self.straight { None } else { self.placed_cells().min_by_key(|(ci, ..)| ci.abs_diff(middle)) };
        if let Some((_, m, cell)) = cell {
            return cell.map(|p| apply(&m, p));
        }
        let r = self.bounds();
        [Point::new(r[0], r[1]), Point::new(r[2], r[1]), Point::new(r[2], r[3]), Point::new(r[0], r[3])]
    }

    fn placed_cells(&self) -> impl Iterator<Item = (usize, Mat3, [Point; 4])> + '_ {
        self.cells.iter().enumerate().filter_map(|(ci, cell)| Some((ci, self.frame_or_neighbour(ci), (*cell)?)))
    }

    fn static_bounds(&self) -> [f64; 4] {
        let b = self.layout.layout.bounds;
        let corners = [(b[0], b[1]), (b[2], b[1]), (b[2], b[3]), (b[0], b[3])].map(|(x, y)| self.layout.to_layer * Point::new(f64::from(x), f64::from(y)));
        let (xs, ys) = (corners.iter().map(|p| p.x), corners.iter().map(|p| p.y));
        [
            xs.clone().fold(f64::INFINITY, f64::min) - POINT_TEXT_PAD,
            ys.clone().fold(f64::INFINITY, f64::min) - POINT_TEXT_PAD,
            xs.fold(f64::NEG_INFINITY, f64::max) + POINT_TEXT_PAD,
            ys.fold(f64::NEG_INFINITY, f64::max) + POINT_TEXT_PAD,
        ]
    }
}

/// Each character's own map, else the nearest earlier then later character's on its line (a
/// ligature's later characters, a line's newline), else the nearest earlier then later drawn map
/// anywhere (a blank line's line break, which has no glyph), else `fallback`.
fn shared_frames(layout: &TextLayout, frames: &[Option<Mat3>], fallback: Mat3) -> Vec<Mat3> {
    let lines: Vec<usize> = (0..layout.chars).map(|ci| layout.line_of_char(ci)).collect();
    let own = |ci: usize| frames.get(ci).copied().flatten().map(|m| (lines[ci], m));
    let mut shared: Vec<Option<Mat3>> = vec![None; layout.chars];
    let mut before = None;
    for ci in 0..layout.chars {
        before = own(ci).or(before);
        shared[ci] = before.filter(|(line, _)| *line == lines[ci]).map(|(_, m)| m);
    }
    let mut after = None;
    for ci in (0..layout.chars).rev() {
        after = own(ci).or(after);
        shared[ci] = shared[ci].or(after.filter(|(line, _)| *line == lines[ci]).map(|(_, m)| m));
    }
    let mut earlier = None;
    for ci in 0..layout.chars {
        earlier = frames.get(ci).copied().flatten().or(earlier);
        shared[ci] = shared[ci].or(earlier);
    }
    let mut later = None;
    for ci in (0..layout.chars).rev() {
        later = frames.get(ci).copied().flatten().or(later);
        shared[ci] = shared[ci].or(later);
    }
    shared.into_iter().map(|m| m.unwrap_or(fallback)).collect()
}

/// Each character's cell in the layout (layer space): its line's height across its own span, as
/// [`TextLayout::selection_quads`] gives it, in one pass over the lines.
pub(super) fn layout_cells(layout: &TextLayout) -> Vec<Option<[Point; 4]>> {
    let mut cells = vec![None; layout.chars];
    let at = |x: f32, y: f32| layout.to_layer * Point::new(f64::from(x), f64::from(y));
    for line in &layout.layout.lines {
        let (top, bottom) = (line.baseline - line.ascent, line.baseline + line.descent);
        for &(byte, x0, x1) in &line.cells {
            if let Some(cell) = cells.get_mut(layout.char_of_byte(byte)) {
                *cell = Some([at(x0, top), at(x1, top), at(x1, bottom), at(x0, bottom)]);
            }
        }
    }
    cells
}

fn apply(m: &Mat3, p: Point) -> Point {
    let q = m.apply(vec2(p.x, p.y));
    Point::new(q.x, q.y)
}

fn inside_rect(r: [f64; 4], p: Point) -> bool {
    p.x >= r[0] && p.x <= r[2] && p.y >= r[1] && p.y <= r[3]
}

fn inside(q: &[Point; 4], p: Point) -> bool {
    let side = |a: Point, b: Point| (b - a).cross(p - a);
    let s: Vec<f64> = (0..4).map(|i| side(q[i], q[(i + 1) % 4])).collect();
    s.iter().all(|v| *v >= 0.0) || s.iter().all(|v| *v <= 0.0)
}

fn segment_distance(a: Point, b: Point, p: Point) -> f64 {
    let ab = b - a;
    let len2 = ab.hypot2();
    let t = if len2 > 0.0 { ((p - a).dot(ab) / len2).clamp(0.0, 1.0) } else { 0.0 };
    (a + ab * t).distance(p)
}

fn edge_distance(q: &[Point; 4], p: Point) -> f64 {
    (0..4).map(|i| segment_distance(q[i], q[(i + 1) % 4], p)).fold(f64::INFINITY, f64::min)
}

fn cell_distance(q: &[Point; 4], p: Point) -> f64 {
    if inside(q, p) { 0.0 } else { edge_distance(q, p) }
}
