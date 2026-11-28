//! Hosts the two pictures and controls for the selected trim edit points.

use craft::timeline::TrimKind as MonitorKind;
use craft::timeline::ui::{DragEvent, TrimButton, TrimMonitor, TrimPicture, TrimSide};
use egui::{Rect, TextureId, Vec2, vec2};
use filmcraft_project::ItemKind;
use filmcraft_time::{Tick, TimeDisplay, format_time};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};

/// True when J/K/L/Space should drive trim mode instead of normal playback.
pub fn trim_mode(app: &FilmcraftApp) -> bool {
    !app.session.state.edit_points.is_empty() && app.ui.focused != crate::dock::PanelKind::Source
}

/// Advance dynamic trimming / loop playback to a monotonic host time.
pub fn advance_at(app: &mut FilmcraftApp, clock: f64) {
    if !app.session.trim_play.active() {
        return;
    }
    if let Err(e) = app.session.execute("trim.tick", json!({"clock": clock})) {
        app.ui.status = e.to_string();
    }
}

/// Route a transport command in trim mode (J/K/L/Space/Shift+K). `None` = not handled.
pub fn route_transport(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str) -> Option<Result<Value, String>> {
    let _ = ctx;
    let clock = app.now();
    let trimming = trim_mode(app);
    if std::thread::current().name().is_some_and(|n| n == "scripted::trim_monitor_buttons_and_dynamic_jkl_trimming") {
        eprintln!("DIAG trim_monitor_buttons_and_dynamic_jkl_trimming: transport {id} trimming {trimming} around {}", app.session.trim_play.around.is_some());
    }
    let (cmd, params) = match id {
        "playback.forward" if trimming => ("trim.shuttle", json!({"direction": "forward", "clock": clock})),
        "playback.reverse" if trimming => ("trim.shuttle", json!({"direction": "reverse", "clock": clock})),
        "playback.slowForward" if trimming => ("trim.shuttle", json!({"direction": "forward", "slow": true, "clock": clock})),
        "playback.slowReverse" if trimming => ("trim.shuttle", json!({"direction": "reverse", "slow": true, "clock": clock})),
        "playback.stop" if app.session.trim_play.active() => ("trim.shuttleStop", json!({"clock": clock})),
        "playback.toggle" if trimming || app.session.trim_play.around.is_some() => ("trim.playAround", json!({"clock": clock, "toggle": true})),
        "playback.playAround" => ("trim.playAround", json!({"clock": clock, "loop": false})),
        _ => return None,
    };
    app.stop();
    Some(app.session.execute(cmd, params).map_err(|e| e.to_string()))
}

const VIEW_OUTGOING: u32 = 1;
const VIEW_INCOMING: u32 = 2;

/// Request one side in its own frame-server view; a nearby frame stands in while decoding.
pub(crate) fn picture(app: &mut FilmcraftApp, ctx: &egui::Context, display_size: Vec2, side: &Value, tex_name: &str, view: u32) -> Option<(TextureId, Vec2)> {
    let item = filmcraft_project::ItemId(side["item"].as_u64().unwrap_or(0));
    let pi = app.session.project.item(item)?;
    let size = match &pi.kind {
        ItemKind::Media(m) => m.info.video.as_ref().map(|v| (v.width, v.height)).unwrap_or((0, 0)),
        ItemKind::Sequence(s) => (s.settings.width, s.settings.height),
        _ => (1920, 1080),
    };
    if size.0 == 0 || size.1 == 0 || !side["video"].as_bool().unwrap_or(false) {
        return None;
    }
    let rate = pi.frame_rate();
    let frame = rate.frame_at(Tick(side["mediaTime"].as_i64().unwrap_or(0)));
    let want = (display_size.x * ctx.pixels_per_point() / size.0 as f32).clamp(1.0 / 32.0, 1.0);
    let buckets = [1.0 / 32.0, 1.0 / 16.0, 1.0 / 8.0, 0.1875, 0.25, 0.375, 0.5, 0.75, 1.0];
    let scale = buckets.iter().copied().find(|b| *b >= want - 1e-4).unwrap_or(1.0).min(app.ui.program.res.scale());
    let size_key = (scale * 1000.0) as u32;
    let rev = app.item_revision(item);
    let key = FrameKey { target: Target::Item(item), frame, size: size_key, revision: rev, draft: false };
    let project = app.session.project.clone();
    app.frames.request_in_view(key, rate.tick_of(frame), scale, &project, view);
    let tex = if let Some(img) = app.frames.get(&key) {
        Some(app.texture_for(ctx, tex_name, key, &img))
    } else if let Some(img) = app.frames.nearest(Target::Item(item), frame, size_key, rev, 48) {
        Some(app.texture_for(ctx, tex_name, FrameKey { frame: frame - 1, ..key }, &img))
    } else {
        app.texture_existing(tex_name).map(|(id, _)| id)
    };
    tex.map(|texture| (texture, vec2(size.0 as f32, size.1 as f32)))
}

pub(crate) fn shift_text(frames: i64) -> String {
    if frames > 0 { format!("+{frames}") } else { frames.to_string() }
}

