//! The Settings dialog (app menu ▸ Settings ▸ `<category>`; Edit ▸ Preferences in the in-window
//! menu bar; General is Cmd+,). One window titled "Preferences": the category list on the left,
//! the category's fields on the right, Help / Reset… / Cancel / OK at the bottom. The page layout
//! comes from the engine's field schema ([`filmcraft_engine::settings::categories`]); edits go to a
//! draft (`UiState::settings`, serde so `ui.inspect` / `ui.set` reach it) and are applied with
//! `prefs.set` on OK.
//!
//! Automation ids: `settings.category.<id>` (list rows), `settings.<key>` for every control (the
//! preference key, e.g. `settings.timeline.stillImageDuration`), `settings.<key>.<value>` for the
//! items of an open dropdown, `settings.<key>.browse` (folder fields), `settings.<key>.hex`
//! (colour fields), `settings.labels.colors.<label>.name|color`, `settings.mediaCache.clean`,
//! `settings.page` (the category's page), `settings.help`, `settings.reset`, `settings.cancel`,
//! `settings.ok`.

use egui::{Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, Rect, RichText, Sense, Stroke, Ui, vec2};
use filmcraft_engine::settings::{self, DeviceList, Field, Kind, Row};
use filmcraft_project::Label;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::icons::Icon;
use crate::native_dialogs::FileDialog;
use crate::theme::Tokens;
use crate::{AudioDevices, Dialog, FilmcraftApp};

/// Window size (Premiere's is 927 × 724 pt).
const W: f32 = 900.0;
const BODY_H: f32 = 600.0;
const LIST_W: f32 = 216.0;
const ROW_H: f32 = 24.6;
const LABEL_W: f32 = 250.0;

/// The open dialog: current page and the preferences being edited (the whole preferences
/// document, as `prefs.get` returns it).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SettingsDraft {
    pub page: String,
    pub values: Value,
    /// Result of the last button (Delete… media cache) or an error from OK.
    #[serde(default)]
    pub message: String,
    /// `mediaCache.info` when the Media Cache page was shown.
    #[serde(default)]
    pub cache_info: Value,
    /// Audio devices reported by the platform (Audio Hardware page).
    #[serde(default)]
    pub devices: Option<AudioDevices>,
    /// Label color presets found when the Labels page was shown (the built-in one first).
    #[serde(default)]
    pub label_presets: Option<Vec<settings::LabelPreset>>,
    /// Result of the last Label Color Presets button, or its error.
    #[serde(default)]
    pub preset_message: String,
    /// Control (synthetic) input changed Settings › AI Integrations in this dialog: an agent or a
    /// script, not the person. OK then saves everything else and puts those values back.
    #[serde(default)]
    pub agents_by_control: bool,
    /// The last OK's save failed: the session already holds those values, so the next OK writes the
    /// preferences again even when the draft no longer differs from them.
    #[serde(default)]
    pub save_pending: bool,
}

/// Open the dialog on a category page.
pub fn open(app: &mut FilmcraftApp, page: &str) -> Result<Value, String> {
    let cat = settings::category(page).ok_or_else(|| format!("unknown settings category `{page}`"))?;
    app.ui.settings = Some(SettingsDraft { page: cat.id.into(), values: app.session.prefs.to_value(), ..Default::default() });
    app.dialog = Some(Dialog::Preferences);
    Ok(json!({"dialog": "settings", "page": cat.id}))
}

/// `app.settings.<category>` (and the older `app.preferences[.autoSave]` ids).
pub fn route(app: &mut FilmcraftApp, id: &str) -> Option<Result<Value, String>> {
    if let Some(page) = id.strip_prefix("app.settings.") {
        return Some(open(app, page));
    }
    match id {
        "app.settings" => Some(open(app, "general")),
        "app.preferences" | "app.preferences.autoSave" => Some(open(app, "autoSave")),
        _ => None,
    }
}

