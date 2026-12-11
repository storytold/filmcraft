//! Motion path: the route a selected clip's Motion > Position takes from its first keyframe to its
//! last, painted on the Program picture under the canvas controls (Premiere shows the same line).
//! Keyframes are squares with an arrow on each leg for the direction of travel, and the position
//! at the playhead is a dot.
//!
//! Interpolation eases every component of a position with the same factor, so each leg is a straight
//! line between its two keyframe values whatever the interpolation (it changes the speed along the
//! leg, not the route). The path is therefore just the keyframe values joined up: no sampling.
//!
//! The one exception is a Hold leg: the value stays at the first keyframe and jumps at the second,
//! so nothing travels. It is drawn faint and thin with no arrow, to show where the jump goes.
//!
//! Display only: the keyframe squares are registered for automation
//! (`program.motionPath.<clip>.keyframe.<media ticks>`) but cannot be dragged. Edit Position keyframes in Effect
//! Controls.

use craft::behavior::{CanvasView, kurbo::Point};
use craft::ui::primitives::{ContentPainterCx, StrokeWidth};
use egui::{Pos2, Rect, Stroke, StrokeKind, Vec2, vec2};
use filmcraft_project::Interpolation;

use crate::FilmcraftApp;

/// Keyframes past this many are ignored, so a hostile project cannot make the overlay allocate.
const MAX_KEYFRAMES: usize = 512;
/// Legs longer than this many screen points are drawn as one solid line: a dotted line makes a
/// segment per few points, so a huge Position value would build millions of them.
const MAX_DOTTED_LEN: f32 = 20_000.0;
/// The dotted line's pattern, in screen points: a dot this long every `DOT_SPACING`. With
/// `MAX_DOTTED_LEN` it bounds the segments of one leg.
const DOT_LEN: f32 = 1.2;
const DOT_SPACING: f32 = 5.0;
/// The shortest leg, in screen points, that gets a direction arrow.
const ARROW_MIN_LEG: f32 = 24.0;
/// How opaque a Hold leg is.
const HOLD_FADE: f32 = 0.35;
/// How far past the picture the path still shows, in screen points: a keyframe at the frame's edge
/// keeps its whole square.
const PICTURE_MARGIN: f32 = 8.0;

/// One selected clip's path, in sequence pixels: each keyframe's point, interpolation and media time.
struct ClipPath {
    clip: u64,
    points: Vec<(Point, Interpolation, i64)>,
    now: Point,
    reverse: bool,
}

/// The Position paths of the selected clips under the playhead, in sequence pixels.
pub(crate) struct MotionPath {
    clips: Vec<ClipPath>,
    frame: (u32, u32),
    /// The sequence's pixel aspect: the Program canvas's document is in square units, `par` times as wide.
    par: f64,
}

/// The paths of the selected clips under the playhead whose Motion Position has keyframes; `None`
/// when there are none.
pub(crate) fn path(app: &FilmcraftApp) -> Option<MotionPath> {
    let seq = app.session.active_sequence()?;
    let ph = app.session.playhead();
    let mut clips = Vec::new();
    for clip in &app.session.state.selection {
        let Some((_, it)) = seq.find_item(*clip) else { continue };
        if ph < it.start || ph >= it.end() {
            continue;
        }
        let Some(motion) = it.effect("motion").filter(|m| m.enabled) else { continue };
        let Some(param) = motion.param("position").filter(|p| p.keyframes.len() >= 2) else { continue };
        let points = param
            .keyframes
            .iter()
            .take(MAX_KEYFRAMES)
            .filter_map(|k| {
                let v = k.value.as_vec2()?;
                (v.x.is_finite() && v.y.is_finite()).then_some((Point::new(v.x, v.y), k.interp, k.time.0))
            })
            .collect();
        let now = motion.vec2_at("position", it.effect_time_at(ph));
        clips.push(ClipPath { clip: clip.0, points, now: Point::new(now.x, now.y), reverse: it.reverse });
    }
    let par = crate::panels::monitor_view::pixel_aspect(app, crate::panels::monitor::Which::Program);
    let par = if par.is_finite() && par > 0.0 { par } else { 1.0 };
    (!clips.is_empty()).then_some(MotionPath { clips, frame: (seq.settings.width, seq.settings.height), par })
}

/// The dots of the leg `a`→`b` on screen, as short segments; one solid segment when the leg is too
/// long (or its length is not a number) to dot, and none when an end is not a number.
pub(crate) fn leg_segments(a: Pos2, b: Pos2) -> Vec<(Pos2, Pos2)> {
    if !a.is_finite() || !b.is_finite() {
        return Vec::new();
    }
    let len = (b - a).length();
    if !len.is_finite() || len > MAX_DOTTED_LEN {
        return vec![(a, b)];
    }
    if len <= 0.0 {
        return Vec::new();
    }
    let dir = (b - a) / len;
    let mut segments = Vec::new();
    let mut at = 0.0;
    while at < len {
        segments.push((a + dir * at, a + dir * (at + DOT_LEN).min(len)));
        at += DOT_SPACING;
    }
    segments
}

