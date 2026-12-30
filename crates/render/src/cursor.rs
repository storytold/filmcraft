//! Post-recording Cursor Effects: draws the pointer, click highlight and click zoom from the
//! events recorded with a capture, at render time. Because the movie holds clean frames, the
//! cursor's visibility, size, click highlight and zoom settings can be changed in Effect Controls
//! or with `effects.setParam` after the take and re-rendered for the program monitor and export.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use filmcraft_color::srgb_to_linear;
use filmcraft_project::{CursorEvent, EffectInstance, KeyEvent, ZoomEvent};
use filmcraft_time::TICKS_PER_SECOND;
use rayon::prelude::*;

use crate::effects::{FxCtx, b, choice, f};
use crate::image::Image;

struct DragSpan {
    start: i64,
    end: i64,
}

struct CursorData {
    events: Vec<CursorEvent>,
    downs: Vec<(i64, f32, f32)>,
    keys: Vec<KeyEvent>,
    zooms: Vec<ZoomEvent>,
    drags: Vec<DragSpan>,
}

impl CursorData {
    /// The pointer position at media time `t`, interpolated between surrounding samples.
    fn pointer_at(&self, t: i64) -> (f32, f32) {
        let events = &self.events;
        if events.is_empty() {
            return (0.5, 0.5);
        }
        let idx = events.partition_point(|e| e.time <= t);
        if idx == 0 {
            let e = &events[0];
            return (e.x, e.y);
        }
        let prev = &events[idx - 1];
        let Some(next) = events.get(idx) else {
            return (prev.x, prev.y);
        };
        let span = next.time - prev.time;
        if span <= 0 {
            return (next.x, next.y);
        }
        // A long gap (a pause or a stationary pointer with no samples) holds the last position
        // instead of slowly gliding toward the next sample.
        if span > TICKS_PER_SECOND / 4 {
            return (prev.x, prev.y);
        }
        let k = ((t - prev.time) as f32 / span as f32).clamp(0.0, 1.0);
        (prev.x + (next.x - prev.x) * k, prev.y + (next.y - prev.y) * k)
    }

    /// The latest button-down at or before media time `t`.
    fn last_down(&self, t: i64) -> Option<(i64, f32, f32)> {
        let idx = self.downs.partition_point(|(time, _, _)| *time <= t);
        idx.checked_sub(1).map(|i| self.downs[i])
    }

    /// A lagging pointer position for cursor-follow zoom: the mean of the samples in the last
    /// `window_ticks` up to `t`, so the framing glides instead of jumping between samples.
    fn smoothed_pointer_at(&self, t: i64, window_ticks: i64) -> (f32, f32) {
        if self.events.is_empty() {
            return (0.5, 0.5);
        }
        let start = t.saturating_sub(window_ticks.max(1));
        let lo = self.events.partition_point(|e| e.time < start);
        let hi = self.events.partition_point(|e| e.time <= t);
        let (mut sx, mut sy, mut n) = (0.0f32, 0.0f32, 0u32);
        for e in &self.events[lo..hi] {
            sx += e.x;
            sy += e.y;
            n += 1;
        }
        if n == 0 { self.pointer_at(t) } else { (sx / n as f32, sy / n as f32) }
    }

    /// Whether the button is currently held at media time `t`.
    fn is_down_at(&self, t: i64) -> bool {
        let mut down = false;
        for e in &self.events {
            if e.time > t {
                break;
            }
            match e.kind.as_str() {
                "down" => down = true,
                "up" => down = false,
                _ => {}
            }
        }
        down
    }

    /// The zoom target of the `action` mode at `t`: the newest active click pulse, drag hold,
    /// or (when enabled) key pulse, with the pointer as drag centre.
    fn action_target(&self, t: i64, zoom_factor: f32, zoom_duration_ticks: i64, include_keys: bool, smooth_ticks: i64) -> Option<(f32, f32, f32)> {
        let mut best: Option<(i64, f32, f32, f32)> = None;
        let duration = zoom_duration_ticks.max(1);
        for &(down_time, x, y) in &self.downs {
            if t >= down_time && t < down_time + duration {
                let p = ((t - down_time) as f32 / duration as f32).clamp(0.0, 1.0);
                let zoom = 1.0 + (zoom_factor - 1.0) * (p * std::f32::consts::PI).sin();
                if best.as_ref().is_none_or(|b| down_time >= b.0) {
                    best = Some((down_time, zoom, x, y));
                }
            }
        }
        let ramp = (TICKS_PER_SECOND / 7).max(1);
        for drag in &self.drags {
            let end = drag.end.max(drag.start + ramp);
            if t >= drag.start && t <= end {
                let rin = ((t - drag.start) as f32 / ramp as f32).clamp(0.0, 1.0);
                let rout = if drag.end >= i64::MAX / 4 { 1.0 } else { ((end - t) as f32 / ramp as f32).clamp(0.0, 1.0) };
                let zoom = 1.0 + (zoom_factor - 1.0) * rin.min(rout);
                let (x, y) = if smooth_ticks > 0 { self.smoothed_pointer_at(t, smooth_ticks) } else { self.pointer_at(t) };
                if best.as_ref().is_none_or(|b| drag.start >= b.0) {
                    best = Some((drag.start, zoom, x, y));
                }
            }
        }
        if include_keys {
            for key in &self.keys {
                if t >= key.time && t < key.time + duration {
                    let p = ((t - key.time) as f32 / duration as f32).clamp(0.0, 1.0);
                    let zoom = 1.0 + (zoom_factor - 1.0) * (p * std::f32::consts::PI).sin();
                    let (x, y) = self.pointer_at(key.time);
                    if best.as_ref().is_none_or(|b| key.time >= b.0) {
                        best = Some((key.time, zoom, x, y));
                    }
                }
            }
        }
        best.map(|(_, zoom, x, y)| (zoom, x, y))
    }