/// The colour of a label (Settings ▸ Labels).
pub fn label_color(app: &FilmcraftApp, l: Label) -> Color32 {
    let c = app.session.prefs.labels.rgb(l);
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Choose a theme from View ▸ Appearance or `ui.set`: stored as Settings ▸ Appearance ▸ Color Theme.
pub fn set_theme(app: &mut FilmcraftApp, ctx: &egui::Context, k: crate::theme::ThemeKind) {
    if let Err(e) = app.session.execute("prefs.set", json!({"key": "appearance.colorTheme", "value": k.pref_name()})) {
        app.ui.status = e.to_string();
    }
    app.apply_prefs(ctx);
    app.set_theme(ctx, k);
}

/// The header's appearance button and View ▸ Appearance ▸ Next Appearance Mode: Auto, Light, Dark,
/// then Auto again. The light and dark theme choices are kept.
pub fn cycle_appearance(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let next = app.session.prefs.appearance.next_mode();
    if let Err(e) = app.session.execute("prefs.set", json!({"key": "appearance.appearanceMode", "value": next})) {
        app.ui.status = e.to_string();
    }
    app.apply_prefs(ctx);
}

/// Favorite shortcuts use a stable light-then-dark order, independently of insertion order.
pub fn appearance_context_menu(app: &mut FilmcraftApp, ui: &mut Ui) {
    if ui.button(tl!("Appearance Settings…")).clicked() {
        if let Err(error) = open(app, "appearance") {
            app.ui.status = error;
        }
        ui.close();
    }
    let favorites = app.session.prefs.appearance.favorite_themes.clone();
    for options in [settings::LIGHT_THEMES, settings::DARK_THEMES] {
        let group: Vec<_> = options.iter().filter(|(id, _)| favorites.iter().any(|saved| saved == id)).collect();
        if !group.is_empty() {
            ui.separator();
        }
        for (id, label) in group {
            let kind = crate::theme::ThemeKind::from_pref(id);
            if ui.selectable_label(app.tokens.kind == kind, crate::i18n::t(label)).clicked() {
                set_theme(app, ui.ctx(), kind);
                ui.close();
            }
        }
    }
}

/// Keys the Appearance page draws as the mode selector and theme cards instead of plain fields.
const APPEARANCE_KEYS: &[&str] =
    &["appearance.appearanceMode", "appearance.lightTheme", "appearance.darkTheme", "appearance.colorTheme", "appearance.favoriteThemes"];

/// A small FilmCraft editor painted with `t`'s colours: the header with the Import / Edit / Export
/// tabs, the Source and Program monitors, the Project panel, the tools, the Timeline with video and
/// audio clips and the playhead, and the audio meters (the Editing workspace).
fn theme_preview(ui: &mut Ui, t: &Tokens, width: f32) {
    use egui::pos2;
    let (rect, _) = ui.allocate_exact_size(vec2(width, 128.0), Sense::hover());
    let p = ui.painter_at(rect);
    let bar = |r: Rect, w: f32, c: Color32| p.rect_filled(Rect::from_min_size(r.min, vec2(w, 2.0)), 1.0, c);
    p.rect_filled(rect, 3.0, t.app_bg);
    // header: home, the three mode tabs (Edit active, underlined), the title, quick actions
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), 12.0));
    p.rect_filled(header, CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, t.header_bg);
    p.rect_filled(Rect::from_center_size(pos2(header.left() + 7.0, header.center().y), vec2(4.0, 4.0)), 1.0, t.text_dim);
    for (i, w) in [9.0, 6.0, 9.0].into_iter().enumerate() {
        let x = header.left() + 14.0 + i as f32 * 13.0;
        let c = if i == 1 { t.tab_text_active } else { t.tab_text };
        bar(Rect::from_min_size(pos2(x, header.center().y - 1.0), vec2(w, 2.0)), w, c);
        if i == 1 {
            p.rect_filled(Rect::from_min_size(pos2(x, header.bottom() - 2.5), vec2(w, 1.0)), 0.0, c);
        }
    }
    bar(Rect::from_min_size(pos2(header.center().x - 16.0, header.center().y - 1.0), vec2(32.0, 2.0)), 32.0, t.tab_text_active);
    for i in 0..4 {
        p.rect_filled(Rect::from_center_size(pos2(header.right() - 7.0 - i as f32 * 8.0, header.center().y), vec2(4.0, 4.0)), 1.0, t.icon);
    }
    let body = Rect::from_min_max(pos2(rect.left() + 2.0, header.bottom() + 2.0), rect.max - vec2(2.0, 2.0));
    let split_y = body.top() + body.height() * 0.5;
    let panel = |r: Rect, tab_w: f32| {
        p.rect_filled(r, 2.0, t.panel_bg);
        bar(Rect::from_min_size(r.min + vec2(4.0, 3.5), vec2(tab_w, 2.0)), tab_w, t.tab_text_active);
        Rect::from_min_max(r.min + vec2(3.0, 9.0), r.max - vec2(3.0, 3.0))
    };
    // Source monitor (left) and Program monitor (right)
    let source = panel(Rect::from_min_max(body.min, pos2(body.left() + body.width() * 0.36, split_y - 1.0)), 14.0);
    p.rect_filled(source, 0.0, t.monitor_bg);
    p.rect_filled(source.shrink2(vec2(6.0, 8.0)), 0.0, t.field_bg);
    let program = panel(Rect::from_min_max(pos2(body.left() + body.width() * 0.36 + 2.0, body.top()), pos2(body.right(), split_y - 1.0)), 16.0);
    p.rect_filled(program, 0.0, t.monitor_bg);
    let frame = Rect::from_center_size(program.center() - vec2(0.0, 3.0), vec2((program.height() - 9.0) * 16.0 / 9.0, program.height() - 9.0));
    p.rect_filled(frame, 0.0, Color32::from_rgb(0x2c, 0x4a, 0x2e));
    p.rect_filled(Rect::from_min_max(pos2(frame.left(), frame.bottom() - frame.height() * 0.3), frame.max), 0.0, Color32::from_rgb(0x4a, 0x3c, 0x30));
    p.circle_filled(pos2(frame.left() + frame.width() * 0.62, frame.center().y + 2.0), frame.height() * 0.26, Color32::from_rgb(0xc8, 0x2a, 0x26));
    bar(Rect::from_min_size(pos2(program.left() + 2.0, program.bottom() - 3.0), vec2(14.0, 2.0)), 14.0, t.timecode);
    // Project panel, tools, Timeline, meters
    let low = split_y + 1.0;
    let project = panel(Rect::from_min_max(pos2(body.left(), low), pos2(body.left() + body.width() * 0.24, body.bottom())), 12.0);
    for row in 0..2 {
        for col in 0..2 {
            let cell =
                Rect::from_min_size(project.min + vec2(col as f32 * (project.width() / 2.0), 2.0 + row as f32 * 18.0), vec2(project.width() / 2.0 - 3.0, 11.0));
            p.rect_filled(cell, 1.0, if (row + col) % 2 == 0 { t.field_bg } else { t.row_selected });
            bar(Rect::from_min_size(cell.left_bottom() + vec2(0.0, 2.0), vec2(cell.width() * 0.7, 2.0)), cell.width() * 0.7, t.text_faint);
        }
    }
    let tools = Rect::from_min_max(pos2(project.right() + 5.0, low), pos2(project.right() + 15.0, body.bottom()));
    p.rect_filled(tools, 2.0, t.panel_bg);
    for i in 0..5 {
        let c = if i == 0 { t.accent } else { t.icon };
        p.rect_filled(Rect::from_center_size(pos2(tools.center().x, tools.top() + 7.0 + i as f32 * 9.0), vec2(5.0, 5.0)), 1.0, c);
    }
    let meters = Rect::from_min_max(pos2(body.right() - 12.0, low), pos2(body.right(), body.bottom()));
    p.rect_filled(meters, 2.0, t.panel_bg);
    for (i, h) in [0.55, 0.62].into_iter().enumerate() {
        let x = meters.left() + 3.0 + i as f32 * 4.0;
        p.rect_filled(
            Rect::from_min_max(pos2(x, meters.bottom() - 3.0 - (meters.height() - 6.0) * h), pos2(x + 2.0, meters.bottom() - 3.0)),
            0.0,
            t.render_green,
        );
    }
    let tl = Rect::from_min_max(pos2(tools.right() + 2.0, low), pos2(meters.left() - 2.0, body.bottom()));
    p.rect_filled(tl, 2.0, t.tl_bg);
    bar(Rect::from_min_size(tl.min + vec2(4.0, 3.5), vec2(14.0, 2.0)), 14.0, t.tab_text_active);
    bar(Rect::from_min_size(tl.min + vec2(4.0, 9.0), vec2(16.0, 2.0)), 16.0, t.timecode);
    let heads_w = 22.0;
    let ruler = Rect::from_min_max(pos2(tl.left() + heads_w, tl.top() + 7.0), pos2(tl.right() - 2.0, tl.top() + 13.0));
    p.rect_filled(ruler, 0.0, t.tl_ruler_bg);
    let mut x = ruler.left() + 2.0;
    while x < ruler.right() {
        p.line_segment([pos2(x, ruler.bottom() - 2.0), pos2(x, ruler.bottom())], Stroke::new(1.0, t.tl_ruler_tick));
        x += 6.0;
    }
    let video = Label::Iris.rgb();
    let audio = Label::Caribbean.rgb();
    let music = Label::Forest.rgb();
    let track_h = ((tl.bottom() - ruler.bottom() - 3.0) / 4.0).max(4.0);
    for i in 0..4 {
        let y = ruler.bottom() + 1.0 + i as f32 * track_h;
        let head = Rect::from_min_size(pos2(tl.left() + 2.0, y), vec2(heads_w - 3.0, track_h - 1.0));
        p.rect_filled(head, 1.0, t.tl_header_bg);
        p.rect_filled(Rect::from_min_size(head.min + vec2(2.0, 1.5), vec2(5.0, track_h - 4.0)), 1.0, t.accent);
        let lane = Rect::from_min_max(pos2(ruler.left(), y), pos2(ruler.right(), y + track_h - 1.0));
        p.rect_filled(lane, 0.0, if i % 2 == 0 { t.tl_track_bg } else { t.tl_track_bg_alt });
        let clips: &[(f32, f32)] = match i {
            0 => &[(0.55, 0.75)],
            1 | 2 => &[(0.0, 0.22), (0.23, 0.48), (0.49, 0.7), (0.71, 0.9)],
            _ => &[(0.0, 0.9)],
        };
        let c = match i {
            0 | 1 => video,
            2 => audio,
            _ => music,
        };
        for (a, b) in clips {
            let r = Rect::from_min_max(pos2(lane.left() + lane.width() * a, lane.top() + 0.5), pos2(lane.left() + lane.width() * b, lane.bottom() - 0.5));
            p.rect_filled(r, 1.0, Color32::from_rgb(c[0], c[1], c[2]).gamma_multiply(0.85));
        }
    }
    let ph = ruler.left() + ruler.width() * 0.3;
    p.line_segment([pos2(ph, ruler.top()), pos2(ph, tl.bottom() - 2.0)], Stroke::new(1.0, t.playhead));
}

/// One theme card of the Appearance page: title, "Active" while the mode shows it, the preview and
/// a radio button per theme (automation ids `settings.<key>.<value>`).
#[allow(clippy::too_many_arguments)]
fn theme_card(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, key: &str, title: &str, opts: &[(&str, &str)], active: bool, width: f32) {
    let t = app.tokens;
    let current = choice_text(get(&d.values, key));
    let shown = opts.iter().find(|(v, _)| *v == current).or(opts.first()).map_or("darkest", |(v, _)| v);
    let highlight = settings::parse_hex(&choice_text(get(&d.values, "appearance.highlightColor")));
    let contrast = get(&d.values, "appearance.accessibleContrast").as_bool().unwrap_or(false);
    let look = Tokens::for_kind(crate::theme::ThemeKind::from_pref(shown)).with_appearance(highlight, contrast);
    let r = Frame::new()
        .fill(t.field_bg)
        .stroke(Stroke::new(1.0, if active { t.accent } else { t.field_border }))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_width(width - 20.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(crate::i18n::t(title)).size(12.5).strong());
                    if active {
                        ui.label(RichText::new(tl!("Active")).size(11.0).color(t.accent));
                    }
                });
                ui.add_space(4.0);
                theme_preview(ui, &look, width - 20.0);
                ui.add_space(4.0);
                for (v, l) in opts {
                    let row = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 24.0));
                    let hovered = ui.ctx().pointer_hover_pos().is_some_and(|pos| row.contains(pos));
                    ui.horizontal(|ui| {
                        let r = ui.radio(current == *v, RichText::new(crate::i18n::t(l)).size(12.5));
                        app.auto.add(&format!("settings.{key}.{v}"), r.rect, l);
                        if r.clicked() {
                            put(&mut d.values, key, json!(v));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let mut favorites: Vec<String> = serde_json::from_value(get(&d.values, "appearance.favoriteThemes").clone()).unwrap_or_default();
                            let favorite = favorites.iter().any(|id| id == v);
                            let action = if favorite { tl!("Remove from favorites") } else { tl!("Add to favorites") };
                            let label = format!("{action}: {}", crate::i18n::t(l));
                            let r = crate::theme_favorites::star(ui, favorite, favorite || hovered, t.accent, &label);
                            app.auto.add(&format!("settings.favorite.{v}"), r.rect, &label);
                            if r.clicked() {
                                if favorite {
                                    favorites.retain(|id| id != v);
                                } else {
                                    favorites.push((*v).into());
                                }
                                put(&mut d.values, "appearance.favoriteThemes", json!(favorites));
                            }
                        });
                    });
                }
            });
        });
    app.auto.add(&format!("settings.{key}"), r.response.rect, title);
}

