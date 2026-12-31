//! Text on a path: arc-length parameterisation of a (mask) path and character placement along it
//! (Path Options: Reverse Path, Perpendicular To Path, Force Alignment, First / Last Margin).

use kurbo::{BezPath, PathEl, Point, Vec2};
use std::ops::Range;

/// A flattened path measured by arc length.
#[derive(Clone, Debug, Default)]
pub struct PathMeasure {
    pts: Vec<Point>,
    /// Cumulative length at each point.
    cum: Vec<f64>,
    pub closed: bool,
}

impl PathMeasure {
    /// Measure the first subpath of `path` (reversed when `reverse`).
    pub fn new(path: &BezPath, reverse: bool) -> PathMeasure {
        let mut pts: Vec<Point> = Vec::new();
        let mut closed = false;
        let mut started = false;
        let mut done = false;
        // The tolerance grows with the path's size (0.05 for ordinary layer-sized paths): a
        // path with huge coordinates would otherwise flatten into hundreds of millions of points.
        // Only the first subpath is measured, so only it sets the tolerance and gets flattened.
        let mut first = BezPath::new();
        for el in path.iter() {
            if matches!(el, PathEl::MoveTo(_)) && !first.elements().is_empty() {
                break;
            }
            first.push(el);
            if matches!(el, PathEl::ClosePath) {
                break;
            }
        }
        // A non-finite coordinate (an infinite control point too) measures nothing.
        if !first.is_finite() {
            return PathMeasure::default();
        }
        let bbox = kurbo::Shape::bounding_box(&first);
        let size = bbox.width().max(bbox.height());
        kurbo::flatten(first.iter(), 0.05_f64.max(size * 1e-6), |el| {
            if done {
                return;
            }
            match el {
                PathEl::MoveTo(p) => {
                    if started {
                        done = true;
                    } else {
                        started = true;
                        pts.push(p);
                    }
                }
                PathEl::LineTo(p) if pts.last().is_none_or(|q| q.distance(p) > 1e-9) => {
                    pts.push(p);
                }
                PathEl::ClosePath => {
                    closed = true;
                    if let (Some(&a), Some(&b)) = (pts.first(), pts.last())
                        && a.distance(b) > 1e-9
                    {
                        pts.push(a);
                    }
                    done = true;
                }
                _ => {}
            }
        });
        if reverse {
            pts.reverse();
        }
        let mut cum = Vec::with_capacity(pts.len());
        let mut acc = 0.0;
        for (i, p) in pts.iter().enumerate() {
            if i > 0 {
                acc += pts[i - 1].distance(*p);
            }
            cum.push(acc);
        }
        PathMeasure { pts, cum, closed }
    }

    pub fn length(&self) -> f64 {
        self.cum.last().copied().unwrap_or(0.0)
    }

    pub fn is_empty(&self) -> bool {
        self.pts.len() < 2 || self.length() <= 1e-9
    }

    /// Point and unit tangent at arc length `s`. Closed paths wrap; open paths continue straight
    /// along the end tangents beyond either end.
    pub fn at(&self, s: f64) -> (Point, Vec2) {
        if self.is_empty() {
            return (self.pts.first().copied().unwrap_or(Point::ZERO), Vec2::new(1.0, 0.0));
        }
        let len = self.length();
        let s = if self.closed { s.rem_euclid(len) } else { s };
        let k = match self.cum.binary_search_by(|c| c.total_cmp(&s)) {
            Ok(i) => i.min(self.pts.len() - 2),
            Err(i) => i.clamp(1, self.pts.len() - 1) - 1,
        };
        let (a, b) = (self.pts[k], self.pts[k + 1]);
        let seg = self.cum[k + 1] - self.cum[k];
        let d = b - a;
        let tan = if seg > 0.0 { d / seg } else { Vec2::new(1.0, 0.0) };
        (a + tan * (s - self.cum[k]), tan)
    }
}

/// Where a character pivot lands on the path: the point and the tangent angle in degrees.
pub fn place(pm: &PathMeasure, s: f64, baseline_offset: f64, perpendicular: bool) -> (Point, f64) {
    let (p, t) = pm.at(s);
    // y down: the normal pointing "below" the baseline is the tangent turned clockwise.
    let n = Vec2::new(-t.y, t.x);
    let angle = if perpendicular { t.y.atan2(t.x).to_degrees() } else { 0.0 };
    let off = if perpendicular { n * baseline_offset } else { Vec2::new(0.0, baseline_offset) };
    (p + off, angle)
}

/// How a line fits its path: the path's length and whether it is a loop, First / Last Margin and
/// Force Alignment.
#[derive(Clone, Copy, Debug)]
pub struct PathFit {
    pub length: f64,
    pub closed: bool,
    pub first_margin: f64,
    pub last_margin: f64,
    pub force: bool,
}

