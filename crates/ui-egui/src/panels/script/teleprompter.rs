//! Teleprompter view for the Script panel: large script lines, target-paced auto-scroll, a timer
//! against the script's target runtime, and ahead/behind/over-target pacing feedback.

use std::sync::Arc;

use craft::ui::buttons::Button;
use craft::ui::contract::{Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::style::TypeRole;
use egui::Rect;
use filmcraft_project::ScriptDocument;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct TeleprompterState {
    pub(super) elapsed: f64,
    pub(super) playing: bool,
    pub(super) follow: bool,
    pub(super) line: usize,
    pub(super) last_time: Option<f64>,
    pub(super) item: Option<u64>,
    /// Show the prompter lines in a second OS window for another display.
    pub(super) second_display: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Pace {
    OnTarget,
    Ahead(f64),
    Behind(f64),
    Over(f64),
}

#[derive(Clone, Debug)]
struct PrompterLine {
    text: String,
    label: Option<String>,
    start: f64,
    end: f64,
}

fn prompter_lines(doc: &ScriptDocument) -> Vec<PrompterLine> {
    let mut at = 0.0;
    doc.lines
        .iter()
        .filter(|line| !line.text.trim().is_empty())
        .map(|line| {
            let seconds = doc.line_seconds(line);
            let start = at;
            at += seconds;
            PrompterLine { text: line.text.trim().to_owned(), label: line.role.clone().or_else(|| line.scene.clone()), start, end: at }
        })
        .collect()
}

fn sync_state(state: &mut TeleprompterState, item: Option<u64>, count: usize) {
    if state.item != item {
        *state = TeleprompterState { item, follow: true, ..TeleprompterState::default() };
    }
    state.line = if count == 0 { 0 } else { state.line.min(count - 1) };
}

fn advance(state: &mut TeleprompterState, now: f64, lines: &[PrompterLine]) {
    if state.playing
        && let Some(last) = state.last_time
    {
        state.elapsed += (now - last).clamp(0.0, 5.0);
    }
    state.last_time = Some(now);
    if state.follow && !lines.is_empty() {
        let mut current = 0;
        for (index, line) in lines.iter().enumerate() {
            if line.start <= state.elapsed + 1e-9 {
                current = index;
            } else {
                break;
            }
        }
        state.line = current;
    }
}

fn pace_of(state: &TeleprompterState, lines: &[PrompterLine], total: f64) -> Pace {
    if total <= 0.0 || lines.is_empty() {
        return Pace::OnTarget;
    }
    if state.follow {
        return if state.elapsed > total + 0.05 { Pace::Over(state.elapsed - total) } else { Pace::OnTarget };
    }
    let target_start = lines.get(state.line).map_or(total, |line| line.start);
    let gap = state.elapsed - target_start;
    if gap > 0.05 {
        Pace::Behind(gap)
    } else if gap < -0.05 {
        Pace::Ahead(-gap)
    } else {
        Pace::OnTarget
    }
}

fn pace_label(pace: &Pace) -> String {
    match pace {
        Pace::OnTarget => tl!("On target").to_string(),
        Pace::Ahead(seconds) => tlf!("Ahead of target by {seconds} s", seconds = format!("{seconds:.1}")),
        Pace::Behind(seconds) => tlf!("Behind target by {seconds} s", seconds = format!("{seconds:.1}")),
        Pace::Over(seconds) => tlf!("Over target by {seconds} s", seconds = format!("{seconds:.1}")),
    }
}

fn pace_name(pace: &Pace) -> &'static str {
    match pace {
        Pace::OnTarget => "onTarget",
        Pace::Ahead(_) => "ahead",
        Pace::Behind(_) => "behind",
        Pace::Over(_) => "overTarget",
    }
}

fn pace_gap(pace: &Pace) -> f64 {
    match pace {
        Pace::OnTarget => 0.0,
        Pace::Ahead(seconds) | Pace::Behind(seconds) | Pace::Over(seconds) => *seconds,
    }
}

fn reset(state: &mut TeleprompterState) {
    state.elapsed = 0.0;
    state.playing = false;
    state.follow = true;
    state.line = 0;
    state.last_time = None;
}

fn line_label(entry: &PrompterLine, current: bool) -> String {
    match (&entry.label, current) {
        (Some(role), true) => format!("▶ {role} · {}", entry.text),
        (Some(role), false) => format!("   {role} · {}", entry.text),
        (None, true) => format!("▶ {}", entry.text),
        (None, false) => format!("   {}", entry.text),
    }
}

fn egui_color(c: craft::theme::Rgba) -> egui::Color32 {
    let [r, g, b, a] = c.0;
    egui::Color32::from_rgba_unmultiplied(r, g, b, a)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SecondDisplay {
    Open,
    Closed,
    Unavailable,
}

/// The second-display window: the same script lines in large type, the current line highlighted
/// and kept in view, with the same clock and pacing alert. Display only; the main window keeps
/// the controls and the shared timer drives both.
fn second_window(ctx: &egui::Context, lines: &[PrompterLine], line: usize, elapsed: f64, total: f64, pace: &Pace) -> SecondDisplay {
    let mut closed = false;
    let viewport = egui::ViewportId::from_hash_of("filmcraft-teleprompter-second-display");
    let builder = crate::os_window::builder().with_title(tl!("Teleprompter")).with_inner_size([1280.0, 720.0]).with_min_inner_size([480.0, 320.0]);
    let shown = ctx.try_show_viewport_immediate(viewport, builder, |ui, _| {
        if ui.input(|i| i.viewport().close_requested()) {
            closed = true;
        }
        let env = craft::ui::runtime::env::Env::of(ui);
        let tokens = env.tokens.tokens();
        let (bg, fg, muted, accent) = (
            egui_color(tokens.color.surface.canvas),
            egui_color(tokens.color.text.normal),
            egui_color(tokens.color.text.muted),
            egui_color(tokens.color.accent.solid),
        );
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(bg)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(tlf!("Elapsed {elapsed} s of {target} s", elapsed = format!("{elapsed:.1}"), target = format!("{total:.1}")))
                        .size(20.0)
                        .color(muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(pace_label(pace)).size(20.0).color(fg));
                });
            });
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for (index, entry) in lines.iter().enumerate() {
                    let current = index == line;
                    let label = line_label(entry, current);
                    let response = ui.label(egui::RichText::new(label).size(if current { 48.0 } else { 30.0 }).color(if current { accent } else { muted }));
                    if current {
                        ui.scroll_to_rect(response.rect, Some(egui::Align::Center));
                    }
                    ui.add_space(10.0);
                }
            });
        });
    });
    if shown.is_none() {
        SecondDisplay::Unavailable
    } else if closed {
        SecondDisplay::Closed
    } else {
        SecondDisplay::Open
    }
}