/// Settings ▸ Appearance: the Appearance Mode selector above the light and dark theme cards.
fn appearance_modes(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft) {
    let key = "appearance.appearanceMode";
    let mode = choice_text(get(&d.values, key));
    ui.horizontal(|ui| {
        field_label(ui, "Appearance Mode");
        if let Some(v) = combo(app, ui, key, "Appearance Mode", &mode, &static_opts(settings::APPEARANCE_MODES), 200.0) {
            put(&mut d.values, key, json!(v));
        }
    });
    let mode = choice_text(get(&d.values, key));
    let light_active = mode == "light" || (mode == "auto" && app.system_theme(ui.ctx()) == Some(egui::Theme::Light));
    ui.add_space(6.0);
    let width = ((ui.available_width() - 12.0) / 2.0).max(200.0);
    ui.horizontal_top(|ui| {
        theme_card(app, ui, d, "appearance.lightTheme", "Light Theme", settings::LIGHT_THEMES, light_active, width);
        ui.add_space(4.0);
        theme_card(app, ui, d, "appearance.darkTheme", "Dark Theme", settings::DARK_THEMES, !light_active, width);
    });
    ui.add_space(6.0);
}

/// Patch the open dialog's draft (`ui.set {"settings": {"page": "trim", "values": {key: value}}}`).
pub fn patch(app: &mut FilmcraftApp, p: &Value) -> Result<(), String> {
    let d = app.ui.settings.as_mut().ok_or("the Settings dialog is not open")?;
    // Settings › AI Integrations names the folders agents may use: control input doesn't fill it in
    // for the person's next OK (`person_only_agent_settings` covers clicks and typing). The check reads
    // the pointer each key writes, so `integrations/readRoot` is refused like `integrations.readRoot`.
    if let Some(m) = p.get("values").and_then(Value::as_object)
        && m.keys().any(|k| ptr(k).split('/').nth(1) == Some(AGENTS))
    {
        return Err(tl!("Only you can change AI Integrations: control input can't set its values.").to_string());
    }
    if let Some(page) = p.get("page").and_then(Value::as_str) {
        d.page = settings::category(page).ok_or_else(|| format!("unknown settings category `{page}`"))?.id.into();
    }
    if let Some(m) = p.get("values").and_then(Value::as_object) {
        for (k, v) in m {
            let slot = d.values.pointer_mut(&ptr(k)).ok_or_else(|| format!("unknown preference `{k}`"))?;
            *slot = v.clone();
        }
    }
    Ok(())
}

fn ptr(key: &str) -> String {
    format!("/{}", key.replace('.', "/"))
}

fn get<'a>(v: &'a Value, key: &str) -> &'a Value {
    v.pointer(&ptr(key)).unwrap_or(&Value::Null)
}

fn put(v: &mut Value, key: &str, x: Value) {
    if let Some(s) = v.pointer_mut(&ptr(key)) {
        *s = x;
    }
}

/// Leaf values of `new` that differ from `old`, as dotted keys.
fn diff(prefix: &str, old: &Value, new: &Value, out: &mut Map<String, Value>) {
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, nv) in b {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                diff(&key, a.get(k).unwrap_or(&Value::Null), nv, out);
            }
        }
        _ if old != new && !prefix.is_empty() => {
            out.insert(prefix.to_string(), new.clone());
        }
        _ => {}
    }
}

fn modal_frame(t: &Tokens) -> Frame {
    Frame::new().fill(t.panel_bg).stroke(Stroke::new(1.0, t.separator)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(0))
}

fn button(app: &mut FilmcraftApp, ui: &mut Ui, id: &str, label: &str, primary: bool) -> bool {
    let t = app.tokens;
    let text = RichText::new(label).size(13.0).color(if primary { Color32::WHITE } else { t.text });
    let b = egui::Button::new(text)
        .min_size(vec2(82.0, 30.0))
        .corner_radius(CornerRadius::same(15))
        .fill(if primary { t.accent } else { Color32::TRANSPARENT })
        .stroke(if primary { Stroke::NONE } else { Stroke::new(1.5, t.text_faint) });
    let r = ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand);
    app.auto.add(id, r.rect, label);
    r.clicked()
}