    /// The newest active manual zoom pulse at `t`, if any.
    fn manual_target(&self, t: i64) -> Option<(f32, f32, f32)> {
        let mut best: Option<(i64, f32, f32, f32)> = None;
        for z in &self.zooms {
            let dur = (f64::from(z.duration) * TICKS_PER_SECOND as f64) as i64;
            if dur <= 0 || z.time > t || t >= z.time + dur {
                continue;
            }
            let p = ((t - z.time) as f32 / dur as f32).clamp(0.0, 1.0);
            let zoom = 1.0 + (z.factor - 1.0) * (p * std::f32::consts::PI).sin();
            if best.as_ref().is_none_or(|b| z.time >= b.0) {
                best = Some((z.time, zoom, z.x, z.y));
            }
        }
        best.map(|(_, zoom, x, y)| (zoom, x, y))
    }
}

/// Derives drag intervals from pointer events: an explicit `drag` event, or a `move` more than
/// about 2% of the frame from the button-down position while held. Old recordings without
/// `drag` events work the same way.
fn derive_drags(events: &[CursorEvent]) -> Vec<DragSpan> {
    let mut out = Vec::new();
    let mut down: Option<(f32, f32)> = None;
    let mut active: Option<DragSpan> = None;
    for e in events {
        match e.kind.as_str() {
            "down" => {
                if let Some(span) = active.take() {
                    out.push(span);
                }
                down = Some((e.x, e.y));
            }
            "up" => {
                if let Some(mut span) = active.take() {
                    span.end = e.time.max(span.end);
                    out.push(span);
                }
                down = None;
            }
            "drag" => {
                if let Some(span) = active.as_mut() {
                    span.end = e.time;
                } else {
                    active = Some(DragSpan { start: e.time, end: e.time });
                }
            }
            "move" => {
                if let Some((dx, dy)) = down
                    && (e.x - dx) * (e.x - dx) + (e.y - dy) * (e.y - dy) > 0.02 * 0.02
                {
                    if let Some(span) = active.as_mut() {
                        span.end = e.time;
                    } else {
                        active = Some(DragSpan { start: e.time, end: e.time });
                    }
                } else if let Some(span) = active.as_mut() {
                    span.end = e.time;
                }
            }
            _ => {}
        }
    }
    if let Some(mut span) = active {
        span.end = i64::MAX / 2;
        out.push(span);
    }
    out
}

/// Unpacked events cached by the track's identity so rendering does not decode the packed string
/// on every frame.
fn track_data(e: &EffectInstance) -> Option<Arc<CursorData>> {
    let track = e.cursor.as_deref()?;
    let identity = if track.identity != 0 { track.identity } else { filmcraft_project::effect::cursor_events_identity(&track.samples) };
    static CACHE: OnceLock<Mutex<HashMap<u64, Arc<CursorData>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(data) = guard.get(&identity)
    {
        return Some(Arc::clone(data));
    }
    let events = filmcraft_project::effect::unpack_cursor_events(&track.samples)?;
    let keys = filmcraft_project::effect::unpack_key_events(&track.keys).unwrap_or_default();
    let zooms = filmcraft_project::effect::unpack_zoom_events(&track.zooms).unwrap_or_default();
    if events.is_empty() && keys.is_empty() && zooms.is_empty() {
        return None;
    }
    let downs = events.iter().filter(|ev| ev.kind == "down").map(|ev| (ev.time, ev.x, ev.y)).collect();
    let drags = derive_drags(&events);
    let data = Arc::new(CursorData { events, downs, keys, zooms, drags });
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 32 {
            guard.clear();
        }
        guard.insert(identity, Arc::clone(&data));
    }
    Some(data)
}

