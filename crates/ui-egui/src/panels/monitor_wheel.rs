//! The mouse wheel over a monitor's time controls (#6531): over the time ruler and the timecode it steps the playhead,
//! over the zoom bar it zooms the strip.

use craft::timeline::TimeView;
use egui::{Event, MouseWheelUnit, Rect};
use filmcraft_time::Tick;

use super::monitor::Which;
use super::{monitor_time, monitor_view};
use crate::FilmcraftApp;

/// What one notch of the wheel over the zoom bar zooms by, as one with Alt held does over the ruler.
const ZOOM_PER_NOTCH: f64 = 1.4;

/// A part of a monitor that takes the wheel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Zone {
    Ruler,
    Timecode,
    ZoomBar,
}

/// Where a zone stood when it was last drawn.
#[derive(Clone, Copy, Debug)]
struct Region {
    which: Which,
    zone: Zone,
    rect: Rect,
    viewport: egui::ViewportId,
    layer: egui::LayerId,
    frame: u64,
}

/// Wheel turns a monitor has not acted on, in notches; positive away from the user.
#[derive(Clone, Copy, Debug, Default)]
struct Turned {
    frames: f64,
    many: f64,
    zoom: f64,
}

/// Claims the wheel over the monitors' zones before the framework routes it to the strip, which would zoom or scroll.
/// `framework` registers it ahead of the framework's own plugin, which reads the same events.
#[derive(Default)]
pub(crate) struct MonitorWheel {
    regions: Vec<Region>,
    pointer: Option<egui::Pos2>,
    turned: [Turned; 2],
}

impl egui::Plugin for MonitorWheel {
    fn debug_name(&self) -> &'static str {
        "filmcraft.monitor.wheel"
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx();
        let (viewport, frame) = (ctx.viewport_id(), ctx.cumulative_frame_nr());
        // A monitor that closed leaves its regions behind: only those of the last frame count.
        self.regions.retain(|r| r.viewport != viewport || r.frame + 1 >= frame);
        if !self.regions.iter().any(|r| r.viewport == viewport)
            || !ctx.input(|i| i.focused && i.raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })))
        {
            return;
        }
        let mut pointer = self.pointer.or_else(|| ctx.pointer_hover_pos());
        let mut events = ctx.input_mut(|i| std::mem::take(&mut i.raw.events));
        events.retain(|event| {
            let (unit, delta, modifiers) = match event {
                Event::PointerMoved(p) => {
                    pointer = Some(*p);
                    return true;
                }
                Event::PointerGone => {
                    pointer = None;
                    return true;
                }
                Event::MouseWheel { unit, delta, modifiers, .. } => (*unit, *delta, *modifiers),
                _ => return true,
            };
            let shift = modifiers.shift_only();
            if !shift && modifiers.any() {
                return true; // Alt and Cmd/Ctrl keep what they do over the strip
            }
            let Some(p) = pointer else { return true };
            let Some(region) = self.regions.iter().find(|r| r.viewport == viewport && r.rect.contains(p)) else { return true };
            if ctx.layer_id_at(p) != Some(region.layer) || (shift && region.zone == Zone::ZoomBar) {
                return true;
            }
            // Some devices deliver Shift + a vertical wheel as a horizontal delta.
            let amount = if shift && delta.y == 0.0 { delta.x } else { delta.y };
            let notches = match unit {
                MouseWheelUnit::Point => amount / 40.0,
                MouseWheelUnit::Line => amount,
                MouseWheelUnit::Page => amount * 5.0,
            };
            if !notches.is_finite() || notches == 0.0 {
                return true;
            }
            let turned = &mut self.turned[region.which as usize];
            let total = match region.zone {
                Zone::ZoomBar => &mut turned.zoom,
                _ if shift => &mut turned.many,
                _ => &mut turned.frames,
            };
            *total += f64::from(notches);
            false
        });
        ctx.input_mut(|i| i.raw.events = events);
    }
}