/// Show the trim monitor in the Program monitor's rectangle.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let info = filmcraft_engine::trim::monitor_info(&app.session);
    let Some(seq) = app.session.active_sequence() else { return };
    let (rate, df) = (seq.settings.frame_rate, seq.settings.drop_frame);
    let tc = |side: &Value| side["time"].as_i64().map(|x| format_time(Tick(x), rate, df, TimeDisplay::Timecode, 48000)).unwrap_or_else(|| "--:--:--:--".into());
    let counters = (
        tc(&info["outgoing"]).into(),
        shift_text(info["outShift"].as_i64().unwrap_or(0)).into(),
        shift_text(info["inShift"].as_i64().unwrap_or(0)).into(),
        tc(&info["incoming"]).into(),
    );
    let make = |side: &Value, outgoing: bool| {
        let name = side["name"].as_str().map(|n| format!("{} ({})", n, side["track"].as_str().unwrap_or(""))).unwrap_or_else(|| tl!("(gap)").into());
        let header = if outgoing { tlf!("Out: {name}", name) } else { tlf!("In: {name}", name) };
        let mut pic = TrimPicture::new(None, header);
        if side.is_null() {
            pic = pic.placeholder(tl!("(gap)"));
        } else if !side["video"].as_bool().unwrap_or(false) {
            pic = pic.placeholder(format!("♪  {}", side["name"].as_str().unwrap_or("")));
        }
        pic
    };
    let outgoing = make(&info["outgoing"], true);
    let incoming = make(&info["incoming"], false);
    let kind = match info["kind"].as_str() {
        Some("ripple") => MonitorKind::Ripple,
        Some("roll") => MonitorKind::Roll,
        _ => MonitorKind::Trim,
    };
    // PLAN: monitor_info emits only out/in for edge, including roll; kind identifies a roll.
    let side = if kind == MonitorKind::Roll {
        TrimSide::Both
    } else {
        match info["edge"].as_str() {
            Some("out") => TrimSide::Outgoing,
            Some("roll") => TrimSide::Both,
            _ => TrimSide::Incoming,
        }
    };
    let dynamic = info["dynamic"].as_object().map(|d| {
        let sp = d.get("speed").and_then(Value::as_f64).unwrap_or(0.0);
        if sp == 0.0 {
            "TRIM ■".to_string()
        } else if sp > 0.0 {
            format!("TRIM ▶ {sp}×")
        } else {
            format!("TRIM ◀ {}×", -sp)
        }
    });
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("trim-monitor"));
    let mut monitor = TrimMonitor::new(tl!("Trim Monitor"), outgoing, incoming, side, kind)
        .counters(counters)
        .step(info["largeTrimOffset"].as_i64().unwrap_or(5))
        .playing_around(app.session.trim_play.around.is_some())
        .automation_key("trimMonitor");
    if let Some(dynamic) = dynamic {
        monitor = monitor.dynamic(dynamic.into());
    }
    let ctx = ui.ctx().clone();
    let out = monitor
        .frame_provider(|index, size| match index {
            0 => picture(app, &ctx, size, &info["outgoing"], "trim-outgoing", VIEW_OUTGOING),
            1 => picture(app, &ctx, size, &info["incoming"], "trim-incoming", VIEW_INCOMING),
            _ => None,
        })
        .show(&mut child);
    if let Some((side, DragEvent::Commit(n))) = out.shift {
        if n != 0 {
            let which = match side {
                TrimSide::Outgoing => "out",
                TrimSide::Incoming => "in",
                _ => "roll",
            };
            drag_trim(app, which, n);
        }
    }
    if let Some(button) = out.button {
        // A click on a trim button leaves the transport keys (Space, J, K, L) with the Program monitor, as production's
        // buttons did: the clicked button does not keep keyboard focus, or Space would press it again.
        ui.memory_mut(|m| {
            if let Some(focused) = m.focused() {
                m.surrender_focus(focused);
            }
        });
        let cmd = match button {
            TrimButton::PlayAround => Some(("trim.playAround", json!({"clock": app.now(), "toggle": true}))),
            TrimButton::Back(n) if n == 1 => Some(("trim.backward", json!({}))),
            TrimButton::Back(_) => Some(("trim.backwardMany", json!({}))),
            TrimButton::Forward(n) if n == 1 => Some(("trim.forward", json!({}))),
            TrimButton::Forward(_) => Some(("trim.forwardMany", json!({}))),
            TrimButton::DefaultTransitions => Some(("trim.applyDefaultTransition", json!({}))),
            TrimButton::Exit => Some(("trim.clear", json!({}))),
            _ => None,
        };
        if let Some((cmd, params)) = cmd {
            if let Err(e) = app.session.execute(cmd, params) {
                app.ui.status = e.to_string();
            }
        }
    }
}

fn drag_trim(app: &mut FilmcraftApp, which: &str, frames: i64) {
    use filmcraft_engine::trim::{TrimKind, sides};
    let Some(seq) = app.session.active_sequence() else { return };
    let Some(ep) = app.session.state.edit_points.first().copied() else { return };
    let (out_c, in_c) = sides(seq, &ep);
    let target = match which {
        "out" => out_c.map(|c| (c, "out", if ep.kind == TrimKind::Roll { TrimKind::Ripple } else { ep.kind })),
        "in" => in_c.map(|c| (c, "in", if ep.kind == TrimKind::Roll { TrimKind::Ripple } else { ep.kind })),
        _ => out_c.or(in_c).map(|c| (c, if out_c.is_some() { "out" } else { "in" }, TrimKind::Roll)),
    };
    let Some((clip, edge, kind)) = target else { return };
    let multi = app.session.state.edit_points.len() > 1;
    if !multi && (clip != ep.clip || (edge == "out") != ep.out || kind != ep.kind) {
        let kind = serde_json::to_value(kind).unwrap_or(json!("trim"));
        let _ = app.session.execute("trim.selectEditPoint", json!({"clip": clip.0, "edge": edge, "kind": kind}));
    }
    if let Err(e) = app.session.execute("trim.nudge", json!({"frames": frames})) {
        app.ui.status = e.to_string();
    }
}