/// Premiere's "fieldset" group box: a 1-px rounded border with the title inset in the top edge.
fn group(ui: &mut Ui, t: &Tokens, title: &str, add: impl FnOnce(&mut Ui)) {
    ui.add_space(10.0);
    let r = Frame::new()
        .stroke(Stroke::new(1.0, t.field_border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin { left: 14, right: 14, top: 16, bottom: 10 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            add(ui);
        });
    let rect = r.response.rect;
    let galley = ui.painter().layout_no_wrap(crate::i18n::t(title).to_string(), Tokens::ui(12.0), t.text_dim);
    let pos = rect.left_top() + vec2(12.0, -galley.size().y / 2.0);
    ui.painter().rect_filled(Rect::from_min_size(pos - vec2(4.0, 0.0), galley.size() + vec2(8.0, 0.0)), 0.0, t.panel_bg);
    ui.painter().galley(pos, galley, t.text_dim);
    ui.add_space(4.0);
}

/// A right-aligned field label in the fixed label column. A label longer than the column (French,
/// Spanish…) wraps inside it: unwrapped, it ran left out of the page, and the next rows followed.
fn field_label(ui: &mut Ui, text: &str) {
    let w = LABEL_W.min(ui.available_width() * 0.45);
    ui.allocate_ui_with_layout(vec2(w, 24.0), Layout::right_to_left(Align::Center), |ui| {
        if !text.is_empty() {
            ui.add(egui::Label::new(RichText::new(format!("{}:", crate::i18n::t(text))).size(12.5)).wrap());
        }
    });
}

fn unit(ui: &mut Ui, u: &str) {
    if !u.is_empty() {
        ui.label(RichText::new(crate::i18n::t(u)).size(12.5));
    }
}

fn choice_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// A dropdown of (value, label) options; returns the chosen value.
fn combo(app: &mut FilmcraftApp, ui: &mut Ui, key: &str, label: &str, current: &str, opts: &[(String, String)], width: f32) -> Option<String> {
    let shown = opts.iter().find(|o| o.0 == current).map(|o| o.1.clone()).unwrap_or_else(|| current.to_string());
    let mut chosen = None;
    let mut items: Vec<(String, Rect, String)> = Vec::new();
    // the current choice is cut to the box's width (the open list shows it whole)
    let r = crate::legacy_dropdown::Dropdown::from_id_salt(("settings", key))
        .selected_text(RichText::new(crate::i18n::t(&shown)).size(12.5))
        .width(width.min(ui.available_width()))
        .truncate()
        .height(480.0)
        .show_ui(ui, |ui| {
            for (v, l) in opts {
                let r = ui.selectable_label(v == current, crate::i18n::t(l));
                items.push((format!("settings.{key}.{v}"), r.rect, l.clone()));
                if r.clicked() {
                    chosen = Some(v.clone());
                }
            }
        });
    // The accessible name is the field's label, while the automation label stays the selected
    // value so `ui.elements` reports what the dropdown shows.
    let response = crate::widgets::accessible_name(r.response, crate::i18n::t(label));
    app.auto.add(&format!("settings.{key}"), response.rect, &shown);
    for (id, rect, l) in items {
        app.auto.add(&id, rect, &l);
    }
    chosen
}

fn static_opts(o: &[(&str, &str)]) -> Vec<(String, String)> {
    o.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect()
}

fn device_opts(app: &mut FilmcraftApp, d: &mut SettingsDraft, list: DeviceList) -> Vec<(String, String)> {
    if d.devices.is_none() {
        d.devices = Some(app.audio.as_ref().map(|a| a.devices()).unwrap_or_default());
    }
    let dev = d.devices.clone().unwrap_or_default();
    let names = match list {
        DeviceList::Hosts => dev.hosts,
        DeviceList::Inputs => dev.inputs,
        DeviceList::Outputs => dev.outputs,
    };
    let mut v = vec![(String::new(), tl!("System Default").to_string())];
    v.extend(names.into_iter().map(|n| (n.clone(), n)));
    v
}

fn number(app: &mut FilmcraftApp, ui: &mut Ui, key: &str, value: f64, range: (f64, f64), decimals: usize, label: &str) -> Option<f64> {
    let mut x = value;
    let speed = ((range.1 - range.0) / 2000.0).clamp(0.05, 1.0);
    let dv = crate::widgets::number_drag(&mut x).range(range.0..=range.1).speed(speed).fixed_decimals(decimals);
    let r = ui.add_sized(vec2(84.0, 24.0), dv);
    app.auto.add(&format!("settings.{key}"), r.rect, label);
    (r.changed() && x != value).then_some(x)
}

/// Whether `f`'s control can be used: a switch that only applies while another preference is on is
/// greyed out when that one is off, and a preference with nothing behind it yet is always greyed out
/// ([`Field::unavailable`]).
fn field_enabled(f: &Field, values: &Value) -> bool {
    !f.unavailable && f.enabled_by.is_none_or(|k| get(values, k).as_bool().unwrap_or(true))
}

fn draw_field(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, f: &Field) {
    let enabled = field_enabled(f, &d.values);
    let cur = get(&d.values, f.key).clone();
    let drawn = ui.add_enabled_ui(enabled, |ui| {
        ui.horizontal(|ui| {
            if f.indent {
                ui.add_space(22.0);
            }
            match f.kind {
                Kind::Bool => {
                    // a long label wraps at the page edge
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                    let mut b = cur.as_bool().unwrap_or(false);
                    let r = ui.checkbox(&mut b, RichText::new(crate::i18n::t(f.label)).size(12.5));
                    app.auto.add(&format!("settings.{}", f.key), r.rect, f.label);
                    if r.changed() {
                        put(&mut d.values, f.key, json!(b));
                    }
                }
                Kind::Int { min, max, unit: u } => {
                    field_label(ui, f.label);
                    if let Some(x) = number(app, ui, f.key, cur.as_f64().unwrap_or(min), (min, max), 0, f.label) {
                        put(&mut d.values, f.key, json!(x.round() as u64));
                    }
                    unit(ui, u);
                }
                Kind::Float { min, max, decimals, unit: u } => {
                    field_label(ui, f.label);
                    if let Some(x) = number(app, ui, f.key, cur.as_f64().unwrap_or(min), (min, max), decimals, f.label) {
                        put(&mut d.values, f.key, json!(x));
                    }
                    unit(ui, u);
                }
                Kind::Duration { unit_key } => {
                    field_label(ui, f.label);
                    let u = choice_text(get(&d.values, unit_key));
                    let (range, decimals) = if u == "frames" { ((1.0, 100_000.0), 0) } else { ((0.01, 3600.0), 2) };
                    if let Some(x) = number(app, ui, f.key, cur.as_f64().unwrap_or(1.0), range, decimals, f.label) {
                        put(&mut d.values, f.key, json!(if u == "frames" { x.round() } else { x }));
                    }
                    if let Some(v) = combo(app, ui, unit_key, f.label, &u, &static_opts(settings::DURATION_UNITS), 90.0) {
                        put(&mut d.values, unit_key, json!(v));
                    }
                }
                Kind::Choice(opts) => {
                    field_label(ui, f.label);
                    if let Some(v) = combo(app, ui, f.key, f.label, &choice_text(&cur), &static_opts(opts), 300.0) {
                        let x = if cur.is_number() { v.parse::<u64>().map(Value::from).unwrap_or(json!(v)) } else { json!(v) };
                        put(&mut d.values, f.key, x);
                    }
                }
                Kind::Device(list) => {
                    field_label(ui, f.label);
                    let opts = device_opts(app, d, list);
                    if let Some(v) = combo(app, ui, f.key, f.label, &choice_text(&cur), &opts, 300.0) {
                        put(&mut d.values, f.key, json!(v));
                    }
                }
                Kind::Label => {
                    field_label(ui, f.label);
                    let opts: Vec<(String, String)> = Label::ALL.iter().map(|l| (l.name().to_string(), app.session.prefs.labels.name(*l))).collect();
                    let cur_s = choice_text(&cur);
                    if let Some(l) = Label::from_name(&cur_s) {
                        let (sw, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                        let c = settings::parse_hex(&choice_text(get(&d.values, &format!("labels.colors.{}.color", settings::label_id(l))))).unwrap_or(l.rgb());
                        ui.painter().rect_filled(sw, 2.0, Color32::from_rgb(c[0], c[1], c[2]));
                    }
                    if let Some(v) = combo(app, ui, f.key, f.label, &cur_s, &opts, 160.0) {
                        put(&mut d.values, f.key, json!(v));
                    }
                }
                Kind::Text | Kind::Font | Kind::Path => {
                    field_label(ui, f.label);
                    let mut s = choice_text(&cur);
                    let hint = match f.kind {
                        Kind::Path => tl!("Default location"),
                        Kind::Font => tl!("Font family"),
                        _ => "",
                    };
                    let browse = tl!("Browse…");
                    let width = if matches!(f.kind, Kind::Path) {
                        // leave room for Browse… on the page, however long its translation
                        let text = egui::WidgetText::from(browse).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button);
                        let button = text.size().x + 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x;
                        (ui.available_width() - button).clamp(60.0, 300.0)
                    } else {
                        ui.available_width().clamp(60.0, 220.0)
                    };
                    let r = crate::widgets::accessible_name(ui.add(egui::TextEdit::singleline(&mut s).desired_width(width).hint_text(hint)), f.label);
                    app.auto.add(&format!("settings.{}", f.key), r.rect, f.label);
                    if r.changed() {
                        put(&mut d.values, f.key, json!(s));
                    }
                    if matches!(f.kind, Kind::Path) {
                        let b = ui.button(browse);
                        app.auto.add(&format!("settings.{}.browse", f.key), b.rect, "Browse…");
                        if b.clicked() {
                            let key = f.key;
                            app.pick_ui(FileDialog::Folder { at: None }, move |app, paths| {
                                if let (Some(dir), Some(d)) = (paths.into_iter().next(), app.ui.settings.as_mut()) {
                                    put(&mut d.values, key, json!(dir));
                                }
                            });
                        }
                    }
                }
                Kind::Color => {
                    field_label(ui, f.label);
                    color_field(app, ui, d, f.key, f.label);
                }
            }
        })
    });
    if f.unavailable {
        drawn.response.on_disabled_hover_text(tl!("This preference is not available yet."));
    }
}

/// A colour swatch (opens a picker) and its `#rrggbb` text.
fn color_field(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, key: &str, label: &str) {
    let hex = choice_text(get(&d.values, key));
    let mut rgb = settings::parse_hex(&hex).unwrap_or([128, 128, 128]);
    let r = egui::color_picker::color_edit_button_srgb(ui, &mut rgb);
    app.auto.add(&format!("settings.{key}"), r.rect, label);
    if r.changed() {
        put(&mut d.values, key, json!(settings::hex(rgb)));
    }
    // While the field has focus it shows what is typed, even when that is not a colour yet (one
    // character into `#2f6bdf`); each valid colour is kept as it comes. Leaving shows the kept one.
    let draft_id = egui::Id::unique(("settings-hex", key));
    let mut text = ui.data(|m| m.get_temp::<String>(draft_id)).unwrap_or_else(|| choice_text(get(&d.values, key)));
    let t = crate::widgets::accessible_name(
        ui.add(egui::TextEdit::singleline(&mut text).desired_width(70.0).font(egui::TextStyle::Monospace)),
        format!("{label} hex"),
    );
    app.auto.add(&format!("settings.{key}.hex"), t.rect, label);
    if t.has_focus() {
        ui.data_mut(|m| m.insert_temp(draft_id, text.clone()));
    } else {
        ui.data_mut(|m| m.remove::<String>(draft_id));
    }
    if t.changed()
        && let Some(c) = settings::parse_hex(&text)
    {
        put(&mut d.values, key, json!(settings::hex(c)));
    }
}

/// Settings ▸ Labels ▸ Label Color Presets: take the label names and colours from a preset, and
/// share presets as files. Picking a preset or Revert edits the draft (OK applies it, Cancel
/// discards it); Import, Export and Delete act on the files at once.
fn label_presets(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft) {
    let t = app.tokens;
    let presets = d.label_presets.get_or_insert_with(|| app.session.label_presets().into_iter().map(|(p, _)| p).collect()).clone();
    let labels: settings::LabelPrefs = serde_json::from_value(get(&d.values, "labels").clone()).unwrap_or_default();
    let selected = presets.iter().find(|p| p.name == labels.preset);
    let modified = selected.is_some_and(|p| !p.matches(&labels));
    let folder = app.session.label_presets_dir();
    let mut pick = None;
    group(ui, &t, tl!("Label Color Presets"), |ui| {
        ui.horizontal(|ui| {
            let opts: Vec<(String, String)> = presets.iter().map(|p| (p.name.clone(), p.name.clone())).collect();
            let shown = if modified { tlf!("{name} (Modified)", name = labels.preset) } else { labels.preset.clone() };
            if let Some(name) = combo(app, ui, "labels.preset", "Label Color Presets", &shown, &opts, 150.0) {
                pick = presets.iter().find(|p| p.name == name).cloned();
            }
            if preset_button(app, ui, "revert", Icon::Reset, tl!("Revert to the preset's colors and names"), modified) {
                pick = selected.cloned();
            }
            if preset_button(app, ui, "import", Icon::Import, tl!("Import a preset file…"), true)
                && let Some(path) = app.hooks.pick_open_file.as_mut().and_then(|f| f(tl!("Label Color Presets"), &["json"]))
            {
                d.label_presets = None;
                match app.session.import_label_preset(std::path::Path::new(&path)) {
                    Ok(p) => {
                        d.preset_message = tlf!("Imported “{name}”", name = p.name);
                        pick = Some(p);
                    }
                    Err(e) => d.preset_message = e,
                }
            }
            if preset_button(app, ui, "export", Icon::Export, tl!("Export the labels to a preset file…"), true)
                && let Some(path) = app.hooks.pick_save_as.as_mut().and_then(|f| f(tl!("Label Color Presets"), &["json"], &format!("{}.json", labels.preset)))
            {
                d.preset_message = match settings::LabelPreset::export(std::path::Path::new(&path), &labels) {
                    Ok(_) => tlf!("Exported to {path}", path),
                    Err(e) => e,
                };
            }
            if preset_button(app, ui, "folder", Icon::Folder, tl!("Show the presets folder"), folder.is_some())
                && let Some(dir) = &folder
            {
                let ctx = ui.ctx().clone();
                if let Err(e) = std::fs::create_dir_all(dir)
                    .map_err(|e| e.to_string())
                    .and_then(|()| super::menu_dialogs::open_path(app, &ctx, &dir.to_string_lossy(), false))
                {
                    d.preset_message = e;
                }
            }
            let user = selected.filter(|p| !settings::is_builtin_label_preset(&p.name));
            if preset_button(app, ui, "delete", Icon::Trash, tl!("Delete this preset"), user.is_some())
                && let Some(p) = user
            {
                d.label_presets = None;
                d.preset_message = match app.session.delete_label_preset(&p.name) {
                    Ok(()) => {
                        put(&mut d.values, "labels.preset", json!(settings::DEFAULT_LABEL_PRESET));
                        tlf!("Deleted preset “{active}”", active = p.name)
                    }
                    Err(e) => e,
                };
            }
        });
        if !d.preset_message.is_empty() {
            note(ui, &t, &d.preset_message);
        }
    });
    if let Some(p) = pick {
        let mut labels = labels;
        p.apply(&mut labels);
        if let Ok(v) = serde_json::to_value(&labels) {
            put(&mut d.values, "labels", v);
        }
    }
}

/// An icon button of the Label Color Presets row (`settings.labelPresets.<id>`).
fn preset_button(app: &mut FilmcraftApp, ui: &mut Ui, id: &str, icon: Icon, tip: &str, enabled: bool) -> bool {
    let t = app.tokens;
    let r = ui.add_enabled_ui(enabled, |ui| crate::icons::button(ui, icon, 24.0, false, &t, tip)).inner;
    app.auto.add(&format!("settings.labelPresets.{id}"), r.rect, tip);
    r.clicked()
}

fn note(ui: &mut Ui, t: &Tokens, text: &str) {
    ui.add(egui::Label::new(RichText::new(crate::i18n::t(text)).size(11.5).color(t.text_dim)).wrap());
}

fn mb(bytes: u64) -> String {
    if bytes >= 1 << 30 { format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64) } else { format!("{:.1} MB", bytes as f64 / (1u64 << 20) as f64) }
}

