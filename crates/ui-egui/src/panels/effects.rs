//! Effects panel: searchable folder tree of presets, audio/video effects and transitions (from the
//! effect definitions). Drag onto a clip or edit point; double-click applies to the selection.
//!
//! Color Grading Presets: each preset row has a thumbnail (our Color Grading on the procedural preview
//! picture, `filmcraft_render::lumetri_presets`); double-click (or right-click ▸ Apply to Selected
//! Clips, `effects.presetMenu.apply`) applies it (`lumetri.applyPreset`), and dragging it onto a
//! Timeline clip applies it to that clip (rows and grid cells alike).
//! When the panel is wide (maximized), clicking a Color Grading Presets folder shows its presets as a
//! thumbnail grid to the right of the tree. Automation ids: `effects.lumetriPreset.<name>`,
//! `effects.presetGrid` (the grid area), `effects.presetGrid.<name>`.

use egui::{Align2, Color32, Rect, Sense, pos2, vec2};
use serde_json::json;

use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::theme::Tokens;

/// The narrowest search field `widgets::search_field` lays out without a negative inner width
/// (22 points of icon and 8 of margin).
const SEARCH_FIELD_MIN_WIDTH: f32 = 30.0;

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    // next's dock can squeeze a group below the old dock's minimum (a tiny window), so the row
    // never gets a negative width; the search field needs room for its icon and margins
    let sr = Rect::from_min_size(rect.min + vec2(8.0, 6.0), vec2((rect.width() - 16.0).max(0.0), 22.0));
    let mut q = app.ui.effects_search.clone();
    if sr.width() >= SEARCH_FIELD_MIN_WIDTH {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(sr));
        crate::widgets::search_field(&mut child, &mut q, tl!("Search effects"), sr.width(), &t);
    }
    app.ui.effects_search = q.clone();
    let body = Rect::from_min_max(pos2(rect.min.x, sr.max.y + 6.0), rect.max);
    // wide panel: the tree on the left, the Color Grading Presets thumbnail grid on the right
    let grid_area = (body.width() > 640.0).then(|| Rect::from_min_max(pos2(body.min.x + 300.0, body.min.y), body.max));
    let body = match grid_area {
        Some(g) => Rect::from_min_max(body.min, pos2(g.min.x - 4.0, body.max.y)),
        None => body,
    };
    let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("fx-body"));
    bui.set_clip_rect(body);
    let filter = q.trim();
    let defs = filmcraft_project::effect_defs();
    // folder tree: top-level categories in Premiere's order
    let tops = filmcraft_project::vtransition::EFFECT_TOP_FOLDERS;
    let mut apply: Option<String> = None;
    let mut lumetri_apply: Option<String> = None;
    let mut set_default: Option<String> = None;
    let mut preset_action: Option<(String, String)> = None;
    egui::ScrollArea::vertical().id_salt("fx-scroll").auto_shrink([false, false]).show(&mut bui, |ui| {
        for &top in tops {
            if top == "Presets" {
                let was_open = !filter.is_empty() || app.ui.expanded_fx.iter().any(|k| k == top);
                let any = app.session.presets.all().iter().any(|p| crate::i18n::matches_query(&p.name, filter));
                if any && presets_folder_row(app, ui, top, 0, filter, &mut preset_action) {
                    // Opening the bin detects files dropped into `<data dir>/Effect Presets`
                    // while the app was running. Unchanged files are skipped by the scan.
                    if !was_open {
                        match app.session.execute("presets.scan", json!({})) {
                            Ok(v) => {
                                let imported = v["imported"].as_u64().unwrap_or(0);
                                let removed = v["removed"].as_u64().unwrap_or(0);
                                if imported > 0 || removed > 0 {
                                    app.ui.status =
                                        tlf!("Preset library updated: {imported} loaded, {removed} removed", imported = imported, removed = removed);
                                } else if let Some(e) = v["errors"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                                    app.ui.status = e.to_string();
                                }
                            }
                            Err(e) => app.ui.status = e.to_string(),
                        }
                    }
                    preset_action = crate::panels::presets::folder_rows(app, ui, filter).or(preset_action.take());
                }
                continue;
            }
            if top == filmcraft_project::vtransition::COLOR_PRESETS_FOLDER_KEY {
                if let Some(name) = lumetri_rows(app, ui, filter) {
                    lumetri_apply = Some(name);
                }
                continue;
            }
            let mut items: Vec<_> = defs.iter().filter(|d| d.category.first() == Some(&top)).filter(|d| matches_effect(d, filter)).collect();
            // Premiere lists effect folders and effects alphabetically (obsolete ones last)
            if top == "Video Effects" || top == "Legacy" {
                items.sort_by_key(|d| (d.category.get(1) == Some(&"Obsolete"), d.category.get(1).copied().unwrap_or(""), d.name.to_ascii_lowercase()));
            }
            if !filter.is_empty() && items.is_empty() {
                continue;
            }
            let open = folder_row(app, ui, top, 0, filter);
            if !open {
                continue;
            }
            // Sub-folders in definition order; loose items (no sub-folder, e.g. Audio Effects ▸
            // Balance / Mute / Volume) come last, outside any folder.
            let sub = |d: &filmcraft_project::EffectDef| d.category.get(1).copied().unwrap_or("");
            let mut subs: Vec<&str> = items.iter().map(|d| sub(d)).collect();
            subs.dedup();
            subs.sort_by_key(|s| s.is_empty());
            let mut seen = Vec::new();
            for s in subs {
                if seen.contains(&s) {
                    continue;
                }
                seen.push(s);
                let key = format!("{top}/{s}");
                if !s.is_empty() && !folder_row(app, ui, &key, 1, filter) {
                    continue;
                }
                for d in items.iter().filter(|d| sub(d) == s) {
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::click_and_drag());
                    if resp.hovered() {
                        ui.painter().rect_filled(r, 0.0, t.hover);
                    }
                    // inside the top folder, or inside its sub-folder
                    let x = r.min.x + tree_x(if s.is_empty() { 1 } else { 2 }) + 30.0;
                    let icon_r = Rect::from_center_size(pos2(x - 12.0, r.center().y), vec2(13.0, 13.0));
                    let is_tr = matches!(d.kind, filmcraft_project::EffectKind::VideoTransition | filmcraft_project::EffectKind::AudioTransition);
                    ui.painter().rect_stroke(icon_r, 2.0, egui::Stroke::new(1.0, t.text_dim), egui::StrokeKind::Inside);
                    if is_tr {
                        ui.painter().line_segment([icon_r.left_bottom(), icon_r.right_top()], egui::Stroke::new(1.0, t.text_dim));
                    } else {
                        ui.painter().text(icon_r.center(), Align2::CENTER_CENTER, "fx", Tokens::ui(8.0), t.text_dim);
                    }
                    ui.painter().text(pos2(x, r.center().y), Align2::LEFT_CENTER, crate::i18n::t(d.name), Tokens::ui(12.0), t.text);
                    // badges: accelerated / 32-bit / YUV
                    let mut bx = r.max.x - 8.0;
                    for (on, label) in [(d.yuv, "YUV"), (d.float32, "32"), (d.accelerated, "⚡")] {
                        if on {
                            let br = Rect::from_min_size(pos2(bx - 22.0, r.min.y + 3.0), vec2(20.0, 14.0));
                            ui.painter().rect_filled(br, 2.0, t.field_border);
                            ui.painter().text(br.center(), Align2::CENTER_CENTER, label, Tokens::ui(8.5), t.text_dim);
                            bx -= 24.0;
                        }
                    }
                    app.auto.add(&format!("effects.item.{}", d.id), r, d.name);
                    if resp.drag_started_by(egui::PointerButton::Primary) {
                        crate::panels::start_drag_effect(ui, d.id);
                    }
                    if resp.double_clicked() {
                        apply = Some(d.id.to_string());
                    }
                    if is_tr && transition_menu(app, &resp) {
                        set_default = Some(d.id.to_string());
                    }
                }
            }
        }
    });
    if let Some(g) = grid_area
        && let Some(name) = preset_grid(app, ui, g)
    {
        lumetri_apply = Some(name);
    }
    if let Some(name) = lumetri_apply
        && let Err(e) = app.session.execute("lumetri.applyPreset", json!({"name": name}))
    {
        app.ui.status = e.to_string();
    }
    if let Some((cmd, name)) = preset_action {
        crate::panels::presets::run(app, ui.ctx(), &cmd, &name);
    }
    if let Some(id) = set_default
        && let Err(e) = app.session.execute("effects.setDefaultTransition", json!({"effect": id}))
    {
        app.ui.status = e.to_string();
    }
    if let Some(id) = apply {
        let r = app.session.execute("effects.apply", json!({"effect": id}));
        if let Err(e) = r {
            app.ui.status = e.to_string();
        }
    }
}