impl PathFit {
    /// Whether Force Alignment spreads the line round the whole loop: the path is closed and
    /// First Margin and length minus Last Margin are the same point on it, a whole number of
    /// turns (not zero) apart. Margins that leave part of the loop open fit a partial arc instead.
    pub fn spans_loop(&self) -> bool {
        if !(self.closed && self.force && self.length > 0.0) {
            return false;
        }
        let span = self.length - self.last_margin - self.first_margin;
        let turns = (span / self.length).round();
        turns != 0.0 && (span - turns * self.length).abs() <= 1e-9 * self.length
    }
}

/// Arc-length positions for character pivots of one line, given each pivot's x along the
/// line, the line's [x0, x1] extent, the [left, right] edges of its visible content and alignment
/// (0 = left, 1 = centre, 2 = right). With Force Alignment only the pivots in `visible` (the line
/// without its logically trailing white space, at either visual end) are fitted round the path,
/// open or closed; the rest follow them by the same map, so trailing white space never moves the
/// fit. A single visible pivot cannot span an open path, so an open path with fewer than two
/// visible pivots fits every pivot instead. When the margins span the whole loop
/// ([`PathFit::spans_loop`]) the content's outer edges `ends` go on the margins, so the gap across
/// the seam matches the others; on a partial arc the first and last visible pivots go on them.
pub fn arc_positions(xs: &[f64], visible: Range<usize>, line: [f64; 2], ends: [f64; 2], align: u8, fit: &PathFit) -> Vec<f64> {
    if xs.is_empty() {
        return vec![];
    }
    let PathFit { length, closed, first_margin, last_margin, force } = *fit;
    if force {
        let (a, b) = (first_margin, length - last_margin);
        let seam = fit.spans_loop();
        let fitted = match xs.get(visible) {
            Some(v) if !v.is_empty() && (closed || v.len() > 1) => v,
            _ => xs,
        };
        let (x0, x1) = (fitted[0], fitted[fitted.len() - 1]);
        let (pivot_span, edge_span) = (x1 - x0, ends[1] - ends[0]);
        let pivots_meet = pivot_span.abs() < 1e-9;
        let apart = fitted.iter().any(|x| (x - x0).abs() >= 1e-9);
        // The edges enclose every fitted pivot (their slots reach past the first and last), so an
        // edge span narrower than the pivots' spread is not the line's extent: dividing by it
        // would scatter the characters round the loop.
        let (lo, hi) = fitted.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &x| (lo.min(x), hi.max(x)));
        let edges_usable = seam && apart && edge_span.abs() >= (hi - lo).max(1e-9) && (pivots_meet || edge_span.signum() == pivot_span.signum());
        let (l0, l1) = match (edges_usable, pivots_meet) {
            (true, _) => (ends[0], ends[1]),
            (false, false) => (x0, x1),
            // The loop's content keeps its shape, translated onto the start, when its edges
            // give a span (a single visible character's trailing white space keeps its place).
            (false, true) if seam && edge_span.abs() >= 1e-9 => return xs.iter().map(|x| a + x - x0).collect(),
            // The pivots coincide and the edges give no span: the characters collapse to the start.
            (false, true) => return vec![a; xs.len()],
        };
        return xs.iter().map(|x| a + (b - a) * (x - l0) / (l1 - l0)).collect();
    }
    match align {
        1 => {
            let mid = (first_margin + length - last_margin) * 0.5;
            let c = (line[0] + line[1]) * 0.5;
            xs.iter().map(|x| mid + x - c).collect()
        }
        2 => xs.iter().map(|x| length - last_margin - (line[1] - x)).collect(),
        _ => xs.iter().map(|x| first_margin + x - line[0]).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_huge_curve_flattens_into_a_bounded_number_of_points() {
        let mut p = BezPath::new();
        p.move_to((0.0, 0.0));
        p.curve_to((1e15, 0.0), (1e15, 1e15), (0.0, 1e15));
        let m = PathMeasure::new(&p, false);
        assert!(m.pts.len() < 100_000, "{}", m.pts.len());
        assert!(m.length() > 1e15);
        // Non-finite coordinates measure nothing.
        let mut q = BezPath::new();
        q.move_to((0.0, 0.0));
        q.curve_to((f64::INFINITY, 0.0), (1.0, 1.0), (2.0, 0.0));
        assert_eq!(PathMeasure::new(&q, false).pts.len(), 0);
        // Even with finite endpoints, an infinite control point is refused before flattening.
        let mut r = BezPath::new();
        r.move_to((0.0, 0.0));
        r.curve_to((f64::INFINITY, f64::INFINITY), (f64::INFINITY, 0.0), (1.0, 0.0));
        assert_eq!(PathMeasure::new(&r, false).pts.len(), 0);
    }

    #[test]
    fn a_distant_second_subpath_does_not_coarsen_the_first() {
        let mut p = BezPath::new();
        p.move_to((0.0, 0.0));
        p.curve_to((0.0, 100.0), (100.0, 100.0), (100.0, 0.0));
        p.move_to((1e9, 1e9));
        p.line_to((1e9 + 1.0, 1e9));
        let m = PathMeasure::new(&p, false);
        assert!(m.pts.len() > 10, "{}", m.pts.len());
        assert!(m.length() > 150.0, "{}", m.length());
    }

    #[test]
    fn measures_a_line_and_a_circle() {
        let mut p = BezPath::new();
        p.move_to((0.0, 0.0));
        p.line_to((100.0, 0.0));
        p.line_to((100.0, 50.0));
        let m = PathMeasure::new(&p, false);
        assert!((m.length() - 150.0).abs() < 1e-9);
        let (q, t) = m.at(120.0);
        assert!((q.x - 100.0).abs() < 1e-9 && (q.y - 20.0).abs() < 1e-9);
        assert!((t.y - 1.0).abs() < 1e-9);
        // Past the end: straight along the end tangent.
        let (q, _) = m.at(160.0);
        assert!((q.y - 60.0).abs() < 1e-9);
        let r = PathMeasure::new(&p, true);
        assert!((r.at(0.0).0.y - 50.0).abs() < 1e-9);

        let c = kurbo::Circle::new((0.0, 0.0), 100.0);
        let path = kurbo::Shape::to_path(&c, 0.01);
        let m = PathMeasure::new(&path, false);
        assert!(m.closed);
        assert!((m.length() - 2.0 * std::f64::consts::PI * 100.0).abs() < 0.5, "{}", m.length());
        // Every point is on the circle; wraps.
        for k in 0..10 {
            let (q, _) = m.at(k as f64 * 97.0);
            assert!((q.to_vec2().hypot() - 100.0).abs() < 0.05);
        }
    }

    #[test]
    fn placement_perpendicular_and_margins() {
        let mut p = BezPath::new();
        p.move_to((0.0, 100.0));
        p.line_to((0.0, 0.0)); // straight up
        let m = PathMeasure::new(&p, false);
        let (q, a) = place(&m, 30.0, 0.0, true);
        assert!((q.y - 70.0).abs() < 1e-9 && (a + 90.0).abs() < 1e-9);
        // Baseline offset below the path (y down) turns with the path: to the right of travel... up = -y → normal = (1, 0).
        let (q, _) = place(&m, 30.0, 10.0, true);
        assert!((q.x - 10.0).abs() < 1e-9, "{q:?}");
        let (q, a) = place(&m, 30.0, 10.0, false);
        assert!(a == 0.0 && (q.y - 80.0).abs() < 1e-9);
        let xs = [0.0, 10.0, 20.0];
        let fit = |first_margin, last_margin, force| PathFit { length: 100.0, closed: false, first_margin, last_margin, force };
        assert_eq!(arc_positions(&xs, 0..3, [0.0, 20.0], [-5.0, 25.0], 0, &fit(5.0, 0.0, false)), vec![5.0, 15.0, 25.0]);
        assert_eq!(arc_positions(&xs, 0..3, [0.0, 20.0], [-5.0, 25.0], 2, &fit(0.0, 10.0, false)), vec![70.0, 80.0, 90.0]);
        assert_eq!(arc_positions(&xs, 0..3, [0.0, 20.0], [-5.0, 25.0], 1, &fit(0.0, 0.0, false)), vec![40.0, 50.0, 60.0]);
        assert_eq!(arc_positions(&xs, 0..3, [0.0, 20.0], [-5.0, 25.0], 0, &fit(10.0, 10.0, true)), vec![10.0, 50.0, 90.0]);
    }

    #[test]
    fn forced_text_on_a_loop_keeps_distinct_pivots_apart_when_its_edges_collapse() {
        let fit = PathFit { length: 100.0, closed: true, first_margin: 0.0, last_margin: 0.0, force: true };
        assert_eq!(arc_positions(&[-2.5, -7.5, -12.5], 0..3, [0.0, 0.0], [-7.5, -7.5], 0, &fit), vec![0.0, 50.0, 100.0]);
        assert_eq!(arc_positions(&[5.0, 5.0], 0..2, [0.0, 10.0], [0.0, 10.0], 0, &fit), vec![0.0, 0.0]);
        assert_eq!(arc_positions(&[5.0, 15.0, 5.0], 0..3, [0.0, 20.0], [0.0, 20.0], 0, &fit), vec![25.0, 75.0, 25.0]);
    }

    #[test]
    fn a_narrow_edge_span_does_not_scatter_the_pivots_round_a_loop() {
        let fit = PathFit { length: 100.0, closed: true, first_margin: 0.0, last_margin: 0.0, force: true };
        let pos = arc_positions(&[5.0, 6.0, 7.0], 0..3, [0.0, 20.0], [0.0, 0.001], 0, &fit);
        assert!(pos.iter().all(|p| (0.0..=100.0).contains(p)), "{pos:?}");
        assert!(pos.windows(2).all(|w| w[1] > w[0]), "{pos:?}");
    }

    #[test]
    fn a_loop_whose_pivots_and_edges_all_coincide_collapses_to_its_start() {
        let fit = PathFit { length: 100.0, closed: true, first_margin: 30.0, last_margin: 0.0, force: true };
        let pos = arc_positions(&[5.0, 15.0, 5.0], 0..3, [0.0, 20.0], [0.0, 0.0], 0, &fit);
        assert!(pos.iter().all(|p| (p - 30.0).abs() < 1e-9), "{pos:?}");
    }

    #[test]
    fn forced_text_on_a_partial_arc_of_a_loop_puts_its_end_pivots_on_the_margins() {
        // Margins 10 and 40 leave 60..110 of the loop open: the first and last visible pivots go
        // on 10 and 100 - 40 = 60, the others in proportion, trailing white space after them.
        let fit = PathFit { length: 100.0, closed: true, first_margin: 10.0, last_margin: 40.0, force: true };
        assert!(!fit.spans_loop());
        assert_eq!(arc_positions(&[5.0, 15.0], 0..2, [0.0, 20.0], [0.0, 20.0], 0, &fit), vec![10.0, 60.0]);
        assert_eq!(arc_positions(&[5.0, 10.0, 15.0], 0..3, [0.0, 20.0], [0.0, 20.0], 0, &fit), vec![10.0, 35.0, 60.0]);
        assert_eq!(arc_positions(&[5.0, 15.0, 25.0], 0..2, [0.0, 30.0], [0.0, 20.0], 0, &fit), vec![10.0, 60.0, 110.0]);
        // Margins 10 and -10 span the whole loop from 10 to 110: the edges 0 and 20 go there.
        let shifted_loop = PathFit { last_margin: -10.0, ..fit };
        assert!(shifted_loop.spans_loop());
        assert_eq!(arc_positions(&[5.0, 15.0], 0..2, [0.0, 20.0], [0.0, 20.0], 0, &shifted_loop), vec![35.0, 85.0]);
    }

    #[test]
    fn trailing_white_space_on_a_loop_follows_the_fitted_content() {
        let fit = PathFit { length: 100.0, closed: true, first_margin: 0.0, last_margin: 0.0, force: true };
        assert_eq!(arc_positions(&[5.0, 15.0, 25.0, 35.0], 0..2, [0.0, 40.0], [0.0, 20.0], 0, &fit), vec![25.0, 75.0, 125.0, 175.0]);
        assert_eq!(arc_positions(&[5.0, 15.0, 25.0], 0..1, [0.0, 30.0], [0.0, 10.0], 0, &fit), vec![0.0, 10.0, 20.0]);
        let right_to_left = PathFit { length: 90.0, ..fit };
        assert_eq!(arc_positions(&[-5.0, 5.0, 15.0, 25.0], 1..4, [-10.0, 30.0], [0.0, 30.0], 0, &right_to_left), vec![-15.0, 15.0, 45.0, 75.0]);
        let open = PathFit { closed: false, ..fit };
        assert_eq!(arc_positions(&[5.0, 15.0, 25.0], 0..1, [0.0, 30.0], [0.0, 10.0], 0, &open), vec![0.0, 50.0, 100.0]);
    }

    #[test]
    fn trailing_white_space_on_an_open_path_does_not_move_the_fit() {
        let fit = PathFit { length: 100.0, closed: false, first_margin: 0.0, last_margin: 0.0, force: true };
        let alone = arc_positions(&[5.0, 15.0], 0..2, [0.0, 20.0], [0.0, 20.0], 0, &fit);
        let with = arc_positions(&[5.0, 15.0, 25.0], 0..2, [0.0, 30.0], [0.0, 30.0], 0, &fit);
        assert_eq!(alone.len(), 2);
        assert_eq!(with.len(), 3);
        for (a, b) in alone.iter().zip(&with) {
            assert!((a - b).abs() < 1e-9, "{alone:?} became {with:?}");
        }
    }
}
