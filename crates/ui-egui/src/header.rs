//! The header bar (Premiere 26 layout, 38 pt): Home and Import / Edit / Export on the left, the
//! document title centred, the workspace name and quick actions on the right. On macOS the menus
//! live in the native menu bar (set up by the app); elsewhere a compact in-window menu bar follows
//! the mode tabs.

use egui::{Color32, Rect, Sense, Stroke, pos2, vec2};

use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::state::Mode;
use crate::theme::Tokens;

/// Height of the header bar. With `integrated_titlebar` it sits in the macOS title-bar strip.
pub const HEIGHT: f32 = 38.0;

/// Draws the header bar in `rect` and handles its clicks: Home, the mode tabs, the workspace name
/// and its menu (the workspaces, then Reset to Saved Layout, Save Changes to this Workspace, Save as
/// New Workspace… and Edit Workspaces…), Discord and the quick actions.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let p = ui.painter().clone();
    p.rect_filled(rect, 0.0, t.header_bg);
    p.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0, Color32::BLACK));
    let drag = ui.interact(rect, egui::Id::unique("header-drag"), Sense::click_and_drag());
    if drag.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if drag.double_clicked() {
        let max = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
    }
    let x = navigation(app, ui, rect);
    let projects = app.ui.mode == Mode::Projects;
    let mut left_end = x;
    // In-window menus when there is no native menu bar.
    if app.ui.show_menu_bar {
        let menu_rect = Rect::from_min_max(pos2(x + 6.0, rect.min.y + 7.0), pos2(x + 520.0, rect.max.y - 7.0));
        let mut mu = ui.new_child(egui::UiBuilder::new().max_rect(menu_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
        mu.style_mut().visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        mu.style_mut().visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        mu.style_mut().visuals.override_text_color = Some(t.text_dim);
        crate::menus::menu_bar(app, &mut mu);
        left_end = mu.min_rect().max.x;
    }
    if projects {
        projects_brand(ui, rect, t);
        return;
    }
    // Document title, centred
    let title = if app.session.is_dirty() { tlf!("{name} - Edited", name = app.session.project.name) } else { app.session.project.name.clone() };
    // Right cluster: icons at ~38 pt pitch, then workspace name in caps.
    let mut rx = rect.max.x - 14.0;
    let mut btn = |ui: &mut egui::Ui, icon: Icon, id: &str, tip: &str, app: &mut FilmcraftApp| -> egui::Response {
        let r = Rect::from_center_size(pos2(rx - 14.0, rect.center().y), vec2(28.0, 28.0));
        rx -= 38.0;
        let resp = ui.interact(r, egui::Id::unique(("hdr", id)), Sense::click()).on_hover_text(tip);
        app.auto.add(&format!("header.{id}"), r, tip);
        if resp.hovered() {
            ui.painter().rect_filled(r, 4.0, t.hover);
        }
        icons::paint(ui.painter(), r.shrink(6.0), icon, if resp.hovered() { t.text } else { t.text_dim });
        resp
    };
    if btn(ui, Icon::Fullscreen, "fullscreen", tl!("Full screen"), app).clicked() {
        let fs = ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
    }
    if btn(ui, Icon::Speaker, "volume", tl!("Volume"), app).clicked() {
        app.ui.status = tl!("Master volume: use the Audio Track Mixer").into();
    }
    if btn(ui, Icon::Search, "search", tl!("Search"), app).clicked() {
        app.show_panel(crate::dock::PanelKind::Effects);
    }
    if btn(ui, Icon::Bell, "notifications", tl!("Progress"), app).clicked() {
        app.set_mode(Mode::Export);
    }
    // Quick Export: a popup with File Name & Location, a preset list and Export (Premiere 26)
    let qx = rect.max.x - 14.0 - 4.0 * 38.0; // the fifth button from the right
    if btn(ui, Icon::Export, "quickExport", tl!("Quick Export"), app).clicked() {
        app.ui.export.quick_open = !app.ui.export.quick_open;
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("quick-export-toggled"), true));
    }
    crate::panels::export_mode::quick_export(app, ui.ctx(), pos2(qx - 340.0, rect.max.y + 4.0));
    let ws_resp = btn(ui, Icon::Workspaces, "workspaces", tl!("Workspaces"), app);
    // workspace name (caps)
    let ws = crate::i18n::to_uppercase(crate::i18n::t(&app.ui.workspace));
    let wg = p.layout_no_wrap(ws.clone(), Tokens::ui(11.0), t.text_dim);
    let wr = Rect::from_min_size(pos2(rx - wg.size().x + 10.0, rect.center().y - 10.0), vec2(wg.size().x + 8.0, 20.0));
    let wresp = ui.interact(wr, egui::Id::unique("hdr-ws-name"), Sense::click());
    app.auto.add("header.workspaceName", wr, &ws);
    p.galley_with_override_text_color(pos2(wr.min.x + 4.0, rect.center().y - wg.size().y / 2.0), wg, if wresp.hovered() { t.text } else { t.text_dim });
    // Community: a labelled Discord button, always one click away.
    {
        let label = "Discord";
        let g = p.layout_no_wrap(label.to_string(), Tokens::ui(12.0), Color32::WHITE);
        let w = g.size().x + 34.0;
        let r = Rect::from_min_size(pos2(wr.min.x - w - 14.0, rect.center().y - 12.0), vec2(w, 24.0));
        let resp = ui.interact(r, egui::Id::unique("hdr-discord"), Sense::click()).on_hover_text(tl!("Join the ArtCraft Discord (discord.gg/artcraft)"));
        app.auto.add("header.discord", r, "Join the ArtCraft Discord");
        let fill = if resp.hovered() { t.accent_hover } else { t.accent };
        let ink = crate::theme::accent_ink(fill);
        ui.painter().rect_filled(r, 12.0, fill);
        icons::paint(ui.painter(), Rect::from_center_size(pos2(r.min.x + 14.0, r.center().y), vec2(14.0, 14.0)), Icon::Chat, ink);
        ui.painter().galley_with_override_text_color(pos2(r.min.x + 25.0, r.center().y - g.size().y / 2.0), g, ink);
        // Localized menus and user titles can be wider than English. Use the actual gap.
        let left = left_end + 12.0;
        let right = r.min.x - 12.0;
        if right > left + 40.0 {
            document_title(app, ui, rect, left, right, title, t);
        }

        if resp.clicked() {
            crate::links::open(app, ui.ctx(), crate::links::DISCORD);
        }
    }
    let popup_id = egui::Id::unique("workspaces-popup");
    if ws_resp.clicked() || wresp.clicked() {
        ui.ctx().data_mut(|d| d.insert_temp(popup_id, true));
    }
    let open = ui.ctx().data(|d| d.get_temp::<bool>(popup_id).unwrap_or(false));
    if open {
        let anchor = pos2(wr.min.x, rect.max.y + 4.0);
        let area = egui::Area::new(popup_id.with("area")).order(egui::Order::Foreground).fixed_pos(anchor).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                    ui.set_min_width(220.0);
                    for w in crate::dock::names(&app.workspaces) {
                        let sel = app.ui.workspace == w;
                        if ui.selectable_label(sel, crate::i18n::t(&w)).clicked() {
                            app.set_workspace(&w);
                            ui.ctx().data_mut(|d| d.insert_temp(popup_id, false));
                        }
                    }
                    ui.separator();
                    // the actions of Window ▸ Workspaces, as in Premiere's workspace menu
                    let actions = [
                        ("reset", tl!("Reset to Saved Layout")),
                        ("saveChanges", tl!("Save Changes to this Workspace")),
                        ("saveAs", tl!("Save as New Workspace…")),
                        ("edit", tl!("Edit Workspaces…")),
                    ];
                    for (action, label) in actions {
                        let resp = ui.button(label);
                        app.auto.add(&format!("header.workspaces.{action}"), resp.rect, label);
                        if resp.clicked() {
                            ui.ctx().data_mut(|d| d.insert_temp(popup_id, false));
                            let ctx = ui.ctx().clone();
                            if let Err(e) = crate::menus::invoke(app, &ctx, &format!("window.workspace.{action}"), serde_json::json!({})) {
                                app.ui.status = e;
                            }
                        }
                    }
                });
            });
        });
        if area.response.clicked_elsewhere() && !(ws_resp.clicked() || wresp.clicked()) {
            ui.ctx().data_mut(|d| d.insert_temp(popup_id, false));
        }
    }
}