/// Where a tree row at `depth` starts (its chevron): folders at 0 (top) and 1 (sub-folders), and
/// what a folder holds one level deeper than the folder (#2329), so an effect is never level with,
/// or left of, the folder it is in. A row's icon is centred 18 points in, its label 30.
pub(crate) fn tree_x(depth: usize) -> f32 {
    8.0 + depth as f32 * 16.0
}

fn presets_folder_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, key: &str, depth: usize, filter: &str, action: &mut Option<(String, String)>) -> bool {
    let t = app.tokens;
    let mut open = !filter.is_empty() || app.ui.expanded_fx.iter().any(|k| k == key);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 0.0, t.hover);
    }
    let x = r.min.x + tree_x(depth);
    icons::paint(
        ui.painter(),
        Rect::from_center_size(pos2(x + 4.0, r.center().y), vec2(10.0, 10.0)),
        if open { Icon::ChevronDown } else { Icon::ChevronRight },
        t.text_dim,
    );
    icons::paint(ui.painter(), Rect::from_center_size(pos2(x + 18.0, r.center().y), vec2(13.0, 13.0)), Icon::Folder, t.text_dim);
    let name = if depth == 0 { key } else { key.split_once('/').map_or(key, |(_, folder)| folder) };
    ui.painter().text(pos2(x + 30.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::t(name), Tokens::ui(12.0), t.text);
    app.auto.add(&format!("effects.folder.{key}"), r, name);

    resp.context_menu(|ui| {
        if ui.button(tl!("Import Presets…")).clicked() {
            *action = Some(("presets.import".to_string(), String::new()));
            ui.close();
        }
        if ui.button(tl!("Open Presets Folder")).clicked() {
            *action = Some(("presets.revealFolder".to_string(), String::new()));
            ui.close();
        }
        if ui.button(tl!("Scan Presets Folder")).clicked() {
            *action = Some(("presets.scan".to_string(), String::new()));
            ui.close();
        }
    });

    if resp.clicked() {
        if open {
            app.ui.expanded_fx.retain(|k| k != key);
        } else {
            app.ui.expanded_fx.push(key.to_string());
        }
        open = !filter.is_empty() || app.ui.expanded_fx.iter().any(|k| k == key);
    }
    open
}