const ARROW: [(f32, f32); 7] = [(0.0, 0.0), (0.0, 16.0), (3.8, 12.4), (6.6, 18.8), (8.8, 17.7), (6.0, 11.3), (10.8, 11.3)];

fn blend_pixel(img: &mut Image, x: i32, y: i32, color: [f32; 3], alpha: f32) {
    if alpha <= 0.0 || x < 0 || y < 0 || x >= img.w as i32 || y >= img.h as i32 {
        return;
    }
    let i = ((y as usize) * img.w + x as usize) * 4;
    let a = alpha.clamp(0.0, 1.0);
    let dst_a = img.px[i + 3];
    for (k, c) in color.iter().enumerate() {
        img.px[i + k] = c * a + img.px[i + k] * (1.0 - a);
    }
    img.px[i + 3] = a + dst_a * (1.0 - a);
}

fn point_in_polygon(px: f32, py: f32, pts: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn draw_cursor_arrow(img: &mut Image, x: f32, y: f32, scale: f32) {
    // One arrow unit is about one pixel at 720p, so the pointer is ~28 px high at 1080p.
    let unit = (img.h as f32 / 720.0).max(0.05) * scale.clamp(0.25, 4.0);
    let ox = x * img.w as f32;
    let oy = y * img.h as f32;
    for (dx, dy, color, alpha) in [(1.6f32, 1.6f32, [0.0f32; 3], 0.45f32), (0.0, 0.0, [1.0f32; 3], 0.95)] {
        let pts: Vec<(f32, f32)> = ARROW.iter().map(|(px, py)| (ox + (*px + dx) * unit, oy + (*py + dy) * unit)).collect();
        let min_x = ox + dx * unit - 1.0;
        let max_x = ox + (11.0 + dx) * unit + 1.0;
        let min_y = oy + dy * unit - 1.0;
        let max_y = oy + (19.0 + dy) * unit + 1.0;
        for py in min_y.floor() as i32..=max_y.ceil() as i32 {
            for px in min_x.floor() as i32..=max_x.ceil() as i32 {
                if point_in_polygon(px as f32 + 0.5, py as f32 + 0.5, &pts) {
                    blend_pixel(img, px, py, color, alpha);
                }
            }
        }
    }
}

fn draw_ring(img: &mut Image, cx: f32, cy: f32, radius: f32, width: f32, alpha: f32) {
    let color = [1.0, srgb_to_linear(0.78), srgb_to_linear(0.1)];
    let inner = (radius - width).max(0.0);
    let outer = radius + width;
    let (x0, x1) = ((cx - outer).floor() as i32, (cx + outer).ceil() as i32);
    let (y0, y1) = ((cy - outer).floor() as i32, (cy + outer).ceil() as i32);
    for py in y0..=y1 {
        for px in x0..=x1 {
            let d = ((px as f32 + 0.5 - cx).powi(2) + (py as f32 + 0.5 - cy).powi(2)).sqrt();
            if d >= inner && d <= outer {
                let edge = 1.0 - ((d - radius).abs() / width.max(1.0)).min(1.0);
                blend_pixel(img, px, py, color, alpha * (0.35 + 0.65 * edge));
            }
        }
    }
}

/// Replace `img` by the rectangle `(x0, y0, cw, ch)` (in pixels) scaled back up to the full frame.
fn zoom_crop(img: &mut Image, x0: f32, y0: f32, cw: f32, ch: f32) {
    if img.w < 2 || img.h < 2 || cw <= 0.0 || ch <= 0.0 {
        return;
    }
    let src = img.clone();
    let (w, h) = (img.w, img.h);
    let (sx, sy) = (cw / w as f32, ch / h as f32);
    img.px.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
        let sy_coord = y0 + (y as f32 + 0.5) * sy;
        for x in 0..w {
            let sx_coord = x0 + (x as f32 + 0.5) * sx;
            let p = src.sample_bilinear_clamped(sx_coord, sy_coord);
            row[x * 4..x * 4 + 4].copy_from_slice(&p);
        }
    });
}