fn custom(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, name: &str) {
    let t = app.tokens;
    match name {
        "labelColors" => {
            let tt = t;
            group(ui, &tt, tl!("Label Colors"), |ui| {
                egui::Grid::new("settings-label-colors").num_columns(2).spacing(vec2(10.0, 5.0)).show(ui, |ui| {
                    for l in Label::ALL.iter() {
                        let id = settings::label_id(*l);
                        let nk = format!("labels.colors.{id}.name");
                        let mut name = choice_text(get(&d.values, &nk));
                        let r = crate::widgets::accessible_name(
                            ui.add_sized(vec2(136.0, 22.0), egui::TextEdit::singleline(&mut name)),
                            format!("{} name", l.name()),
                        );
                        app.auto.add(&format!("settings.{nk}"), r.rect, l.name());
                        if r.changed() {
                            put(&mut d.values, &nk, json!(name));
                        }
                        let ck = format!("labels.colors.{id}.color");
                        let mut rgb = settings::parse_hex(&choice_text(get(&d.values, &ck))).unwrap_or(l.rgb());
                        let c = egui::color_picker::color_edit_button_srgb(ui, &mut rgb);
                        app.auto.add(&format!("settings.{ck}"), c.rect, l.name());
                        if c.changed() {
                            put(&mut d.values, &ck, json!(settings::hex(rgb)));
                        }
                        ui.end_row();
                    }
                });
            });
        }
        "memoryInfo" => {
            let (used, budget) = app.frames.cache_usage();
            note(ui, &t, &tlf!("Decoded frames held for the monitors and thumbnails: {used} of {budget}.", used = mb(used as u64), budget = mb(budget as u64)));
            note(ui, &t, tl!("FilmCraft keeps the rest of the RAM free for other applications."));
        }
        "mediaCacheInfo" => {
            if d.cache_info.is_null() {
                d.cache_info = app.session.execute("mediaCache.info", json!({})).unwrap_or(json!({}));
            }
            let loc = d.cache_info["location"].as_str().unwrap_or(tl!("not available in this session")).to_string();
            let size = mb(d.cache_info["bytes"].as_u64().unwrap_or(0));
            let files = d.cache_info["files"].as_u64().unwrap_or(0);
            note(ui, &t, &tlf!("Currently: {loc} — {files} file(s), {size}", loc, files, size));
        }
        "outputMapping" => {
            let ch = d.devices.as_ref().map(|x| x.output_channels).unwrap_or(0);
            let l = get(&d.values, "audioHardware.mapLeft").as_u64().unwrap_or(0) + 1;
            let r = get(&d.values, "audioHardware.mapRight").as_u64().unwrap_or(1) + 1;
            let dev = if ch > 0 { tlf!(" ({ch} output channels)", ch) } else { String::new() };
            note(
                ui,
                &t,
                &tlf!(
                    "Programme left → device output {l}, right → device output {r}{dev}. Outputs beyond the device's channels fall back to 1 and 2.",
                    l,
                    r,
                    dev
                ),
            );
        }
        "agents" => agents_page(app, ui, d),
        "appearanceModes" => appearance_modes(app, ui, d),
        "labelPresets" => label_presets(app, ui, d),
        "autoSaveStatus" => {
            let status = app.session.execute("file.autoSaveStatus", json!({})).unwrap_or_default();
            if let Some(dir) = status["autoSaveDir"].as_str() {
                note(ui, &t, &tlf!("Auto-saves go to: {dir}", dir));
            }
            if let Some(dir) = status["sessionDir"].as_str() {
                note(ui, &t, &tlf!("Recovery copy: {dir}", dir));
            }
            let last = match (status["lastAutoSaveAt"].as_str(), status["lastJournalAt"].as_str()) {
                (Some(a), Some(j)) => tlf!("Last auto-save {a} · last recovery copy {j}", a, j),
                (Some(a), None) => tlf!("Last auto-save {a}", a),
                (None, Some(j)) => tlf!("Last recovery copy {j}", j),
                (None, None) => String::new(),
            };
            if !last.is_empty() {
                note(ui, &t, &last);
            }
        }
        _ => {}
    }
}