/// Whether the Effects panel's search shows `d` for `filter`: its label in the interface language,
/// or a name the effect used to have (`"Lumetri"` still finds Color Grading).
fn matches_effect(d: &filmcraft_project::EffectDef, filter: &str) -> bool {
    crate::i18n::matches_query(d.name, filter) || filmcraft_project::search_aliases(d).iter().any(|alias| crate::i18n::matches_query(alias, filter))
}

fn folder_key_matches(saved: &str, key: &str) -> bool {
    if saved == key {
        return true;
    }
    let Some(tail) = key.strip_prefix(filmcraft_project::vtransition::COLOR_PRESETS_FOLDER_KEY) else { return false };
    (tail.is_empty() || tail.starts_with('/')) && ["Color Grade Presets", "Color Grading Presets"].iter().any(|alias| saved.strip_prefix(alias) == Some(tail))
}

fn folder_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, key: &str, depth: usize, filter: &str) -> bool {
    let t = app.tokens;
    let open = !filter.is_empty() || app.ui.expanded_fx.iter().any(|saved| folder_key_matches(saved, key));
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 0.0, t.hover);
    }
    let x = r.min.x + tree_x(depth);
    icons::paint(
        ui.painter(),
        Rect::from_center_size(pos2(x + 4.0, r.center().y), vec2(10.0, 10.0)),
        if open { Icon::ChevronDown } else { Icon::ChevronRight },
        t.text_dim,
    );
    icons::paint(ui.painter(), Rect::from_center_size(pos2(x + 18.0, r.center().y), vec2(13.0, 13.0)), Icon::Folder, t.text_dim);
    // a sub-folder key is `<top>/<folder>`; folder names may themselves contain a slash
    // (Audio Effects ▸ Noise Reduction/Restoration), so split once, after the top folder
    let name = if depth == 0 { filmcraft_project::vtransition::effect_folder_label(key) } else { key.split_once('/').map_or(key, |(_, folder)| folder) };
    ui.painter().text(pos2(x + 30.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::t(name), Tokens::ui(12.0), t.text);
    app.auto.add(&format!("effects.folder.{key}"), r, name);
    if let Some(tail) = key.strip_prefix(filmcraft_project::vtransition::COLOR_PRESETS_FOLDER_KEY) {
        for alias in ["Color Grade Presets", "Color Grading Presets"] {
            app.auto.add(&format!("effects.folder.{alias}{tail}"), r, name);
        }
    }
    if resp.clicked() {
        if open {
            app.ui.expanded_fx.retain(|saved| !folder_key_matches(saved, key));
        } else {
            app.ui.expanded_fx.push(key.to_string());
        }
    }
    open
}