pub(super) fn open(app: &mut FilmcraftApp) {
    let was_open = app.ui.script.teleprompter;
    if !was_open {
        reset(&mut app.ui.script.prompter);
    }
    app.ui.script.teleprompter = true;
    app.show_panel(PanelKind::Script);
}

pub(super) fn close(app: &mut FilmcraftApp) {
    app.ui.script.teleprompter = false;
    app.ui.script.prompter.playing = false;
    app.ui.script.prompter.last_time = None;
    app.ui.script.prompter.second_display = false;
    if app.ui.keys.maximized == Some(PanelKind::Script) {
        app.ui.keys.maximized = None;
    }
}

fn toggle_fullscreen(app: &mut FilmcraftApp) {
    let _ = crate::panels::keyboard::toggle_maximize(app, PanelKind::Script);
}

/// Control `script.teleprompter`: open/close, play/pause, reset, step lines, follow target and
/// fullscreen. Without parameters it only reports the current state.
pub(super) fn command(app: &mut FilmcraftApp, p: &Value) -> Result<Value, String> {
    if let Some(open) = p.get("open").and_then(Value::as_bool) {
        if open {
            self::open(app);
        } else {
            close(app);
        }
    }
    if p.get("reset").and_then(Value::as_bool) == Some(true) {
        reset(&mut app.ui.script.prompter);
    }
    if let Some(play) = p.get("play").and_then(Value::as_bool) {
        if play && !app.ui.script.teleprompter {
            self::open(app);
        }
        let total = super::document(app).as_ref().map_or(0.0, |doc| prompter_lines(doc).last().map_or(0.0, |line| line.end));
        let state = &mut app.ui.script.prompter;
        if play && !state.playing && state.follow && state.elapsed >= total && total > 0.0 {
            reset(state);
        }
        state.playing = play;
        state.last_time = None;
    }
    if p.get("next").and_then(Value::as_bool) == Some(true) {
        let count = super::document(app).as_ref().map(|doc| prompter_lines(doc).len()).unwrap_or(0);
        let state = &mut app.ui.script.prompter;
        if count > 0 && state.line + 1 < count {
            state.line += 1;
            state.follow = false;
        }
    }
    if p.get("prev").and_then(Value::as_bool) == Some(true) {
        let state = &mut app.ui.script.prompter;
        if state.line > 0 {
            state.line -= 1;
            state.follow = false;
        }
    }
    if p.get("follow").and_then(Value::as_bool) == Some(true) {
        let lines = super::document(app).as_ref().map(|doc| prompter_lines(doc)).unwrap_or_default();
        let state = &mut app.ui.script.prompter;
        state.follow = true;
        if !lines.is_empty() {
            let mut current = 0;
            for (index, line) in lines.iter().enumerate() {
                if line.start <= state.elapsed + 1e-9 {
                    current = index;
                } else {
                    break;
                }
            }
            state.line = current;
        }
    }
    if p.get("fullscreen").and_then(Value::as_bool) == Some(true) {
        toggle_fullscreen(app);
    }
    if let Some(second) = p.get("secondDisplay").and_then(Value::as_bool) {
        if second && !app.ui.script.teleprompter {
            self::open(app);
        }
        app.ui.script.prompter.second_display = second;
    }

    let doc = super::document(app);
    let lines = doc.as_ref().map(|doc| prompter_lines(doc)).unwrap_or_default();
    let total = lines.last().map_or(0.0, |line| line.end);
    let state = &app.ui.script.prompter;
    let pace = pace_of(state, &lines, total);
    Ok(json!({
        "open": app.ui.script.teleprompter,
        "playing": state.playing,
        "elapsedSeconds": state.elapsed,
        "totalSeconds": total,
        "line": state.line,
        "lines": lines.len(),
        "followTarget": state.follow,
        "fullscreen": app.ui.keys.maximized == Some(PanelKind::Script),
        "secondDisplay": state.second_display,
        "pace": pace_name(&pace),
        "gapSeconds": pace_gap(&pace),
    }))
}