/// Unit direction of travel along the leg `a`→`b`, or `None` when the leg is too short for an arrow.
/// A reversed clip evaluates its effects backwards in media time, so it travels `b`→`a`.
fn travel_dir(a: Pos2, b: Pos2, reverse: bool) -> Option<Vec2> {
    let d = if reverse { a - b } else { b - a };
    let len = d.length();
    (len.is_finite() && len >= ARROW_MIN_LEG).then(|| d / len)
}

impl MotionPath {
    /// The screen point of sequence pixel `p`: through the pixel aspect into the canvas's square units, then `view`.
    fn to_screen(&self, view: &CanvasView, p: Point) -> Pos2 {
        view.to_screen(Point::new(p.x * self.par, p.y))
    }

    /// Paints the paths through `view`, inside the picture's paint and so under the canvas
    /// controls. Returns each keyframe square's screen rect and automation id.
    pub(crate) fn paint(&self, cx: &ContentPainterCx<'_>, view: &CanvasView) -> Vec<(Rect, String)> {
        let (w, h) = (f64::from(self.frame.0), f64::from(self.frame.1));
        let corners = [Point::new(0.0, 0.0), Point::new(w, 0.0), Point::new(w, h), Point::new(0.0, h)].map(|p| self.to_screen(view, p));
        if self.frame.0 == 0 || self.frame.1 == 0 || !corners.iter().all(|p| p.is_finite()) {
            return Vec::new();
        }
        let mut keys = Vec::new();
        cx.clipped(Rect::from_points(&corners).expand(PICTURE_MARGIN), |cx| keys = self.paint_clipped(cx, view));
        keys
    }

    fn paint_clipped(&self, cx: &ContentPainterCx<'_>, view: &CanvasView) -> Vec<(Rect, String)> {
        let style = cx.style_cx();
        let overlay = &style.tokens.color.overlay;
        let (line, fill) = (style.color(overlay.line).egui(), style.color(overlay.handle_fill).egui());
        let side = style.tokens.size.handle.sm;
        let mut keys = Vec::new();
        let (leg, mark) = (Stroke::new(cx.stroke_width(StrokeWidth::Medium), line), Stroke::new(cx.stroke_width(StrokeWidth::Thin), line));
        for clip in &self.clips {
            let points: Vec<_> =
                clip.points.iter().map(|(p, interp, time)| (self.to_screen(view, *p), *interp, *time)).filter(|(p, ..)| p.is_finite()).collect();
            for pair in points.windows(2) {
                let [(a, interp, _), (b, ..)] = pair else { continue };
                if *interp == Interpolation::Hold {
                    // nothing travels on a Hold leg: the value jumps at the next keyframe
                    cx.faded(HOLD_FADE, |cx| {
                        for (from, to) in leg_segments(*a, *b) {
                            cx.painter.line_segment([from, to], mark);
                        }
                    });
                    continue;
                }
                for (from, to) in leg_segments(*a, *b) {
                    cx.painter.line_segment([from, to], leg);
                }
                // a chevron one small handle across at the middle of the leg, pointing along it
                if let Some(n) = travel_dir(*a, *b, clip.reverse) {
                    let (mid, half) = (a.lerp(*b, 0.5), side / 2.0);
                    let across = vec2(-n.y, n.x) * half;
                    cx.painter.line_segment([mid - n * half + across, mid + n * half], leg);
                    cx.painter.line_segment([mid - n * half - across, mid + n * half], leg);
                }
            }
            for (p, _, time) in points {
                let square = Rect::from_center_size(p, vec2(side, side));
                cx.painter.rect_filled(square, 0.0, fill);
                cx.painter.rect_stroke(square, 0.0, leg, StrokeKind::Middle);
                keys.push((square, format!("program.motionPath.{}.keyframe.{time}", clip.clip)));
            }
            let now = self.to_screen(view, clip.now);
            if now.is_finite() {
                cx.painter.circle_filled(now, side / 2.0, line);
                cx.painter.circle_stroke(now, side / 2.0, Stroke::new(cx.stroke_width(StrokeWidth::Thin), fill));
            }
        }
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    #[test]
    fn arrows_follow_playback_direction_and_flip_for_reversed_clips() {
        let (a, b) = (pos2(0.0, 0.0), pos2(100.0, 0.0));
        assert_eq!(travel_dir(a, b, false), Some(vec2(1.0, 0.0)));
        assert_eq!(travel_dir(a, b, true), Some(vec2(-1.0, 0.0)));
        assert_eq!(travel_dir(a, pos2(10.0, 0.0), true), None);
    }

    #[test]
    fn hostile_numbers_draw_nothing_instead_of_panicking() {
        assert!(leg_segments(pos2(f32::NAN, 0.0), Pos2::ZERO).is_empty());
        assert!(leg_segments(Pos2::ZERO, pos2(f32::INFINITY, 0.0)).is_empty());
    }

    #[test]
    fn a_huge_position_does_not_build_millions_of_shapes() {
        assert!(leg_segments(Pos2::ZERO, pos2(1e9, 1e9)).len() <= 1);
        assert!(leg_segments(Pos2::ZERO, pos2(MAX_DOTTED_LEN, 0.0)).len() as f32 <= MAX_DOTTED_LEN / DOT_SPACING + 1.0);
    }
}