/// Right-click menu of a video or audio transition: Set as Default Transition (automation id
/// `effects.itemMenu.setDefaultTransition`). True when chosen (#3573).
fn transition_menu(app: &mut FilmcraftApp, resp: &egui::Response) -> bool {
    let mut chosen = false;
    resp.context_menu(|ui| {
        let b = ui.button(tl!("Set as Default Transition"));
        app.auto.add("effects.itemMenu.setDefaultTransition", b.rect, "Set as Default Transition");
        if b.clicked() {
            chosen = true;
            ui.close();
        }
    });
    chosen
}

/// Right-click menu of a Color Grading preset: Apply to Selected Clips (automation id
/// `effects.presetMenu.apply`). True when chosen.
fn apply_menu(app: &mut FilmcraftApp, resp: &egui::Response) -> bool {
    let mut chosen = false;
    resp.context_menu(|ui| {
        let b = ui.button(tl!("Apply to Selected Clips"));
        app.auto.add("effects.presetMenu.apply", b.rect, "Apply to Selected Clips");
        if b.clicked() {
            chosen = true;
            ui.close();
        }
    });
    chosen
}

/// A preset's thumbnail texture (rendered once per size, cached by name).
fn preset_texture(app: &mut FilmcraftApp, ctx: &egui::Context, p: &filmcraft_render::lumetri_presets::LumetriPreset, w: usize) -> egui::TextureId {
    let name = format!("lumetri-preset-{}-{w}", p.name);
    if let Some((id, _)) = app.texture_existing(&name) {
        return id;
    }
    let h = (w * 9 / 16).max(1);
    let img = filmcraft_render::lumetri_presets::thumbnail(p, w, h);
    let rgba = crate::frames::Rgba { w: img.w, h: img.h, px: img.over_black_rgba8() };
    let key = crate::frames::FrameKey {
        target: crate::frames::Target::Item(filmcraft_project::ItemId(u64::MAX)),
        frame: 0,
        size: w as u32,
        revision: 0,
        draft: false,
    };
    app.texture_for(ctx, &name, key, &rgba)
}

