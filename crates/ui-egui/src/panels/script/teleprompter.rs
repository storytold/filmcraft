//! Teleprompter view for the Script panel: large script lines, target-paced auto-scroll, a timer
//! against the script's target runtime, and ahead/behind/over-target pacing feedback.

use std::sync::Arc;

use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::pickers::Select;
use craft::ui::style::TypeRole;
use egui::Rect;
use filmcraft_project::ScriptDocument;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::PanelKind;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct PrompterPause {
    pub(super) start: f64,
    pub(super) end: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct TeleprompterState {
    pub(super) elapsed: f64,
    pub(super) speech_elapsed: f64,
    pub(super) pause_start: Option<f64>,
    pub(super) pauses: Vec<PrompterPause>,
    pub(super) playing: bool,
    pub(super) follow: bool,
    pub(super) line: usize,
    pub(super) last_time: Option<f64>,
    pub(super) item: Option<u64>,
    /// Show the prompter lines in a second OS window for another display.
    pub(super) second_display: bool,
    /// The display options row is open.
    pub(super) options_open: bool,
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
    let dt = if state.playing
        && let Some(last) = state.last_time
    {
        (now - last).clamp(0.0, 5.0)
    } else {
        0.0
    };
    if dt > 0.0 {
        state.elapsed += dt;
        if state.pause_start.is_none() {
            state.speech_elapsed += dt;
        }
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
    state.speech_elapsed = 0.0;
    state.pause_start = None;
    state.pauses.clear();
    state.playing = false;
    state.follow = true;
    state.line = 0;
    state.last_time = None;
}

fn set_speech_pause(state: &mut TeleprompterState, paused: bool) {
    match (paused, state.pause_start) {
        (true, None) => {
            state.pause_start = Some(state.elapsed);
            state.pauses.push(PrompterPause { start: state.elapsed, end: None });
        }
        (false, Some(_)) => {
            if let Some(pause) = state.pauses.iter_mut().rev().find(|pause| pause.end.is_none()) {
                pause.end = Some(state.elapsed);
            }
            state.pause_start = None;
        }
        _ => {}
    }
}

fn role_starts(lines: &[PrompterLine]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut current: Option<&str> = None;
    for (index, entry) in lines.iter().enumerate() {
        let label = entry.label.as_deref();
        if index == 0 {
            starts.push(0);
            current = label;
        } else if label.is_some() && label != current {
            starts.push(index);
            current = label;
        }
    }
    starts
}

fn role_jump(lines: &[PrompterLine], line: usize, forward: bool) -> Option<usize> {
    let starts = role_starts(lines);
    if starts.is_empty() {
        return None;
    }
    let group = starts.iter().rposition(|start| *start <= line).unwrap_or(0);
    if forward {
        starts.get(group + 1).copied()
    } else if line > starts[group] {
        Some(starts[group])
    } else if group > 0 {
        Some(starts[group - 1])
    } else {
        None
    }
}

fn line_label(entry: &PrompterLine, current: bool, show_roles: bool) -> String {
    let label = entry.label.as_deref().filter(|_| show_roles);
    match (label, current) {
        (Some(role), true) => format!("▶ {role} · {}", entry.text),
        (Some(role), false) => format!("   {role} · {}", entry.text),
        (None, true) => format!("▶ {}", entry.text),
        (None, false) => format!("   {}", entry.text),
    }
}

fn text_size(app: &FilmcraftApp) -> u8 {
    app.ui.script.prompter_text_size.unwrap_or(1).min(2)
}

fn line_spacing(app: &FilmcraftApp) -> u8 {
    app.ui.script.prompter_line_spacing.unwrap_or(1).min(2)
}

fn show_roles(app: &FilmcraftApp) -> bool {
    app.ui.script.prompter_show_roles.unwrap_or(true)
}

fn prompter_role(size: u8, current: bool) -> TypeRole {
    match (size.min(2), current) {
        (0, true) => TypeRole::BodyLarge,
        (0, false) => TypeRole::Body,
        (1, true) => TypeRole::Heading,
        (1, false) => TypeRole::BodyLarge,
        (_, true) => TypeRole::Title,
        (_, false) => TypeRole::Heading,
    }
}

fn prompter_spacing(spacing: u8) -> f32 {
    match spacing.min(2) {
        0 => 2.0,
        1 => 8.0,
        _ => 18.0,
    }
}

fn second_font_size(size: u8, current: bool) -> f32 {
    match (size.min(2), current) {
        (0, true) => 34.0,
        (0, false) => 24.0,
        (1, true) => 48.0,
        (1, false) => 30.0,
        (_, true) => 60.0,
        (_, false) => 38.0,
    }
}

fn second_spacing(spacing: u8) -> f32 {
    match spacing.min(2) {
        0 => 4.0,
        1 => 10.0,
        _ => 22.0,
    }
}

fn size_name(size: u8) -> &'static str {
    match size.min(2) {
        0 => "small",
        1 => "medium",
        _ => "large",
    }
}

fn spacing_name(spacing: u8) -> &'static str {
    match spacing.min(2) {
        0 => "compact",
        1 => "comfortable",
        _ => "wide",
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

struct PrompterDisplay<'a> {
    lines: &'a [PrompterLine],
    line: usize,
    elapsed: f64,
    total: f64,
    speech_elapsed: f64,
    pause_count: usize,
    pace: &'a Pace,
    show_roles: bool,
    size: u8,
    spacing: u8,
}

/// The second-display window: the same script lines in large type, the current line highlighted
/// and kept in view, with the same clock, speech timer and pacing alert. Display only; the main
/// window keeps the controls and the shared timer drives both.
fn second_window(ctx: &egui::Context, display: &PrompterDisplay<'_>) -> SecondDisplay {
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
                    egui::RichText::new(tlf!(
                        "Elapsed {elapsed} s of {target} s",
                        elapsed = format!("{:.1}", display.elapsed),
                        target = format!("{:.1}", display.total)
                    ))
                    .size(20.0)
                    .color(muted),
                );
                ui.label(egui::RichText::new(tlf!("Speech timer {seconds} s", seconds = format!("{:.1}", display.speech_elapsed))).size(20.0).color(muted));
                ui.label(egui::RichText::new(tlf!("Pauses: {count}", count = display.pause_count)).size(20.0).color(muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(pace_label(display.pace)).size(20.0).color(fg));
                });
            });
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for (index, entry) in display.lines.iter().enumerate() {
                    let current = index == display.line;
                    let label = line_label(entry, current, display.show_roles);
                    let response =
                        ui.label(egui::RichText::new(label).size(second_font_size(display.size, current)).color(if current { accent } else { muted }));
                    if current {
                        ui.scroll_to_rect(response.rect, Some(egui::Align::Center));
                    }
                    ui.add_space(second_spacing(display.spacing));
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

fn jump_role(app: &mut FilmcraftApp, forward: bool) {
    let lines = super::document(app).as_ref().map(|doc| prompter_lines(doc)).unwrap_or_default();
    let state = &mut app.ui.script.prompter;
    if let Some(target) = role_jump(&lines, state.line, forward) {
        state.line = target;
        state.follow = false;
    }
}

fn apply_display_options(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    if let Some(value) = p.get("textSize").filter(|value| !value.is_null()) {
        let size = match value.as_str() {
            Some("small") => 0,
            Some("medium") => 1,
            Some("large") => 2,
            _ => return Err("`textSize` must be `small`, `medium` or `large`".into()),
        };
        app.ui.script.prompter_text_size = Some(size);
    }
    if let Some(value) = p.get("lineSpacing").filter(|value| !value.is_null()) {
        let spacing = match value.as_str() {
            Some("compact") => 0,
            Some("comfortable") => 1,
            Some("wide") => 2,
            _ => return Err("`lineSpacing` must be `compact`, `comfortable` or `wide`".into()),
        };
        app.ui.script.prompter_line_spacing = Some(spacing);
    }
    if let Some(show) = p.get("showRoles").filter(|value| !value.is_null()) {
        app.ui.script.prompter_show_roles = Some(show.as_bool().ok_or("`showRoles` must be a boolean")?);
    }
    Ok(())
}

fn pauses_json(state: &TeleprompterState) -> Value {
    Value::Array(
        state
            .pauses
            .iter()
            .enumerate()
            .map(|(index, pause)| {
                json!({
                    "index": index + 1,
                    "startSeconds": pause.start,
                    "endSeconds": pause.end,
                    "durationSeconds": pause.end.map(|end| (end - pause.start).max(0.0)),
                    "open": pause.end.is_none(),
                })
            })
            .collect(),
    )
}

fn state_json(app: &FilmcraftApp, lines: &[PrompterLine], total: f64) -> Value {
    let state = &app.ui.script.prompter;
    let pace = pace_of(state, lines, total);
    let size = text_size(app);
    let spacing = line_spacing(app);
    json!({
        "open": app.ui.script.teleprompter,
        "playing": state.playing,
        "elapsedSeconds": state.elapsed,
        "speechElapsedSeconds": state.speech_elapsed,
        "speechPaused": state.pause_start.is_some(),
        "pauseCount": state.pauses.len(),
        "pauses": pauses_json(state),
        "totalSeconds": total,
        "line": state.line,
        "lines": lines.len(),
        "role": lines.get(state.line).and_then(|line| line.label.clone()),
        "followTarget": state.follow,
        "fullscreen": app.ui.keys.maximized == Some(PanelKind::Script),
        "secondDisplay": state.second_display,
        "pace": pace_name(&pace),
        "gapSeconds": pace_gap(&pace),
        "textSize": size_name(size),
        "lineSpacing": spacing_name(spacing),
        "showRoles": show_roles(app),
    })
}

/// Control `script.teleprompter`: open/close, play/pause, reset, step lines, role navigation,
/// speech timer pauses, follow target, display options and fullscreen. Without parameters it only
/// reports the current state.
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
    if p.get("nextRole").and_then(Value::as_bool) == Some(true) {
        jump_role(app, true);
    }
    if p.get("prevRole").and_then(Value::as_bool) == Some(true) {
        jump_role(app, false);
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
    if let Some(paused) = p.get("speechPause").and_then(Value::as_bool) {
        set_speech_pause(&mut app.ui.script.prompter, paused);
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
    apply_display_options(app, p)?;
    let doc = super::document(app);
    let lines = doc.as_ref().map(|doc| prompter_lines(doc)).unwrap_or_default();
    let total = lines.last().map_or(0.0, |line| line.end);
    Ok(state_json(app, &lines, total))
}

struct PrompterView {
    lines_len: usize,
    line: usize,
    elapsed: f64,
    total: f64,
    speech_elapsed: f64,
    playing: bool,
    follow: bool,
    fullscreen: bool,
    second_display: bool,
    paused: bool,
    options_open: bool,
    pace: Pace,
    prev_role: Option<usize>,
    next_role: Option<usize>,
}

fn transport_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, view: &PrompterView) {
    if Button::new(if view.playing { tl!("Pause") } else { tl!("Start") })
        .variant(if view.playing { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .automation_key("script.teleprompter.play")
        .show(ui)
        .clicked()
    {
        let state = &mut app.ui.script.prompter;
        if !view.playing && view.follow && view.elapsed >= view.total && view.total > 0.0 {
            reset(state);
        }
        state.playing = !view.playing;
        state.last_time = None;
    }
    if Button::new(tl!("Reset")).variant(craft::theme::Variant::GHOST).automation_key("script.teleprompter.reset").show(ui).clicked() {
        reset(&mut app.ui.script.prompter);
    }
    if Button::new(tl!("Previous line"))
        .variant(craft::theme::Variant::GHOST)
        .enabled(view.line > 0 && view.lines_len > 0)
        .automation_key("script.teleprompter.prev")
        .show(ui)
        .clicked()
        && let state = &mut app.ui.script.prompter
        && state.line > 0
    {
        state.line -= 1;
        state.follow = false;
    }
    if Button::new(tl!("Next line"))
        .variant(craft::theme::Variant::GHOST)
        .enabled(view.line + 1 < view.lines_len)
        .automation_key("script.teleprompter.next")
        .show(ui)
        .clicked()
        && let state = &mut app.ui.script.prompter
        && state.line + 1 < view.lines_len
    {
        state.line += 1;
        state.follow = false;
    }
    if Button::new(tl!("Previous role"))
        .variant(craft::theme::Variant::GHOST)
        .enabled(view.prev_role.is_some())
        .automation_key("script.teleprompter.prevRole")
        .show(ui)
        .clicked()
        && let Some(target) = view.prev_role
    {
        let state = &mut app.ui.script.prompter;
        state.line = target;
        state.follow = false;
    }
    if Button::new(tl!("Next role"))
        .variant(craft::theme::Variant::GHOST)
        .enabled(view.next_role.is_some())
        .automation_key("script.teleprompter.nextRole")
        .show(ui)
        .clicked()
        && let Some(target) = view.next_role
    {
        let state = &mut app.ui.script.prompter;
        state.line = target;
        state.follow = false;
    }
    if Button::new(if view.paused { tl!("Resume speech") } else { tl!("Mark pause") })
        .variant(if view.paused { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .enabled(view.playing || view.paused)
        .automation_key("script.teleprompter.pauseSpeech")
        .show(ui)
        .clicked()
    {
        let state = &mut app.ui.script.prompter;
        let paused = state.pause_start.is_some();
        set_speech_pause(state, !paused);
    }
    if Button::new(tl!("Follow target"))
        .variant(craft::theme::Variant::GHOST)
        .enabled(!view.follow && view.lines_len > 0)
        .automation_key("script.teleprompter.follow")
        .show(ui)
        .clicked()
    {
        app.ui.script.prompter.follow = true;
    }
    if Button::new(if view.fullscreen { tl!("Restore") } else { tl!("Fullscreen") })
        .variant(craft::theme::Variant::GHOST)
        .automation_key("script.teleprompter.fullscreen")
        .show(ui)
        .clicked()
    {
        toggle_fullscreen(app);
    }
    if Button::new(tl!("Second display"))
        .variant(if view.second_display { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .automation_key("script.teleprompter.secondDisplay")
        .show(ui)
        .clicked()
    {
        app.ui.script.prompter.second_display = !view.second_display;
    }
    if Button::new(tl!("Display options"))
        .variant(if view.options_open { craft::theme::Variant::PRIMARY } else { craft::theme::Variant::GHOST })
        .automation_key("script.teleprompter.options")
        .show(ui)
        .clicked()
    {
        app.ui.script.prompter.options_open = !view.options_open;
    }
    if Button::new(tl!("Close teleprompter")).variant(craft::theme::Variant::GHOST).automation_key("script.teleprompter.close").show(ui).clicked() {
        close(app);
    }
}

fn display_options(app: &mut FilmcraftApp, ui: &mut egui::Ui, size_idx: u8, spacing_idx: u8, roles_shown: bool) {
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        let size_entries = [
            Entry::new(0u64, tl!("Small").to_string()).full_key("script.teleprompter.size.option.0"),
            Entry::new(1u64, tl!("Medium").to_string()).full_key("script.teleprompter.size.option.1"),
            Entry::new(2u64, tl!("Large").to_string()).full_key("script.teleprompter.size.option.2"),
        ];
        if let Some(picked) =
            Select::new(tl!("Text size"), Bind::given(u64::from(size_idx)), &size_entries).automation_key("script.teleprompter.size").show(ui).value().copied()
            && picked.min(2) as u8 != size_idx
        {
            app.ui.script.prompter_text_size = Some(picked.min(2) as u8);
            ui.ctx().request_repaint();
        }
        let spacing_entries = [
            Entry::new(0u64, tl!("Compact").to_string()).full_key("script.teleprompter.spacing.option.0"),
            Entry::new(1u64, tl!("Comfortable").to_string()).full_key("script.teleprompter.spacing.option.1"),
            Entry::new(2u64, tl!("Wide").to_string()).full_key("script.teleprompter.spacing.option.2"),
        ];
        if let Some(picked) = Select::new(tl!("Line spacing"), Bind::given(u64::from(spacing_idx)), &spacing_entries)
            .automation_key("script.teleprompter.spacing")
            .show(ui)
            .value()
            .copied()
            && picked.min(2) as u8 != spacing_idx
        {
            app.ui.script.prompter_line_spacing = Some(picked.min(2) as u8);
            ui.ctx().request_repaint();
        }
        let mut roles = roles_shown;
        if Checkbox::new(Bind::bound(&mut roles)).label(tl!("Show roles")).automation_key("script.teleprompter.showRoles").show(ui).value().is_some() {
            app.ui.script.prompter_show_roles = Some(roles);
            ui.ctx().request_repaint();
        }
    });
}

fn pause_list(ui: &mut egui::Ui, pauses: &[PrompterPause]) {
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        for (index, pause) in pauses.iter().enumerate() {
            let label = match pause.end {
                Some(end) => tlf!("Pause {index}: {start} s – {end} s", index = index + 1, start = format!("{:.1}", pause.start), end = format!("{:.1}", end)),
                None => tlf!("Pause {index}: {start} s (open)", index = index + 1, start = format!("{:.1}", pause.start)),
            };
            Text::new(label).shade(Shade::Muted).automation_key(format!("script.teleprompter.pause.{index}")).show(ui);
        }
    });
}

/// Draw the teleprompter in the Script panel: controls, timer, speech timer and pauses, pacing
/// alert, display options and script lines with the current line highlighted and scrolled into view.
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
    let pace = pace_of(&app.ui.script.prompter, &lines, total);
    let pauses = app.ui.script.prompter.pauses.clone();
    let speech_elapsed = app.ui.script.prompter.speech_elapsed;
    let state = &app.ui.script.prompter;
    let view = PrompterView {
        lines_len: lines.len(),
        line: state.line,
        elapsed: state.elapsed,
        total,
        speech_elapsed,
        playing: state.playing,
        follow: state.follow,
        fullscreen: app.ui.keys.maximized == Some(PanelKind::Script),
        second_display: state.second_display,
        paused: state.pause_start.is_some(),
        options_open: state.options_open,
        pace,
        prev_role: role_jump(&lines, state.line, false),
        next_role: role_jump(&lines, state.line, true),
    };
    let size_idx = text_size(app);
    let spacing_idx = line_spacing(app);
    let roles_shown = show_roles(app);
    let mut body = crate::panels::padded_body(ui, rect);
    Stack::new().fill().show(&mut body, |ui, _| {
        Row::new().fill_width().align(craft::ui::layout::RowAlign::SpaceBetween).show(ui, |ui, _| {
            Text::new(tl!("Teleprompter")).role(TypeRole::Heading).automation_key("script.teleprompter.title").show(ui);
            Text::new(tlf!("Elapsed {elapsed} s of {target} s", elapsed = format!("{:.1}", view.elapsed), target = format!("{:.1}", view.total)))
                .role(TypeRole::BodyStrong)
                .automation_key("script.teleprompter.clock")
                .show(ui);
        });
        Row::new().fill_width().wrap(true).show(ui, |ui, _| {
            Text::new(tlf!("Speech timer {seconds} s", seconds = format!("{:.1}", view.speech_elapsed)))
                .role(TypeRole::BodyStrong)
                .automation_key("script.teleprompter.speechClock")
                .show(ui);
            Text::new(tlf!("Pauses: {count}", count = pauses.len())).shade(Shade::Muted).automation_key("script.teleprompter.pauseCount").show(ui);
        });
        Row::new().fill_width().wrap(true).show(ui, |ui, _| transport_controls(app, ui, &view));
        if view.options_open {
            display_options(app, ui, size_idx, spacing_idx, roles_shown);
        }
        Text::new(pace_label(&view.pace)).role(TypeRole::BodyStrong).automation_key("script.teleprompter.gap").show(ui);
        if !pauses.is_empty() {
            pause_list(ui, &pauses);
        }
        if lines.is_empty() {
            Text::new(tl!("Add script lines or target durations to start the teleprompter"))
                .shade(Shade::Muted)
                .automation_key("script.teleprompter.empty")
                .show(ui);
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (index, entry) in lines.iter().enumerate() {
                let current = index == view.line;
                let label = line_label(entry, current, roles_shown);
                let out = Text::new(label)
                    .role(prompter_role(size_idx, current))
                    .shade(if current { Shade::Normal } else { Shade::Muted })
                    .automation_key(format!("script.teleprompter.line.{index}"))
                    .show(ui);
                if current {
                    ui.scroll_to_rect(out.rect, Some(egui::Align::Center));
                }
                ui.add_space(prompter_spacing(spacing_idx));
            }
        });
    });
    if app.ui.script.prompter.second_display {
        let display = PrompterDisplay {
            lines: &lines,
            line: view.line,
            elapsed: view.elapsed,
            total: view.total,
            speech_elapsed: view.speech_elapsed,
            pause_count: pauses.len(),
            pace: &view.pace,
            show_roles: show_roles(app),
            size: text_size(app),
            spacing: line_spacing(app),
        };
        match second_window(&ctx, &display) {
            SecondDisplay::Open => {}
            SecondDisplay::Closed => app.ui.script.prompter.second_display = false,
            SecondDisplay::Unavailable => {
                app.ui.script.prompter.second_display = false;
                app.ui.status = tl!("Second display is not available").to_string();
            }
        }
    }
}