/// Settings ▸ AI Integrations: the shared Agents page (`craft_automation::ui::agents`) over the
/// `integrations` section of the dialog's values. OK saves them with [`apply_agent_settings`].
#[cfg(not(target_arch = "wasm32"))]
fn agents_page(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft) {
    let t = app.tokens;
    let mcp_flag = app.agents.mcp_flag();
    let status = app.agents.status();
    if !app.agents.can_take_agents() {
        // A Nightly launch runs no agent link: offering the switch would connect nothing.
        note(
            ui,
            &t,
            tl!(
                "This Nightly window can't take AI agents. Use the stable FilmCraft for them, or plain filmcraft-cli mcp --headless, which works without a window."
            ),
        );
    } else if !mcp_flag {
        // Without the flag FilmCraft's own consent lets agents in (`integrations.connectAgents`, off by
        // default, as PhotoCraft's); the shared page below then shows Allow Agent Control and Control
        // Port. This checkbox, a line on what it does and where the link stands come first.
        let key = "integrations.connectAgents";
        let label = "Let AI agents use this window";
        let mut on = get(&d.values, key).as_bool().unwrap_or(false);
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
        let r = ui.checkbox(&mut on, RichText::new(tl!("Let AI agents use this window")).size(12.5));
        app.auto.add(&format!("settings.{key}"), r.rect, label);
        if r.changed() {
            put(&mut d.values, key, json!(on));
        }
        note(
            ui,
            &t,
            tl!(
                "AI apps on this computer can then open, edit and save projects in this window through plain filmcraft-cli mcp, which finds the window by itself."
            ),
        );
        let words = craft_ui::runtime::env::Env::of(ui).words::<craft_automation::ui::agents::AgentsWords>();
        if status.launch_flags {
            note(ui, &t, words.managed.as_str());
        } else if let Some(problem) = &status.problem {
            note(ui, &t, &words.problem(problem, "FilmCraft"));
        } else if let Some(port) = status.port {
            note(ui, &t, &words.listening.fill(&[("port", &port.to_string())]));
        }
    }
    let mut draft = craft_ui::patterns::preferences::SettingsDraft::default();
    if let Err(e) = draft.replace(&json!({ AGENTS: d.values[AGENTS].clone() })) {
        note(ui, &t, &e);
        return;
    }
    let out = craft_automation::ui::agents::AgentsPage::new(AGENTS, &mut draft, &status).mcp_flag(mcp_flag).show(ui);
    if out.changed
        && let Some(values) = draft.to::<Value>()
    {
        // The shared page knows only the framework's keys: FilmCraft's `connectAgents` stays as set.
        let connect = d.values[AGENTS].get("connectAgents").cloned();
        d.values[AGENTS] = values[AGENTS].clone();
        if let (Some(connect), Some(section)) = (connect, d.values[AGENTS].as_object_mut()) {
            section.insert("connectAgents".into(), connect);
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn agents_page(app: &mut FilmcraftApp, ui: &mut Ui, _: &mut SettingsDraft) {
    let t = app.tokens;
    note(ui, &t, tl!("AI apps work with the desktop app; the web version has no connection for them."));
}

/// The settings section of the agent settings (Settings ▸ AI Integrations).
const AGENTS: &str = "integrations";

/// OK: the draft's changes saved, the agent settings first ([`apply_agent_settings`]). A save that
/// fails after the session took the values (`Session::set_prefs` sets them, then writes the file) is
/// tried again by the next OK, which would otherwise find no difference and close.
fn save(app: &mut FilmcraftApp, d: &mut SettingsDraft) -> Result<(), String> {
    let mut changes = Map::new();
    diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
    person_only_agent_settings(app, d, &mut changes)?;
    let saved = apply_agent_settings(app, &d.values, &mut changes).and_then(|()| {
        if !changes.is_empty() {
            app.session.execute("prefs.set", json!({ "values": changes })).map(drop).map_err(|e| e.to_string())
        } else if d.save_pending {
            app.session.set_prefs(app.session.prefs.clone()).map_err(|e| format!("saving preferences: {e}"))
        } else {
            Ok(())
        }
    });
    d.save_pending = saved.is_err();
    saved
}

/// OK, before the agent settings are saved: Settings › AI Integrations names the folders agents may
/// use, so only the person changes it. Values control input changed, or an OK control input clicked,
/// are not saved: they go back to the saved ones, and the dialog stays open and says why.
fn person_only_agent_settings(app: &FilmcraftApp, d: &mut SettingsDraft, changes: &mut Map<String, Value>) -> Result<(), String> {
    let touched = changes.keys().any(|key| key == AGENTS || key.starts_with("integrations."));
    if !touched || !(d.agents_by_control || app.synthetic_pass) {
        return Ok(());
    }
    d.values[AGENTS] = app.session.prefs.to_value()[AGENTS].clone();
    d.agents_by_control = false;
    changes.retain(|key, _| key != AGENTS && !key.starts_with("integrations."));
    Err(tl!("Only you can change AI Integrations: these values were changed by an agent or a script, so they were put back. Set them yourself and click OK.")
        .to_string())
}

/// OK: the agent settings go through [`filmcraft_engine::Session::set_agent_settings`], since no
/// command may change them (an agent could widen its own folders); the rest of `changes` stays for
/// `prefs.set`.
fn apply_agent_settings(app: &mut FilmcraftApp, values: &Value, changes: &mut Map<String, Value>) -> Result<(), String> {
    let before = changes.len();
    changes.retain(|key, _| key != AGENTS && !key.starts_with("integrations."));
    if changes.len() == before {
        return Ok(());
    }
    let agents = serde_json::from_value(values[AGENTS].clone()).map_err(|e| e.to_string())?;
    app.session.set_agent_settings(agents).map_err(|e| format!("saving preferences: {e}"))
}

fn rows(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, list: &[Row]) {
    let t = app.tokens;
    for (i, r) in list.iter().enumerate() {
        // Labels: Label Colors on the left, the rest of the page (Label Defaults, Label Color
        // Presets) on the right
        if matches!(r, Row::Custom("labelColors")) {
            let rest = list.get(i + 1..).unwrap_or_default();
            ui.horizontal_top(|ui| {
                ui.allocate_ui(vec2(250.0, 0.0), |ui| {
                    ui.vertical(|ui| custom(app, ui, d, "labelColors"));
                });
                ui.add_space(12.0);
                ui.vertical(|ui| rows(app, ui, d, rest));
            });
            break;
        }
        match r {
            Row::Field(f) if APPEARANCE_KEYS.contains(&f.key) => continue,
            Row::Field(f) => draw_field(app, ui, d, f),
            Row::Group(title, inner) => group(ui, &t, title, |ui| rows(app, ui, d, inner)),
            Row::Note(text) => note(ui, &t, text),
            Row::Button { id, label, command } => {
                ui.horizontal(|ui| {
                    field_label(ui, tl!("Remove Media Cache Files"));
                    let b = ui.button(crate::i18n::t(label));
                    app.auto.add(&format!("settings.{id}"), b.rect, label);
                    if b.clicked() {
                        d.message = match app.session.execute(command, json!({})) {
                            Ok(v) => tlf!("Deleted {n} file(s), {size}.", n = v["files"].as_u64().unwrap_or(0), size = mb(v["bytes"].as_u64().unwrap_or(0))),
                            Err(e) => e.to_string(),
                        };
                        d.cache_info = Value::Null;
                    }
                });
            }
            Row::Custom(name) => custom(app, ui, d, name),
        }
        ui.add_space(2.0);
    }
}

/// Draw the dialog; returns whether it stays open.
pub fn show(app: &mut FilmcraftApp, ctx: &egui::Context) -> bool {
    let Some(mut d) = app.ui.settings.take() else { return false };
    let agents_before = d.values[AGENTS].clone();
    crate::widgets::revert_drag_on_escape(ctx, egui::Id::unique("settings-dialog-before-drag"), &mut d);
    let t = app.tokens;
    let mut close = false;
    let mut apply = false;
    let resp = egui::Modal::new(egui::Id::unique("settings-modal")).frame(modal_frame(&t)).show(ctx, |ui| {
        ui.set_width(W);
        // title bar (Premiere keeps "Preferences" as the window title)
        let (bar, _) = ui.allocate_exact_size(vec2(W, 30.0), Sense::hover());
        ui.painter().rect_filled(bar, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, t.header_bg);
        ui.painter().text(bar.center(), Align2::CENTER_CENTER, tl!("Preferences"), Tokens::semibold(13.0), t.text_dim);
        app.auto.add("settings.window", bar, "Preferences");
        ui.add_space(14.0);
        ui.horizontal_top(|ui| {
            ui.add_space(20.0);
            // category list
            let (list, _) = ui.allocate_exact_size(vec2(LIST_W, BODY_H), Sense::hover());
            ui.painter().rect(list, 2.0, t.field_bg, Stroke::new(1.0, t.separator), egui::StrokeKind::Inside);
            for (i, c) in settings::categories().iter().enumerate() {
                let row = Rect::from_min_size(list.min + vec2(1.0, 1.0 + i as f32 * ROW_H), vec2(LIST_W - 2.0, ROW_H));
                let r = ui.interact(row, egui::Id::unique(("settings-cat", c.id)), Sense::click());
                let sel = d.page == c.id;
                if sel {
                    ui.painter().rect_filled(row, 0.0, t.row_alt);
                } else if r.hovered() {
                    ui.painter().rect_filled(row, 0.0, t.hover.gamma_multiply(0.6));
                }
                // a name too long for the list ends in "…" and shows whole in a tooltip
                let title = crate::i18n::t(c.title);
                let color = if sel { t.text } else { t.text_dim };
                let mut job = egui::text::LayoutJob::simple_singleline(title.to_string(), Tokens::ui(12.5), color);
                job.wrap = egui::text::TextWrapping::truncate_at_width(row.width() - 16.0);
                let galley = ui.painter().layout_job(job);
                let elided = galley.elided;
                ui.painter().galley(row.left_center() + vec2(8.0, -galley.size().y / 2.0), galley, color);
                let r = if elided { r.on_hover_text(title) } else { r };
                app.auto.add(&format!("settings.category.{}", c.id), row, c.title);
                if r.clicked() {
                    d.page = c.id.into();
                    d.message.clear();
                }
            }
            ui.add_space(20.0);
            // the page
            let Some(cat) = settings::category(&d.page) else { return };
            ui.vertical(|ui| {
                ui.set_width(W - LIST_W - 60.0);
                ui.set_height(BODY_H);
                let page = egui::ScrollArea::vertical().id_salt(("settings-page", cat.id)).auto_shrink([false, false]).max_height(BODY_H).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    rows(app, ui, &mut d, cat.rows);
                    if !d.message.is_empty() {
                        ui.add_space(6.0);
                        note(ui, &t, &d.message);
                    }
                });
                app.auto.add("settings.page", page.inner_rect, cat.title);
            });
        });
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.add_space(20.0);
            if button(app, ui, "settings.help", tl!("Help"), false) {
                crate::links::open(app, ctx, &format!("{}/blob/main/docs/project-files.md#settings", crate::links::GITHUB));
            }
            if button(app, ui, "settings.reset", tl!("Reset…"), false) {
                // this category back to its defaults (OK applies it)
                let defaults = filmcraft_engine::autosave::Preferences::default().to_value();
                let keep = get(&d.values, "general.recentProjects").clone();
                d.values[d.page.as_str()] = defaults[d.page.as_str()].clone();
                put(&mut d.values, "general.recentProjects", keep);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(20.0);
                if button(app, ui, "settings.ok", tl!("OK"), true) {
                    apply = true;
                }
                if button(app, ui, "settings.cancel", tl!("Cancel"), false) {
                    close = true;
                }
            });
        });
        ui.add_space(14.0);
    });
    // Typed, picked or reset by control input (`ui.click`, `ui.type`, `ui.key`): an agent's change.
    if app.synthetic_pass && d.values[AGENTS] != agents_before {
        d.agents_by_control = true;
    }
    if apply {
        match save(app, &mut d) {
            Ok(()) => {
                close = true;
                app.apply_prefs(ctx);
            }
            Err(e) => d.message = e,
        }
    }
    // (the modal's own close also fires on Escape: not while a drag is being cancelled)
    if (resp.should_close() && !ctx.input(|i| i.pointer.any_down())) || crate::widgets::escape_closes(ctx) {
        close = true;
    }
    if !close {
        app.ui.settings = Some(d);
    }
    !close
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeKind;

    /// An agent can't let itself in: a request over the agent link or `--control` (both run through
    /// `control::handle`) that sets Let AI agents use this window or the Control Port, by command or in
    /// the open dialog, is refused, and nothing changes.
    #[test]
    fn an_agent_request_cannot_turn_its_own_consent_on() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let ctx = egui::Context::default();
        let before = app.session.prefs.integrations.clone();
        for params in [
            json!({"command": "prefs.set", "params": {"values": {"integrations.connectAgents": true}}}),
            json!({"command": "prefs.set", "params": {"key": "integrations.connectAgents", "value": true}}),
            json!({"command": "prefs.set", "params": {"values": {"integrations": {"connectAgents": true, "controlPort": 9886}}}}),
            json!({"command": "prefs.reset", "params": {"category": "integrations"}}),
        ] {
            let (req, _reply) = crate::control::ControlRequest::new("engine.execute", params.clone());
            let crate::control::Outcome::Done(reply) = crate::control::handle(&mut app, &ctx, &req) else { panic!("{params}: no reply") };
            assert_eq!(reply["ok"], json!(false), "{params}: {reply}");
        }
        open(&mut app, "integrations").unwrap();
        assert!(patch(&mut app, &json!({"values": {"integrations.connectAgents": true}})).is_err());
        assert!(patch(&mut app, &json!({"values": {"integrations.controlPort": 9886}})).is_err());
        assert_eq!(get(&app.ui.settings.as_ref().unwrap().values, "integrations.connectAgents"), &json!(false));
        assert_eq!(app.session.prefs.integrations, before, "consent and port unchanged");
        assert!(!app.agents.allowed(&app.session.prefs.integrations));
    }

    /// OK saves Settings ▸ AI Integrations although `prefs.set` refuses the agent settings (an agent
    /// must not change its own folders); the other changes are left for `prefs.set`.
    /// Control input (an agent's `ui.click` / `ui.type`) can't change Settings › AI Integrations: the
    /// dialog puts the values back and says so; the person's own change saves.
    #[test]
    fn control_input_does_not_save_the_agent_settings() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        open(&mut app, "integrations").unwrap();
        let mut d = app.ui.settings.take().unwrap();
        put(&mut d.values, "integrations.readRoot", json!("/wider"));
        let mut changes = Map::new();
        diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
        app.synthetic_pass = true;
        assert!(person_only_agent_settings(&app, &mut d, &mut changes).is_err());
        assert!(changes.is_empty());
        assert_eq!(get(&d.values, "integrations.readRoot"), &json!(""), "put back");
        assert_eq!(app.session.prefs.integrations.read_root, "");

        // `ui.set` doesn't fill the values in for the person's next OK either.
        app.ui.settings = Some(d);
        assert!(patch(&mut app, &json!({"values": {"integrations.readRoot": "/wider"}})).is_err());
        assert!(patch(&mut app, &json!({"values": {"integrations": {"readRoot": "/wider"}}})).is_err());
        assert!(patch(&mut app, &json!({"values": {"integrations/readRoot": "/wider"}})).is_err());
        let mut d = app.ui.settings.take().unwrap();
        assert_eq!(get(&d.values, "integrations.readRoot"), &json!(""));

        // Typed by control input earlier, OK clicked by the person: still not saved.
        put(&mut d.values, "integrations.readRoot", json!("/wider"));
        d.agents_by_control = true;
        app.synthetic_pass = false;
        let mut changes = Map::new();
        diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
        assert!(person_only_agent_settings(&app, &mut d, &mut changes).is_err());

        // The person's own change goes through.
        put(&mut d.values, "integrations.readRoot", json!("/mine"));
        let mut changes = Map::new();
        diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
        person_only_agent_settings(&app, &mut d, &mut changes).unwrap();
        apply_agent_settings(&mut app, &d.values, &mut changes).unwrap();
        assert_eq!(app.session.prefs.integrations.read_root, "/mine");
    }

    /// The dialog itself notices control input: Reset… clicked by an agent on AI Integrations, then
    /// OK clicked by the person, keeps the saved values and the dialog open.
    #[test]
    fn reset_by_control_input_is_not_saved_by_the_persons_ok() {
        use egui_kittest::{Harness, kittest::Queryable};
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let mut agents = app.session.prefs.integrations.clone();
        agents.read_root = "/mine".into();
        app.session.set_agent_settings(agents).unwrap();
        open(&mut app, "integrations").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let app = app.with_control(rx);
        let mut h = Harness::builder().with_size(vec2(1400.0, 1000.0)).build_eframe(move |cc| {
            crate::framework::install_headless(&cc.egui_ctx);
            app
        });
        h.run_steps(4);
        // the agent's `ui.click`, through the app's input hook as in the running app
        let (req, reply) = crate::control::ControlRequest::new("ui.click", json!({"id": "settings.reset"}));
        tx.send(req).unwrap();
        for _ in 0..20 {
            let ctx = h.ctx.clone();
            let mut raw = std::mem::take(h.input_mut());
            eframe::App::raw_input_hook(h.state_mut(), &ctx, &mut raw);
            *h.input_mut() = raw;
            h.step();
        }
        assert_eq!(reply.try_recv().unwrap()["ok"], json!(true));
        assert_ne!(*get(&h.state().ui.settings.as_ref().unwrap().values, "integrations.readRoot"), json!("/mine"), "reset in the draft");
        h.get_by_label("OK").click();
        h.run_steps(3);
        assert_eq!(h.state().session.prefs.integrations.read_root, "/mine");
        let d = h.state().ui.settings.as_ref().expect("the dialog stays open");
        assert_eq!(*get(&d.values, "integrations.readRoot"), json!("/mine"), "put back");
        assert!(!d.message.is_empty());
    }

    /// A save that failed after the session took the values is tried again by the next OK, instead
    /// of the dialog closing with the change missing from the preferences file.
    #[test]
    fn ok_after_a_failed_save_writes_the_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("preferences.json");
        // The file's place is taken by a folder: the first save fails.
        std::fs::create_dir(&file).unwrap();
        let mut session = filmcraft_engine::Session::default();
        session.prefs_path = Some(file.clone());
        let mut app = FilmcraftApp::new(session);
        open(&mut app, "autoSave").unwrap();
        let mut d = app.ui.settings.take().unwrap();
        put(&mut d.values, "autoSave.maxVersions", json!(7));
        assert!(save(&mut app, &mut d).is_err());
        std::fs::remove_dir(&file).unwrap();
        save(&mut app, &mut d).unwrap();
        assert_eq!(filmcraft_engine::autosave::Preferences::load(&file).auto_save.max_versions, 7);
    }

    #[test]
    fn ok_saves_the_agent_settings_past_prefs_set() {
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        open(&mut app, "integrations").unwrap();
        let mut d = app.ui.settings.take().unwrap();
        put(&mut d.values, "integrations.readRoot", json!("/agents/in"));
        put(&mut d.values, "integrations.whenAppClosed", json!("headless"));
        put(&mut d.values, "autoSave.maxVersions", json!(7));
        let mut changes = Map::new();
        diff("", &app.session.prefs.to_value(), &d.values, &mut changes);
        assert!(app.session.execute("prefs.set", json!({ "values": changes.clone() })).is_err(), "the command refuses them");
        apply_agent_settings(&mut app, &d.values, &mut changes).unwrap();
        assert_eq!(app.session.prefs.integrations.read_root, "/agents/in");
        assert_eq!(app.session.prefs.integrations.when_app_closed.name(), "headless");
        assert_eq!(changes.keys().collect::<Vec<_>>(), ["autoSave.maxVersions"]);
    }

    #[test]
    fn favorite_theme_star_and_shortcut_select_explicit_family() {
        use egui_kittest::{Harness, kittest::Queryable};
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        open(&mut app, "appearance").unwrap();
        let mut h = Harness::builder().with_size(vec2(1400.0, 1000.0)).build_eframe(move |cc| {
            crate::framework::install_headless(&cc.egui_ctx);
            app
        });
        h.run_steps(4);
        h.get_by_label("Add to favorites: Dark").click();
        h.run_steps(3);
        assert_eq!(*get(&h.state().ui.settings.as_ref().unwrap().values, "appearance.favoriteThemes"), json!(["dark"]));
        h.get_by_label("OK").click();
        h.run_steps(3);
        assert_eq!(h.state().session.prefs.appearance.favorite_themes, vec!["dark"]);
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        app.session.execute("prefs.set", json!({"key": "appearance.favoriteThemes", "value": ["light", "dark"]})).unwrap();
        let mut h = Harness::builder().with_size(vec2(400.0, 240.0)).build_ui_state(
            |ui, app| {
                ui.button("Appearance").context_menu(|ui| appearance_context_menu(app, ui));
            },
            app,
        );
        h.run_steps(3);
        h.get_by_label("Appearance").click_secondary();
        h.run_steps(3);
        assert!(h.query_by_label("Appearance Settings…").is_some());
        if let Some(path) = std::env::var_os("FILMCRAFT_FAVORITES_SCREENSHOT") {
            h.render().unwrap().save(path).unwrap();
        }
        h.get_by_label("Light").click();
        h.run_steps(3);
        assert_eq!(h.state().session.prefs.appearance.appearance_mode, "light");
        assert_eq!(h.state().session.prefs.appearance.dark_theme, "darkest");
    }

    /// #457: on a desktop that reports 150%, UI Scale 100% makes a point one physical pixel. It is
    /// applied once, so Ctrl+- still zooms for the session, and Auto gives the system's scale back.
    #[test]
    fn ui_scale_overrides_the_system_scale_and_auto_restores_it() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        // a frame applying the settings, then the next one, where a new zoom takes effect
        let pass = |app: &mut FilmcraftApp| {
            let mut input = egui::RawInput::default();
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.5);
            ctx.run_ui(input.clone(), |ui| app.apply_prefs(ui.ctx())).textures_delta.clear();
            ctx.run_ui(input, |_| {}).textures_delta.clear();
            ctx.zoom_factor()
        };
        assert_eq!(pass(&mut app), 1.0, "Auto keeps the system's scale");
        app.session.execute("prefs.set", json!({"key": "appearance.uiScale", "value": "100"})).unwrap();
        assert_eq!(pass(&mut app), 1.0 / 1.5, "100% is one physical pixel per point");
        ctx.set_zoom_factor(0.9 / 1.5); // Ctrl+-
        assert_eq!(pass(&mut app), 0.9 / 1.5, "a session zoom isn't undone every frame");
        assert!(app.session.execute("prefs.set", json!({"key": "appearance.uiScale", "value": "130"})).is_err());
        app.session.execute("prefs.set", json!({"key": "appearance.uiScale", "value": "auto"})).unwrap();
        assert_eq!(pass(&mut app), 1.0);
    }

    #[test]
    fn appearance_button_cycles_modes_without_losing_theme_choices() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        app.apply_prefs(&ctx);
        assert_eq!((app.session.prefs.appearance.appearance_mode.as_str(), app.tokens.kind), ("dark", ThemeKind::Dark), "new users keep Darkest");
        app.session.execute("prefs.set", json!({"values": {"appearance.darkTheme": "dark"}})).unwrap();
        app.hooks.system_theme = Some(Box::new(|_| Some(egui::Theme::Dark)));
        for (mode, shown) in [("auto", ThemeKind::Medium), ("light", ThemeKind::Light), ("dark", ThemeKind::Medium), ("auto", ThemeKind::Medium)] {
            cycle_appearance(&mut app, &ctx);
            assert_eq!(app.session.prefs.appearance.appearance_mode, mode);
            assert_eq!(app.tokens.kind, shown, "{mode}");
            assert_eq!((app.session.prefs.appearance.dark_theme.as_str(), app.session.prefs.appearance.light_theme.as_str()), ("dark", "light"));
        }
        // View ▸ Appearance picks a theme and fixes the mode to its family
        set_theme(&mut app, &ctx, ThemeKind::Light);
        assert_eq!((app.session.prefs.appearance.appearance_mode.as_str(), app.tokens.kind), ("light", ThemeKind::Light));
        set_theme(&mut app, &ctx, ThemeKind::Dark);
        assert_eq!((app.session.prefs.appearance.appearance_mode.as_str(), app.tokens.kind), ("dark", ThemeKind::Dark));
        assert_eq!(app.session.prefs.appearance.dark_theme, "darkest");
    }

    /// Auto follows the host's reading of the system appearance as it changes, and falls back to
    /// dark without an answer.
    #[test]
    fn auto_follows_a_stubbed_system_theme() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU8, Ordering};
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default());
        let system = Arc::new(AtomicU8::new(2));
        let read = system.clone();
        app.hooks.system_theme = Some(Box::new(move |_| match read.load(Ordering::Relaxed) {
            1 => Some(egui::Theme::Dark),
            2 => Some(egui::Theme::Light),
            _ => None,
        }));
        app.session.execute("prefs.set", json!({"key": "appearance.appearanceMode", "value": "auto"})).unwrap();
        app.apply_prefs(&ctx);
        assert_eq!(app.tokens.kind, ThemeKind::Light);
        assert!(!app.ui.dark);
        assert_eq!(ctx.theme(), egui::Theme::Light, "egui's style follows FilmCraft's choice");
        system.store(1, Ordering::Relaxed);
        app.apply_prefs(&ctx);
        assert_eq!(app.tokens.kind, ThemeKind::Dark);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        system.store(2, Ordering::Relaxed);
        app.apply_prefs(&ctx);
        assert_eq!(app.tokens.kind, ThemeKind::Light);
        system.store(0, Ordering::Relaxed);
        app.apply_prefs(&ctx);
        assert_eq!(app.tokens.kind, ThemeKind::Dark, "no answer: dark");
        // a fixed mode ignores the system
        app.session.execute("prefs.set", json!({"key": "appearance.appearanceMode", "value": "dark"})).unwrap();
        system.store(2, Ordering::Relaxed);
        app.apply_prefs(&ctx);
        assert_eq!(app.tokens.kind, ThemeKind::Dark);
    }

    /// A preference with nothing behind it yet is greyed out, and so is a switch whose parent
    /// switch is off; neither claims to be usable.
    #[test]
    fn unavailable_settings_are_drawn_greyed_out() {
        let mut values = json!({"playback": {"enableTransmit": true}, "mediaCache": {"autoClean": false}});
        let transmit = settings::field("playback.enableTransmit").expect("playback.enableTransmit");
        assert!(!field_enabled(&transmit, &values), "External Video Output has nothing behind it");
        // The stored value is untouched: it round-trips, it just is not offered.
        values["playback"]["enableTransmit"] = json!(true);
        assert!(!field_enabled(&transmit, &values));
        let plain = settings::field("timeline.stillImageDuration").expect("timeline.stillImageDuration");
        assert!(field_enabled(&plain, &values), "an ordinary preference stays usable");
        // A switch that only applies while another one is on follows that one, and keeps the
        // dialog's own hint rather than the "not available yet" one.
        let dependent = settings::field("autoSave.intervalMinutes").expect("autoSave.intervalMinutes");
        assert_eq!(dependent.enabled_by, Some("autoSave.enabled"));
        assert!(!field_enabled(&dependent, &json!({"autoSave": {"enabled": false}})));
        assert!(field_enabled(&dependent, &json!({"autoSave": {"enabled": true}})));
        assert!(!dependent.unavailable);
    }

    #[test]
    fn diff_lists_changed_leaves() {
        let a = json!({"timeline": {"x": 1, "y": "a"}, "labels": {"colors": {"rose": {"name": "Rose"}}}});
        let b = json!({"timeline": {"x": 2, "y": "a"}, "labels": {"colors": {"rose": {"name": "Hero"}}}});
        let mut out = Map::new();
        diff("", &a, &b, &mut out);
        assert_eq!(Value::Object(out), json!({"timeline.x": 2, "labels.colors.rose.name": "Hero"}));
    }

    #[test]
    fn selection_tool_trim_kinds() {
        use crate::panels::timeline::selection_trim_kind as k;
        assert_eq!(k(false, false, false, 0.0, true), "trim");
        assert_eq!(k(false, true, false, 0.0, true), "ripple");
        assert_eq!(k(false, true, true, 5.0, true), "roll");
        // Settings ▸ Trim ▸ Allow Selection tool to choose Roll and Ripple trims without modifier key
        assert_eq!(k(true, false, false, 1.0, true), "roll");
        assert_eq!(k(true, false, false, 6.0, true), "ripple");
        assert_eq!(k(true, false, false, 1.0, false), "ripple", "no clip on the other side: ripple");
    }
}