/// The Color Grading Presets folder of the tree: sub-folders and preset rows with thumbnails. Returns
/// the preset to apply (double-click).
fn lumetri_rows(app: &mut FilmcraftApp, ui: &mut egui::Ui, filter: &str) -> Option<String> {
    use filmcraft_render::lumetri_presets as lp;
    let t = app.tokens;
    let top = filmcraft_project::vtransition::COLOR_PRESETS_FOLDER_KEY;
    let presets: Vec<lp::LumetriPreset> = lp::presets().into_iter().filter(|p| crate::i18n::matches_query(p.name, filter)).collect();
    if !filter.is_empty() && presets.is_empty() {
        return None;
    }
    if !folder_row(app, ui, top, 0, filter) {
        return None;
    }
    let mut apply = None;
    for folder in lp::FOLDERS {
        let items: Vec<&lp::LumetriPreset> = presets.iter().filter(|p| p.folder == folder).collect();
        if items.is_empty() {
            continue;
        }
        let key = format!("{top}/{folder}");
        let was_open = !filter.is_empty() || app.ui.expanded_fx.iter().any(|saved| folder_key_matches(saved, &key));
        let open = folder_row(app, ui, &key, 1, filter);
        // the folder clicked last is the one the wide panel shows as a grid (`folder_row` toggles
        // the expanded state on a click and returns the state it drew)
        let now = !filter.is_empty() || app.ui.expanded_fx.iter().any(|saved| folder_key_matches(saved, &key));
        if now != was_open {
            app.ui.lumetri_grid_folder = Some(folder.to_string());
        }
        if !open {
            continue;
        }
        for p in items {
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click_and_drag());
            if resp.hovered() {
                ui.painter().rect_filled(r, 0.0, t.hover);
            }
            let tex = preset_texture(app, ui.ctx(), p, 64);
            // inside a Color Grading Presets sub-folder: one level deeper than it
            let tr = Rect::from_min_size(pos2(r.min.x + tree_x(2) + 12.0, r.min.y + 3.0), vec2(32.0, 18.0));
            ui.painter().image(tex, tr, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            ui.painter().text(pos2(tr.max.x + 8.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::t(p.name), Tokens::ui(12.0), t.text);
            app.auto.add(&format!("effects.lumetriPreset.{}", p.name), r, p.name);
            let resp = resp.on_hover_text(crate::i18n::t(p.description));
            if resp.drag_started_by(egui::PointerButton::Primary) {
                crate::panels::start_drag_lumetri_preset(ui, p.name);
            }
            if apply_menu(app, &resp) {
                apply = Some(p.name.to_string());
            }
            if resp.double_clicked() {
                apply = Some(p.name.to_string());
            }
        }
    }
    apply
}

/// The wide Effects panel's thumbnail grid of the selected Color Grading Presets folder. Returns the
/// preset to apply (double-click).
fn preset_grid(app: &mut FilmcraftApp, ui: &mut egui::Ui, area: Rect) -> Option<String> {
    use filmcraft_render::lumetri_presets as lp;
    let t = app.tokens;
    let folder = app.ui.lumetri_grid_folder.clone()?;
    app.auto.add("effects.presetGrid", area, &folder);
    let presets: Vec<lp::LumetriPreset> = lp::presets().into_iter().filter(|p| p.folder == folder).collect();
    let (cw, ch, gap, label_h) = (150.0f32, 84.0f32, 6.0f32, 18.0f32);
    let cols = (((area.width() - gap) / (cw + gap)).floor() as usize).max(1);
    let mut apply = None;
    for (k, p) in presets.iter().enumerate() {
        let x = area.min.x + gap + (k % cols) as f32 * (cw + gap);
        let y = area.min.y + gap + (k / cols) as f32 * (ch + label_h + gap);
        let cell = Rect::from_min_size(pos2(x, y), vec2(cw, ch + label_h));
        if cell.max.y > area.max.y {
            break;
        }
        let pic = Rect::from_min_size(cell.min, vec2(cw, ch));
        let tex = preset_texture(app, ui.ctx(), p, 160);
        let resp = ui.interact(cell, egui::Id::unique(("lumetri-grid", p.name)), Sense::click_and_drag()).on_hover_text(crate::i18n::t(p.description));
        ui.painter().rect_filled(cell, 3.0, if resp.hovered() { t.hover } else { t.field_bg });
        ui.painter().image(tex, pic.shrink(2.0), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        let label = ui.painter().layout(crate::i18n::t(p.name).to_string(), Tokens::ui(11.0), t.text, cw - 6.0);
        ui.painter().galley(pos2(cell.min.x + 4.0, pic.max.y + 2.0), label, t.text);
        app.auto.add(&format!("effects.presetGrid.{}", p.name), cell, p.name);
        if resp.drag_started_by(egui::PointerButton::Primary) {
            crate::panels::start_drag_lumetri_preset(ui, p.name);
        }
        if apply_menu(app, &resp) {
            apply = Some(p.name.to_string());
        }
        if resp.double_clicked() {
            apply = Some(p.name.to_string());
        }
    }
    apply
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_search_matches_turkish_casing() {
        crate::i18n::set_current(crate::i18n::Language::Tr);
        let ctx = egui::Context::default();
        let session = filmcraft_engine::Session::default();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 600.0));
        eprintln!(
            "DIAG effects_search_matches_turkish_casing: code_lang(tr)={:?} lang={:?} t={:?}",
            crate::i18n::code_lang("tr"),
            crate::i18n::lang(),
            crate::i18n::t("Light Leaks")
        );
        for query in ["IŞIK", "ışık", "Işık"] {
            let def = filmcraft_project::effect_defs().iter().find(|d| d.id == "light_leaks");
            eprintln!(
                "DIAG effects_search_matches_turkish_casing: query={query} def={:?} matches={:?}",
                def.map(|d| (d.name, &d.category)),
                def.map(|d| matches_effect(d, query))
            );
            app.ui.effects_search = query.to_string();
            app.auto.begin_frame();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                show(&mut app, ui, rect);
            });
            out.textures_delta.clear();
            assert!(app.auto.find("effects.item.light_leaks").is_some(), "query `{query}` through effects search caller must find `light_leaks`",);
        }
        crate::i18n::set_current(crate::i18n::Language::En);
    }

    /// #1868: the search still finds Color Grading by the names it used to have, so someone who
    /// types "Lumetri" is not left with an empty panel.
    #[test]
    fn effects_search_finds_grading_by_its_old_names() {
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &egui::Context::default());
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 600.0));
        let shows = |app: &mut FilmcraftApp, query: &str| {
            app.ui.effects_search = query.to_string();
            app.auto.begin_frame();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                show(app, ui, rect);
            });
            out.textures_delta.clear();
            app.auto.find("effects.item.lumetri").is_some()
        };
        for query in ["Lumetri", "lumetri color", "LUMETRI", "Color Grade", "Color Grading"] {
            assert!(shows(&mut app, query), "query `{query}` must find Color Grading");
        }
        for query in ["Gaussian", "Ultra", "Scopes"] {
            assert!(!shows(&mut app, query), "query `{query}` must not show Color Grading");
        }
    }
}

#[cfg(test)]
mod naming_tests {
    use super::folder_key_matches;

    #[test]
    fn color_preset_labels_do_not_change_saved_folder_identity() {
        let key = filmcraft_project::vtransition::COLOR_PRESETS_FOLDER_KEY;
        assert_eq!(key, "Lumetri Presets");
        assert_eq!(filmcraft_project::vtransition::effect_folder_label(key), "Color Grading Presets");
        for saved in ["Lumetri Presets", "Color Grade Presets", "Color Grading Presets"] {
            assert!(folder_key_matches(saved, key));
            assert!(folder_key_matches(&format!("{saved}/Cinematic"), &format!("{key}/Cinematic")));
            assert!(!folder_key_matches(&format!("{saved}/Other"), &format!("{key}/Cinematic")));
        }
    }
}