/// Whether a recorded key label is a shortcut or special key rather than plain typing.
fn key_is_shortcut(text: &str) -> bool {
    if text.contains('+') {
        return true;
    }
    matches!(
        text,
        "Return" | "Space" | "Tab" | "Escape" | "Delete" | "Forward Delete" | "Left" | "Right" | "Up" | "Down" | "Home" | "End" | "Page Up" | "Page Down"
    ) || text.strip_prefix('F').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Applies the Cursor Effects parameters to `img` at the effect time in `cx`.
pub(crate) fn apply(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    if !e.enabled || img.w == 0 || img.h == 0 {
        return;
    }
    let Some(data) = track_data(e) else {
        return;
    };
    let t = cx.t.0;
    let duration_seconds = f64::from(f(e, "zoom_duration", cx).clamp(0.1, 5.0));
    let zoom_duration_ticks = (duration_seconds * TICKS_PER_SECOND as f64).round().max(1.0) as i64;
    let zoom_factor = f(e, "zoom_factor", cx).clamp(1.0, 4.0);
    let zoom_mode = choice(e, "zoom_mode");
    let smoothing = f(e, "cursor_smoothing", cx).clamp(0.0, 1.0);
    let smooth_ticks = (smoothing * TICKS_PER_SECOND as f32).round() as i64;
    let idle_hide = f(e, "cursor_idle_hide", cx).clamp(0.0, 10.0);
    let mut click = None;
    let mut zoomed = None;
    if let Some((down_time, click_x, click_y)) = data.last_down(t) {
        let age = (t - down_time).max(0) as f64 / TICKS_PER_SECOND as f64;
        if age < duration_seconds {
            let p = (age / duration_seconds).clamp(0.0, 1.0) as f32;
            click = Some((p, click_x, click_y));
        }
    }
    if img.w > 4 && img.h > 4 {
        let (w, h) = (img.w as f32, img.h as f32);
        // Click zoom pulses with the click; follow zoom keeps a steady factor centred on the
        // smoothed pointer; action zoom reacts to clicks/drags/keys; manual uses added zooms.
        let target = match zoom_mode {
            1 => click.map(|(p, x, y)| (1.0 + (zoom_factor - 1.0) * (p * std::f32::consts::PI).sin(), x, y)),
            2 if !data.events.is_empty() => {
                let window = if smooth_ticks > 0 { smooth_ticks } else { TICKS_PER_SECOND / 4 };
                let (x, y) = data.smoothed_pointer_at(t, window);
                Some((zoom_factor, x, y))
            }
            3 => data.action_target(t, zoom_factor, zoom_duration_ticks, b(e, "zoom_action_keys"), smooth_ticks),
            4 => data.manual_target(t),
            _ => None,
        };
        if let Some((zoom, cx, cy)) = target
            && zoom > 1.001
        {
            let cw = (w / zoom).max(2.0);
            let ch = (h / zoom).max(2.0);
            let x0 = ((cx * w) - cw * 0.5).clamp(0.0, (w - cw).max(0.0));
            let y0 = ((cy * h) - ch * 0.5).clamp(0.0, (h - ch).max(0.0));
            zoom_crop(img, x0, y0, cw, ch);
            zoomed = Some((x0, y0, cw, ch));
        }
    }
    let (w, h) = (img.w as f32, img.h as f32);
    let map = |x: f32, y: f32| -> (f32, f32) {
        if let Some((x0, y0, cw, ch)) = zoomed {
            let nx = ((x * w) - x0) / cw;
            let ny = ((y * h) - y0) / ch;
            (nx, ny)
        } else {
            (x, y)
        }
    };
    if b(e, "click_highlight")
        && let Some((p, click_x, click_y)) = click
    {
        let (mx, my) = map(click_x, click_y);
        let ratio = (img.h as f32 / 720.0).max(0.05);
        let base = ratio * 18.0;
        let radius = base * (0.6 + 1.8 * p);
        let alpha = (1.0 - p) * 0.9;
        draw_ring(img, mx * w, my * h, radius, 3.0 * ratio, alpha);
    }
    if b(e, "cursor_visible") && !data.events.is_empty() {
        let idle_ticks = (idle_hide * TICKS_PER_SECOND as f32).round() as i64;
        let idle_hidden = idle_ticks > 0 && t >= idle_ticks && !data.is_down_at(t) && {
            let (ax, ay) = data.pointer_at(t);
            let (bx, by) = data.pointer_at(t - idle_ticks);
            (ax - bx) * (ax - bx) + (ay - by) * (ay - by) < 0.002 * 0.002
        };
        if !idle_hidden {
            let (px, py) = if smooth_ticks > 0 { data.smoothed_pointer_at(t, smooth_ticks) } else { data.pointer_at(t) };
            let (mx, my) = map(px, py);
            draw_cursor_arrow(img, mx, my, f(e, "cursor_scale", cx));
        }
    }
    if b(e, "keystroke_callouts") && !data.keys.is_empty() {
        let duration = f64::from(f(e, "keystroke_duration", cx).clamp(0.2, 5.0));
        let idx = data.keys.partition_point(|k| k.time <= t);
        if let Some(key) = idx.checked_sub(1).and_then(|i| data.keys.get(i)) {
            let age = (t - key.time).max(0) as f64 / TICKS_PER_SECOND as f64;
            if age < duration && !key.text.is_empty() && (!b(e, "keystroke_shortcuts_only") || key_is_shortcut(&key.text)) {
                let style = choice(e, "keystroke_style");
                let position = choice(e, "keystroke_position");
                let scale = f(e, "keystroke_size", cx).clamp(0.5, 2.5);
                let opacity = (f(e, "keystroke_opacity", cx) / 100.0).clamp(0.0, 1.0);
                let px = (img.h as f32 * 0.055 * scale).max(8.0);
                let margin_x = img.w as f32 * 0.04;
                let margin_y = img.h as f32 * 0.09;
                let (x, y, align) = match position {
                    1 => (margin_x as f64, (img.h as f32 - margin_y) as f64, 0),
                    2 => ((img.w as f32 - margin_x) as f64, (img.h as f32 - margin_y) as f64, 2),
                    3 => (margin_x as f64, margin_y as f64, 0),
                    4 => ((img.w as f32 - margin_x) as f64, margin_y as f64, 2),
                    _ => (img.w as f64 * 0.5, (img.h as f32 - margin_y) as f64, 1),
                };
                crate::graphics::burn_callout(
                    img,
                    crate::graphics::Callout {
                        text: &key.text,
                        family: "Inter",
                        pos: filmcraft_geom::Vec2::new(x, y),
                        px,
                        align,
                        style,
                        opacity,
                        color: [1.0, 1.0, 1.0, 1.0],
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::{CursorTrack, find_effect};
    use filmcraft_time::Tick;

    fn effect(events: &[CursorEvent], params: &[(&str, filmcraft_project::ParamValue)]) -> EffectInstance {
        effect_with_keys(events, &[], params)
    }

    fn effect_with_keys(events: &[CursorEvent], keys: &[KeyEvent], params: &[(&str, filmcraft_project::ParamValue)]) -> EffectInstance {
        let mut e = find_effect("cursor_effects").expect("cursor effect").instance();
        e.cursor = Some(Box::new(CursorTrack::from_events_and_keys(events, keys)));
        for (k, v) in params {
            e.params.get_mut(*k).unwrap_or_else(|| panic!("cursor_effects.{k}")).value = v.clone();
        }
        e
    }

    fn cx_at(seconds: f64) -> FxCtx<'static> {
        FxCtx {
            t: Tick::from_seconds_f64(seconds),
            px_scale: 1.0,
            mask_scale: 1.0,
            seconds,
            timecode: "00:00:00:00",
            clip_name: "Capture",
            project: None,
            env: None,
            frame_rate: 30.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        }
    }

    fn picture(w: usize, h: usize) -> Image {
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let u = x as f32 / w as f32;
                let v = y as f32 / h as f32;
                let i = (y * w + x) * 4;
                img.px[i] = 0.1 + 0.6 * u;
                img.px[i + 1] = 0.1 + 0.6 * v;
                img.px[i + 2] = 0.2 + 0.4 * (u * v);
                img.px[i + 3] = 1.0;
            }
        }
        img
    }

    #[test]
    fn pointer_is_interpolated_between_samples() {
        let events = vec![CursorEvent { time: 0, kind: "move".into(), x: 0.2, y: 0.5 }, CursorEvent { time: 1000, kind: "move".into(), x: 0.6, y: 0.3 }];
        let track = CursorTrack::from_events(&events);
        let data = CursorData { events: track.events().unwrap(), downs: Vec::new(), keys: Vec::new(), zooms: Vec::new(), drags: Vec::new() };
        let (x, y) = data.pointer_at(500);
        assert!((x - 0.4).abs() < 1e-5 && (y - 0.4).abs() < 1e-5, "{x}, {y}");
        assert_eq!(data.pointer_at(-100), (0.2, 0.5));
        assert_eq!(data.pointer_at(99_999), (0.6, 0.3));
    }

    #[test]
    fn cursor_is_drawn_only_when_visible_and_zooms_on_click() {
        let events = vec![
            CursorEvent { time: 0, kind: "move".into(), x: 0.5, y: 0.5 },
            CursorEvent { time: 100, kind: "down".into(), x: 0.5, y: 0.5 },
            CursorEvent { time: 200, kind: "up".into(), x: 0.5, y: 0.5 },
        ];
        let base = picture(160, 90);
        let mut hidden = effect(&events, &[("cursor_visible", filmcraft_project::ParamValue::Bool(false))]);
        let mut img = base.clone();
        crate::effects::apply(&mut img, &hidden, &cx_at(0.0));
        assert_eq!(img.px, base.px, "hidden cursor leaves the picture untouched");
        hidden.params.get_mut("cursor_visible").unwrap().value = filmcraft_project::ParamValue::Bool(true);
        let mut shown = base.clone();
        crate::effects::apply(&mut shown, &hidden, &cx_at(0.0));
        assert_ne!(shown.px, base.px, "visible cursor draws over the picture");

        // Zoom on click around the click time: the frame changes while the zoom lasts and returns
        // to the original picture afterwards.
        let zoom = effect(
            &events,
            &[
                ("cursor_visible", filmcraft_project::ParamValue::Bool(false)),
                ("click_highlight", filmcraft_project::ParamValue::Bool(false)),
                ("zoom_mode", filmcraft_project::ParamValue::Choice(1)),
                ("zoom_factor", filmcraft_project::ParamValue::Float(2.0)),
                ("zoom_duration", filmcraft_project::ParamValue::Float(1.0)),
            ],
        );
        let mut zoomed = base.clone();
        crate::effects::apply(&mut zoomed, &zoom, &cx_at(0.5));
        let diff = zoomed.px.iter().zip(&base.px).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(diff > 0.1, "click zoom changed the picture: {diff}");
        let mut after = base.clone();
        crate::effects::apply(&mut after, &zoom, &cx_at(2.0));
        assert_eq!(after.px, base.px, "after the zoom duration the picture is unchanged");
    }

    #[test]
    fn click_highlight_is_drawn_for_the_recorded_click() {
        let events = vec![CursorEvent { time: 0, kind: "down".into(), x: 0.5, y: 0.5 }];
        let base = Image::filled(320, 180, [0.0, 0.0, 0.0, 1.0]);
        let e = effect(
            &events,
            &[
                ("cursor_visible", filmcraft_project::ParamValue::Bool(false)),
                ("click_highlight", filmcraft_project::ParamValue::Bool(true)),
                ("zoom_duration", filmcraft_project::ParamValue::Float(1.0)),
            ],
        );
        let mut img = base.clone();
        crate::effects::apply(&mut img, &e, &cx_at(0.2));
        assert!(img.px.iter().sum::<f32>() > 0.0, "the click ring drew pixels");
        let bright = img.px.as_chunks::<4>().0.iter().filter(|p| p[0] > 0.1).count();
        assert!(bright > 10, "a visible ring has several bright pixels: {bright}");
        // The cursor itself stays hidden.
        let mut no_ring = base.clone();
        let mut off = e.clone();
        off.params.get_mut("click_highlight").unwrap().value = filmcraft_project::ParamValue::Bool(false);
        crate::effects::apply(&mut no_ring, &off, &cx_at(0.2));
        assert_eq!(no_ring.px, base.px);
    }

    #[test]
    fn follow_cursor_zooms_without_a_click_and_moves_with_the_pointer() {
        let base = picture(160, 90);
        let at = |img: &Image, x: usize, y: usize| img.px[(y * img.w + x) * 4];
        let follow = |events: &[CursorEvent]| {
            effect(
                events,
                &[
                    ("cursor_visible", filmcraft_project::ParamValue::Bool(false)),
                    ("click_highlight", filmcraft_project::ParamValue::Bool(false)),
                    ("zoom_mode", filmcraft_project::ParamValue::Choice(2)),
                    ("zoom_factor", filmcraft_project::ParamValue::Float(2.0)),
                ],
            )
        };
        let centre = [CursorEvent { time: 0, kind: "move".into(), x: 0.5, y: 0.5 }];
        let mut img = base.clone();
        crate::effects::apply(&mut img, &follow(&centre), &cx_at(0.3));
        assert!(at(&img, 0, 45) > at(&base, 0, 45) + 0.05, "left edge shows a source column inside the frame: {}", at(&img, 0, 45));
        assert!(at(&img, 159, 45) + 0.05 < at(&base, 159, 45), "right edge shows a source column inside the frame: {}", at(&img, 159, 45));
        let right = [CursorEvent { time: 0, kind: "move".into(), x: 0.8, y: 0.5 }];
        let mut moved = base.clone();
        crate::effects::apply(&mut moved, &follow(&right), &cx_at(0.3));
        assert!(at(&moved, 0, 45) > at(&img, 0, 45) + 0.05, "the framing follows the pointer to the right");
        let mut off = follow(&centre);
        off.params.get_mut("zoom_mode").unwrap().value = filmcraft_project::ParamValue::Choice(0);
        let mut plain = base.clone();
        crate::effects::apply(&mut plain, &off, &cx_at(0.3));
        assert_eq!(plain.px, base.px, "zoom off leaves the picture unchanged without a click");
    }

    #[test]
    fn action_zoom_reacts_to_clicks_drags_and_keys() {
        let base = picture(160, 90);
        let ms = |n: i64| TICKS_PER_SECOND * n / 1000;
        let events = [
            CursorEvent { time: 0, kind: "move".into(), x: 0.2, y: 0.5 },
            CursorEvent { time: ms(100), kind: "down".into(), x: 0.3, y: 0.5 },
            CursorEvent { time: ms(250), kind: "move".into(), x: 0.5, y: 0.5 },
            CursorEvent { time: ms(400), kind: "move".into(), x: 0.7, y: 0.5 },
            CursorEvent { time: ms(600), kind: "up".into(), x: 0.7, y: 0.5 },
        ];
        let keys = [KeyEvent { time: TICKS_PER_SECOND, text: "Cmd+C".into() }];
        let action = effect_with_keys(
            &events,
            &keys,
            &[
                ("cursor_visible", filmcraft_project::ParamValue::Bool(false)),
                ("click_highlight", filmcraft_project::ParamValue::Bool(false)),
                ("zoom_mode", filmcraft_project::ParamValue::Choice(3)),
                ("zoom_action_keys", filmcraft_project::ParamValue::Bool(true)),
                ("zoom_factor", filmcraft_project::ParamValue::Float(2.0)),
                ("zoom_duration", filmcraft_project::ParamValue::Float(0.6)),
            ],
        );
        let differs = |a: &Image, b: &Image| a.px.iter().zip(&b.px).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max) > 0.1;
        let mut click = base.clone();
        crate::effects::apply(&mut click, &action, &cx_at(0.2));
        assert!(differs(&click, &base), "an action click zooms");
        let mut drag = base.clone();
        crate::effects::apply(&mut drag, &action, &cx_at(0.5));
        assert!(differs(&drag, &base), "a drag holds the zoom");
        let mut after = base.clone();
        crate::effects::apply(&mut after, &action, &cx_at(2.5));
        assert_eq!(after.px, base.px, "the action zoom returns after the interaction");
        let mut key_zoom = base.clone();
        crate::effects::apply(&mut key_zoom, &action, &cx_at(1.05));
        assert!(differs(&key_zoom, &base), "a key press zooms when zoom_action_keys is on");
        let mut no_keys = action.clone();
        no_keys.params.get_mut("zoom_action_keys").unwrap().value = filmcraft_project::ParamValue::Bool(false);
        let mut quiet = base.clone();
        crate::effects::apply(&mut quiet, &no_keys, &cx_at(1.05));
        assert_eq!(quiet.px, base.px, "key zoom off ignores the key press");
    }

    #[test]
    fn smoothing_idle_hide_and_manual_zoom_change_the_cursor_picture() {
        let base = picture(160, 90);
        let ms = |n: i64| TICKS_PER_SECOND * n / 1000;
        let events = [
            CursorEvent { time: 0, kind: "move".into(), x: 0.1, y: 0.5 },
            CursorEvent { time: ms(100), kind: "move".into(), x: 0.9, y: 0.5 },
            CursorEvent { time: ms(200), kind: "move".into(), x: 0.1, y: 0.5 },
            CursorEvent { time: ms(300), kind: "move".into(), x: 0.9, y: 0.5 },
            CursorEvent { time: ms(2000), kind: "move".into(), x: 0.2, y: 0.5 },
        ];
        let shown = |params: &[(&str, filmcraft_project::ParamValue)]| effect(&events, params);
        let mut plain = base.clone();
        let mut cursor_only =
            vec![("cursor_visible", filmcraft_project::ParamValue::Bool(true)), ("click_highlight", filmcraft_project::ParamValue::Bool(false))];
        crate::effects::apply(&mut plain, &shown(&cursor_only), &cx_at(0.12));
        cursor_only.push(("cursor_smoothing", filmcraft_project::ParamValue::Float(0.3)));
        let mut smooth = base.clone();
        crate::effects::apply(&mut smooth, &shown(&cursor_only), &cx_at(0.12));
        assert_ne!(smooth.px, plain.px, "smoothing changes the drawn cursor position");
        let mut idle = shown(&[
            ("cursor_visible", filmcraft_project::ParamValue::Bool(true)),
            ("click_highlight", filmcraft_project::ParamValue::Bool(false)),
            ("cursor_idle_hide", filmcraft_project::ParamValue::Float(0.5)),
        ]);
        let mut at_start = base.clone();
        crate::effects::apply(&mut at_start, &idle, &cx_at(0.05));
        assert_ne!(at_start.px, base.px);
        let mut hidden = base.clone();
        crate::effects::apply(&mut hidden, &idle, &cx_at(1.0));
        assert_eq!(hidden.px, base.px, "the cursor hides while idle");
        let mut moved = base.clone();
        crate::effects::apply(&mut moved, &idle, &cx_at(2.0));
        assert_ne!(moved.px, base.px, "a later move shows it again");
        idle.params.get_mut("cursor_idle_hide").unwrap().value = filmcraft_project::ParamValue::Float(0.0);

        let mut manual = shown(&[
            ("cursor_visible", filmcraft_project::ParamValue::Bool(false)),
            ("click_highlight", filmcraft_project::ParamValue::Bool(false)),
            ("zoom_mode", filmcraft_project::ParamValue::Choice(4)),
        ]);
        manual.cursor =
            Some(Box::new(CursorTrack::from_parts(&events, &[], &[ZoomEvent { time: TICKS_PER_SECOND / 2, x: 0.5, y: 0.5, factor: 2.0, duration: 0.6 }])));
        let mut zoom = base.clone();
        crate::effects::apply(&mut zoom, &manual, &cx_at(0.8));
        assert!(zoom.px.iter().zip(&base.px).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max) > 0.1, "manual zoom pulses");
        let mut off = base.clone();
        crate::effects::apply(&mut off, &manual, &cx_at(1.5));
        assert_eq!(off.px, base.px, "manual zoom ends after its duration");
    }

    #[test]
    fn keystroke_callouts_show_the_latest_key_for_its_duration() {
        let keys = [KeyEvent { time: TICKS_PER_SECOND / 2, text: "A".into() }, KeyEvent { time: TICKS_PER_SECOND, text: "Cmd+C".into() }];
        let base = Image::filled(320, 180, [0.0, 0.0, 0.0, 1.0]);
        let shown = effect_with_keys(
            &[],
            &keys,
            &[
                ("cursor_visible", filmcraft_project::ParamValue::Bool(false)),
                ("click_highlight", filmcraft_project::ParamValue::Bool(false)),
                ("keystroke_callouts", filmcraft_project::ParamValue::Bool(true)),
                ("keystroke_duration", filmcraft_project::ParamValue::Float(0.8)),
            ],
        );
        let mut img = base.clone();
        crate::effects::apply(&mut img, &shown, &cx_at(1.1));
        let lit = img.px.as_chunks::<4>().0.iter().filter(|p| p[0] > 0.05).count();
        assert!(lit > 20, "the key callout drew text and its box: {lit} lit pixels");
        let mut later = base.clone();
        crate::effects::apply(&mut later, &shown, &cx_at(2.2));
        assert_eq!(later.px, base.px, "the callout disappears after its duration");
        let mut off = shown.clone();
        off.params.get_mut("keystroke_callouts").unwrap().value = filmcraft_project::ParamValue::Bool(false);
        let mut hidden = base.clone();
        crate::effects::apply(&mut hidden, &off, &cx_at(1.1));
        assert_eq!(hidden.px, base.px, "turning the callout off leaves the picture untouched");

        // Shortcuts-only hides plain typing and keeps a modified shortcut.
        let plain = [KeyEvent { time: TICKS_PER_SECOND / 2, text: "A".into() }];
        let shortcut = [KeyEvent { time: TICKS_PER_SECOND / 2, text: "Cmd+C".into() }];
        let only = |keys: &[KeyEvent], params: &[(&str, filmcraft_project::ParamValue)]| {
            let mut all = vec![
                ("cursor_visible", filmcraft_project::ParamValue::Bool(false)),
                ("click_highlight", filmcraft_project::ParamValue::Bool(false)),
                ("keystroke_callouts", filmcraft_project::ParamValue::Bool(true)),
                ("keystroke_duration", filmcraft_project::ParamValue::Float(1.0)),
                ("keystroke_shortcuts_only", filmcraft_project::ParamValue::Bool(true)),
            ];
            all.extend_from_slice(params);
            effect_with_keys(&[], keys, &all)
        };
        let mut typed = base.clone();
        crate::effects::apply(&mut typed, &only(&plain, &[]), &cx_at(0.7));
        assert_eq!(typed.px, base.px, "plain typing is hidden with shortcuts only");
        let mut shortcut_img = base.clone();
        crate::effects::apply(&mut shortcut_img, &only(&shortcut, &[]), &cx_at(0.7));
        assert_ne!(shortcut_img.px, base.px, "a shortcut stays visible");
        let mut pill = base.clone();
        crate::effects::apply(
            &mut pill,
            &only(
                &shortcut,
                &[("keystroke_style", filmcraft_project::ParamValue::Choice(1)), ("keystroke_position", filmcraft_project::ParamValue::Choice(1))],
            ),
            &cx_at(0.7),
        );
        assert_ne!(pill.px, shortcut_img.px, "pill style and left position change the callout");
        let mut transparent = base.clone();
        crate::effects::apply(&mut transparent, &only(&shortcut, &[("keystroke_opacity", filmcraft_project::ParamValue::Float(0.0))]), &cx_at(0.7));
        assert_eq!(transparent.px, base.px, "zero opacity hides the callout");
    }
}