/// Draw the teleprompter in the Script panel: controls, timer, pacing alert and script lines with
/// the current line highlighted and scrolled into view.
pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, doc: &Arc<ScriptDocument>, rect: Rect) {
    let ctx = ui.ctx().clone();
    let now = ui.input(|input| input.time);
    let item = app.ui.script.item;
    let lines = prompter_lines(doc);
    let total = lines.last().map_or(0.0, |line| line.end);
    sync_state(&mut app.ui.script.prompter, item, lines.len());
    advance(&mut app.ui.script.prompter, now, &lines);
    if app.ui.script.prompter.playing {
        ui.ctx().request_repaint();
    }
    let state = &app.ui.script.prompter;
    let pace = pace_of(state, &lines, total);
    let (elapsed, playing, follow, line, fullscreen, second_display) =
        (state.elapsed, state.playing, state.follow, state.line, app.ui.keys.maximized == Some(PanelKind::Script), state.second_display);
    let mut body = crate::panels::padded_body(ui, rect);
    Stack::new().fill().show(&mut body, |ui, _| {
        Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
            Text::new(tl!("Teleprompter")).role(TypeRole::Heading).automation_key("script.teleprompter.title").show(ui);
            Text::new(tlf!("Elapsed {elapsed} s of {target} s", elapsed = format!("{elapsed:.1}"), target = format!("{total:.1}")))
                .role(TypeRole::BodyStrong)
                .automation_key("script.teleprompter.clock")
                .show(ui);
        });
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            if Button::new(if playing { tl!("Pause") } else { tl!("Start") })
                .variant(if playing { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .automation_key("script.teleprompter.play")
                .show(ui)
                .clicked()
            {
                let state = &mut app.ui.script.prompter;
                if !playing && follow && elapsed >= total && total > 0.0 {
                    reset(state);
                }
                state.playing = !playing;
                state.last_time = None;
            }
            if Button::new(tl!("Reset")).variant(craft::theme::Variant::GHOST).automation_key("script.teleprompter.reset").show(ui).clicked() {
                reset(&mut app.ui.script.prompter);
            }
            if Button::new(tl!("Previous line"))
                .variant(craft::theme::Variant::GHOST)
                .enabled(line > 0 && !lines.is_empty())
                .automation_key("script.teleprompter.prev")
                .show(ui)
                .clicked()
            {
                let state = &mut app.ui.script.prompter;
                if state.line > 0 {
                    state.line -= 1;
                    state.follow = false;
                }
            }
            if Button::new(tl!("Next line"))
                .variant(craft::theme::Variant::GHOST)
                .enabled(line + 1 < lines.len())
                .automation_key("script.teleprompter.next")
                .show(ui)
                .clicked()
            {
                let state = &mut app.ui.script.prompter;
                if state.line + 1 < lines.len() {
                    state.line += 1;
                    state.follow = false;
                }
            }
            if Button::new(tl!("Follow target"))
                .variant(craft::theme::Variant::GHOST)
                .enabled(!follow && !lines.is_empty())
                .automation_key("script.teleprompter.follow")
                .show(ui)
                .clicked()
            {
                app.ui.script.prompter.follow = true;
            }
            if Button::new(if fullscreen { tl!("Restore") } else { tl!("Fullscreen") })
                .variant(craft::theme::Variant::GHOST)
                .automation_key("script.teleprompter.fullscreen")
                .show(ui)
                .clicked()
            {
                toggle_fullscreen(app);
            }
            if Button::new(tl!("Second display"))
                .variant(if second_display { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
                .automation_key("script.teleprompter.secondDisplay")
                .show(ui)
                .clicked()
            {
                app.ui.script.prompter.second_display = !second_display;
            }
            if Button::new(tl!("Close teleprompter")).variant(craft::theme::Variant::GHOST).automation_key("script.teleprompter.close").show(ui).clicked() {
                close(app);
            }
        });
        Text::new(pace_label(&pace)).role(TypeRole::BodyStrong).automation_key("script.teleprompter.gap").show(ui);
        if lines.is_empty() {
            Text::new(tl!("Add script lines or target durations to start the teleprompter"))
                .shade(Shade::Muted)
                .automation_key("script.teleprompter.empty")
                .show(ui);
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (index, entry) in lines.iter().enumerate() {
                let current = index == line;
                let label = line_label(entry, current);
                let out = Text::new(label)
                    .role(if current { TypeRole::Heading } else { TypeRole::BodyLarge })
                    .shade(if current { Shade::Normal } else { Shade::Muted })
                    .automation_key(format!("script.teleprompter.line.{index}"))
                    .show(ui);
                if current {
                    ui.scroll_to_rect(out.rect, Some(egui::Align::Center));
                }
            }
        });
    });
    if app.ui.script.prompter.second_display {
        match second_window(&ctx, &lines, line, elapsed, total, &pace) {
            SecondDisplay::Open => {}
            SecondDisplay::Closed => app.ui.script.prompter.second_display = false,
            SecondDisplay::Unavailable => {
                app.ui.script.prompter.second_display = false;
                app.ui.status = tl!("Second display is not available").to_string();
            }
        }
    }
}