fn projects_brand(ui: &egui::Ui, rect: Rect, t: Tokens) {
    let label = format!("{} {}", crate::os_window::name(), crate::os_window::display_version());
    let galley = ui.painter().layout_no_wrap(label, Tokens::semibold(14.0), t.text);
    let icon_size = 18.0;
    let gap = 8.0;
    let total_w = icon_size + gap + galley.size().x;
    let start_x = rect.center().x - total_w / 2.0;
    let icon_rect = Rect::from_min_size(pos2(start_x, rect.center().y - icon_size / 2.0), vec2(icon_size, icon_size));
    crate::brand::paint_petals(ui.painter(), ui.ctx(), icon_rect, t.text);
    ui.painter().galley(pos2(icon_rect.max.x + gap, rect.center().y - galley.size().y / 2.0), galley, t.text);
}

fn document_title(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, left: f32, right: f32, title: String, t: Tokens) {
    let edit_id = egui::Id::unique("hdr-title-edit");
    let epoch_id = egui::Id::unique("hdr-title-epoch");
    let focus_id = egui::Id::unique("hdr-title-focus");
    let active_epoch: Option<u64> = ui.ctx().data(|d| d.get_temp(epoch_id));
    if active_epoch.is_some_and(|e| e != app.session.document_epoch) {
        ui.ctx().data_mut(|d| {
            d.remove_temp::<String>(edit_id);
            d.remove_temp::<u64>(epoch_id);
            d.remove_temp::<bool>(focus_id);
        });
    }
    let editing: Option<String> = ui.ctx().data(|d| d.get_temp(edit_id));
    if let Some(mut draft) = editing {
        let field_w = (right - left).clamp(80.0, 260.0);
        let cx = rect.center().x.clamp(left + field_w / 2.0, right - field_w / 2.0);
        let field_rect = Rect::from_center_size(pos2(cx, rect.center().y), vec2(field_w, 24.0));
        let mut child =
            ui.new_child(egui::UiBuilder::new().id_salt("hdr-title-input").max_rect(field_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let resp = child.add(egui::TextEdit::singleline(&mut draft).id(edit_id).font(Tokens::ui(13.0)).desired_width(field_w));
        app.auto.add_response("header.projectTitle.edit", &resp, tl!("Rename project"));
        let need_focus = ui.ctx().data(|d| d.get_temp::<bool>(focus_id).unwrap_or(false));
        if need_focus {
            resp.request_focus();
            ui.ctx().data_mut(|d| d.insert_temp(focus_id, false));
        }
        let escape = crate::framework::escape_pressed(ui.ctx());
        let enter = resp.lost_focus() && ui.ctx().input(|i| i.key_pressed(egui::Key::Enter));
        let commit = enter || (resp.lost_focus() && !escape && !need_focus);
        if escape {
            ui.ctx().data_mut(|d| {
                d.remove_temp::<String>(edit_id);
                d.remove_temp::<u64>(epoch_id);
            });
        } else if commit {
            ui.ctx().data_mut(|d| {
                d.remove_temp::<String>(edit_id);
                d.remove_temp::<u64>(epoch_id);
            });
            let trimmed = draft.trim().to_owned();
            if !trimmed.is_empty() && trimmed != app.session.project.name {
                let ctx = ui.ctx().clone();
                if let Err(err) = crate::menus::invoke(app, &ctx, "projects.rename", serde_json::json!({"name": trimmed})) {
                    app.ui.status = err;
                }
            }
        } else {
            ui.ctx().data_mut(|d| d.insert_temp(edit_id, draft));
        }
        return;
    }

    let p = ui.painter().clone();
    let mut job = egui::text::LayoutJob::simple_singleline(title.clone(), Tokens::ui(14.0), t.tab_text_active);
    job.wrap.max_width = (right - left - 16.0).max(20.0);
    job.wrap.max_rows = 1;
    let galley = p.layout_job(job);
    let half = galley.size().x / 2.0;
    let center = if rect.center().x - half >= left && rect.center().x + half <= right { rect.center().x } else { (left + right) / 2.0 };
    let hit = Rect::from_center_size(pos2(center, rect.center().y), vec2((galley.size().x + 16.0).min(right - left), 24.0));
    let resp = ui
        .interact(hit, egui::Id::unique("hdr-title"), Sense::click())
        .on_hover_text(tl!("Double-click to rename project"))
        .on_hover_cursor(egui::CursorIcon::Text);
    app.auto.add_response("header.projectTitle", &resp, &title);
    if resp.hovered() {
        p.rect_filled(hit, 4.0, t.hover);
    }
    p.with_clip_rect(Rect::from_min_max(pos2(left, rect.min.y), pos2(right, rect.max.y))).galley(
        pos2(center - half, rect.center().y - galley.size().y / 2.0),
        galley,
        t.tab_text_active,
    );
    if resp.double_clicked() {
        let name = app.session.project.name.clone();
        let epoch = app.session.document_epoch;
        ui.ctx().data_mut(|d| {
            d.insert_temp(edit_id, name);
            d.insert_temp(epoch_id, epoch);
            d.insert_temp(focus_id, true);
        });
    }
}

fn navigation(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) -> f32 {
    let t = app.tokens;
    let p = ui.painter().clone();
    let mut x = rect.min.x + if app.integrated_titlebar { 104.0 } else { 14.0 };
    let projects = app.ui.mode == Mode::Projects;
    // Home (shown in the editor; on the Projects screen, keep the top bar clean like a dedicated launcher)
    if !projects {
        let home = Rect::from_center_size(pos2(x + 10.0, rect.center().y), vec2(26.0, 26.0));
        let label = tl!("Home");
        let hresp = ui.interact(home, egui::Id::unique("hdr-home"), Sense::click()).on_hover_text(label);
        hresp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, hresp.enabled(), false, label));
        app.auto.add_response("header.home", &hresp, label);
        if hresp.hovered() || hresp.has_focus() {
            p.rect_filled(home, 4.0, t.hover);
        }
        if hresp.has_focus() {
            p.rect_stroke(home, 4.0, Stroke::new(1.5, t.focus), egui::StrokeKind::Inside);
        }
        icons::paint(&p, home.shrink(5.0), Icon::Home, if hresp.hovered() { t.text } else { t.text_dim });
        if hresp.clicked() {
            let _ = crate::menus::invoke(app, ui.ctx(), "mode.projects", serde_json::json!({}));
        }
        x = home.max.x + 16.0;
    }
    // Mode tabs (14 pt; active = primary text with a 2 pt underline under the label)
    for (m, label, shown) in [(Mode::Import, "Import", tl!("Import")), (Mode::Edit, "Edit", tl!("Edit")), (Mode::Export, "Export", tl!("Export"))] {
        if projects && !(m == Mode::Edit && app.projects.editor_available) {
            continue;
        }
        let active = app.ui.mode == m;
        let galley = p.layout_no_wrap(shown.to_string(), Tokens::ui(14.0), if active { t.tab_text_active } else { t.tab_text });
        let r = Rect::from_min_size(pos2(x - 6.0, rect.min.y + 6.0), vec2(galley.size().x + 12.0, rect.height() - 12.0));
        let resp = ui.interact(r, egui::Id::unique(("mode", label)), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, resp.enabled(), active, shown));
        app.auto.add_response(&format!("header.mode.{}", label.to_ascii_lowercase()), &resp, shown);
        if resp.has_focus() {
            p.rect_stroke(r, 4.0, Stroke::new(1.5, t.focus), egui::StrokeKind::Inside);
        }
        let col = if active || resp.hovered() { t.tab_text_active } else { t.tab_text };
        let gw = galley.size().x;
        p.galley_with_override_text_color(pos2(x, rect.center().y - galley.size().y / 2.0), galley, col);
        if active {
            p.line_segment([pos2(x, rect.min.y + 29.0), pos2(x + gw, rect.min.y + 29.0)], Stroke::new(2.0, t.tab_text_active));
        }
        if resp.clicked() {
            app.set_mode(m);
        }
        x += gw + 24.0;
    }
    x
}

#[cfg(test)]
mod tests {
    #[test]
    fn workspace_name_uppercasing_is_turkish_aware() {
        crate::i18n::set_current(crate::i18n::Language::Tr);
        assert_eq!(crate::i18n::to_uppercase("Birleştirme"), "BİRLEŞTİRME");
        assert_eq!(crate::i18n::to_uppercase("Altyazılar ve Grafikler"), "ALTYAZILAR VE GRAFİKLER");
        crate::i18n::set_current(crate::i18n::Language::En);
        assert_eq!(crate::i18n::to_uppercase("Birleştirme"), "BIRLEŞTIRME");
    }
}