/// Takes the wheel over `rect` for `zone` of `which`, from the next frame on.
pub(super) fn claim(app: &FilmcraftApp, ui: &egui::Ui, which: Which, zone: Zone, rect: Rect) {
    if app.control_input_only {
        return;
    }
    let ctx = ui.ctx();
    let (rect, viewport, layer, frame) = (rect.intersect(ui.clip_rect()), ctx.viewport_id(), ui.layer_id(), ctx.cumulative_frame_nr());
    let pointer = ctx.pointer_hover_pos();
    let plugin = ctx.plugin_or_default::<MonitorWheel>();
    let mut wheel = plugin.lock();
    wheel.pointer = pointer;
    wheel.regions.retain(|r| (r.which, r.zone) != (which, zone));
    wheel.regions.push(Region { which, zone, rect, viewport, layer, frame });
}

/// Steps the playhead of `which` by the wheel turned over its ruler or timecode: a frame a notch, or with Shift the
/// frames Step Forward Many takes. Toward the user is forward, as the wheel scrolls time in the Timeline.
pub(super) fn step(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which) {
    let (one, many) = {
        let plugin = ctx.plugin_or_default::<MonitorWheel>();
        let mut wheel = plugin.lock();
        let turned = &mut wheel.turned[which as usize];
        // A trackpad turns parts of a notch: what is short of a frame waits for the rest.
        (take_whole(&mut turned.frames), take_whole(&mut turned.many))
    };
    let frames = -(one.saturating_add(many.saturating_mul(app.session.prefs.playback.step_many_frames as i64)));
    if frames == 0 {
        return;
    }
    let (rate, time) = if which == Which::Source {
        let Some(view) = app.session.state.source_item.and_then(|item| filmcraft_engine::clip_ops::source_view(&app.session, item)) else { return };
        (view.rate, app.session.state.source_playhead)
    } else {
        if app.session.active_sequence().is_none() {
            return;
        }
        (app.session.sequence_rate(), app.session.playhead())
    };
    if rate.frame_duration() == Tick::ZERO {
        return;
    }
    monitor_time::seek(app, which, rate.tick_of(rate.frame_at(time).saturating_add(frames).max(0)));
    ctx.request_repaint();
}

/// Zooms the strip of `which`, `width` points wide from `origin` to `end`, by the wheel turned over its zoom bar: about
/// the playhead, or about the middle while the playhead is out of view.
pub(super) fn zoom(app: &mut FilmcraftApp, ctx: &egui::Context, which: Which, strip: &monitor_time::StripCtx, width: f32) {
    let notches = std::mem::take(&mut ctx.plugin_or_default::<MonitorWheel>().lock().turned[which as usize].zoom);
    let span = (strip.end - strip.origin).seconds();
    if notches == 0.0 || span <= 0.0 {
        return;
    }
    let playhead = (strip.time - strip.origin).seconds() / span;
    let least = f64::from(width) / (TimeView::MAX_ZOOM * span);
    let view = monitor_view::view_mut(app, which);
    view.time_zoom = zoomed(view.time_zoom, ZOOM_PER_NOTCH.powf(notches.clamp(-20.0, 20.0)), playhead, least);
    ctx.request_repaint();
}

/// The shares of the strip `shown` (all of it when `None`) shows once zoomed by `factor` about `playhead`.
fn zoomed(shown: Option<[f64; 2]>, factor: f64, playhead: f64, least: f64) -> Option<[f64; 2]> {
    let [a, b] = shown.filter(|[a, b]| *a >= 0.0 && *b <= 1.0 && a < b).unwrap_or([0.0, 1.0]);
    let width = ((b - a) / factor).max(least);
    if width >= 1.0 {
        return None;
    }
    let about = if (a..=b).contains(&playhead) { playhead } else { (a + b) / 2.0 };
    let start = (about - (about - a) * width / (b - a)).clamp(0.0, 1.0 - width);
    Some([start, start + width])
}

/// The whole notches of `turned`, which keeps the rest.
fn take_whole(turned: &mut f64) -> i64 {
    let whole = turned.trunc();
    *turned -= whole;
    whole as i64
}
