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

const RIGHT_MARGIN: f32 = 14.0;
const ICON_SIZE: f32 = 28.0;
const ICON_PITCH: f32 = 38.0;
const ICON_COUNT: usize = 7;
const MENU_GAP: f32 = 12.0;
const DISCORD_GAP: f32 = 14.0;
const DISCORD_GAP_COMPACT: f32 = 10.0;
const DISCORD_ICON_ONLY_W: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiscordMode {
    Full,
    IconOnly,
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct RightClusterPlan {
    icons_shown: usize,
    show_ws_name: bool,
    discord: DiscordMode,
    cluster_left: f32,
}

struct ClusterBudget {
    menu_left: f32,
    right_edge: f32,
    ws_text_w: f32,
    discord_full_w: f32,
    menus_full_w: f32,
    menus_min_w: f32,
    show_menu_bar: bool,
}

/// Left edge of the leftmost button when `count` right-side icon buttons are drawn from `right_edge`.
fn icons_left(right_edge: f32, count: usize) -> f32 {
    if count == 0 { right_edge } else { right_edge - (count - 1) as f32 * ICON_PITCH - ICON_SIZE }
}

/// Decides how much of the right-hand cluster (Discord label, workspace name, and on very narrow
/// or high-zoom headers, secondary quick-action icons) stays visible so the in-window menu bar
/// never collides with it and the `"»"` overflow button always keeps a usable slot (#4891).
fn plan_right_cluster(b: ClusterBudget) -> RightClusterPlan {
    let ws_icon_left = icons_left(b.right_edge, ICON_COUNT);
    let full_left = ws_icon_left - b.ws_text_w - DISCORD_GAP - b.discord_full_w;
    if !b.show_menu_bar || full_left - MENU_GAP - b.menu_left >= b.menus_full_w {
        return RightClusterPlan { icons_shown: ICON_COUNT, show_ws_name: true, discord: DiscordMode::Full, cluster_left: full_left };
    }
    let icon_only_left = ws_icon_left - b.ws_text_w - DISCORD_GAP - DISCORD_ICON_ONLY_W;
    if icon_only_left - MENU_GAP - b.menu_left >= b.menus_full_w {
        return RightClusterPlan { icons_shown: ICON_COUNT, show_ws_name: true, discord: DiscordMode::IconOnly, cluster_left: icon_only_left };
    }
    let no_ws_left = ws_icon_left - DISCORD_GAP_COMPACT - DISCORD_ICON_ONLY_W;
    if no_ws_left - MENU_GAP - b.menu_left >= b.menus_min_w {
        return RightClusterPlan { icons_shown: ICON_COUNT, show_ws_name: false, discord: DiscordMode::IconOnly, cluster_left: no_ws_left };
    }
    let min_cluster_left = b.menu_left + b.menus_min_w + MENU_GAP;
    let icons_shown = (1..=ICON_COUNT).rev().find(|&n| icons_left(b.right_edge, n) >= min_cluster_left).unwrap_or(0);
    let cluster_left = icons_left(b.right_edge, icons_shown).max(min_cluster_left);
    RightClusterPlan { icons_shown, show_ws_name: false, discord: DiscordMode::Hidden, cluster_left }
}

/// Draws up to `icons_shown` right-side quick-action buttons from right to left. Returns the
/// Workspaces button response (present when all `ICON_COUNT` buttons fit) and the remaining `rx`.
fn draw_right_icons(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, icons_shown: usize) -> (Option<egui::Response>, f32) {
    let t = app.tokens;
    let mut rx = rect.max.x - RIGHT_MARGIN;
    let mut btn = |ui: &mut egui::Ui, icon: Icon, id: &str, tip: &str, app: &mut FilmcraftApp| -> egui::Response {
        let r = Rect::from_center_size(pos2(rx - ICON_SIZE / 2.0, rect.center().y), vec2(ICON_SIZE, ICON_SIZE));
        rx -= ICON_PITCH;
        let resp = ui.interact(r, egui::Id::unique(("hdr", id)), Sense::click()).on_hover_text(tip);
        app.auto.add(&format!("header.{id}"), r, tip);
        if resp.hovered() {
            ui.painter().rect_filled(r, 4.0, t.hover);
        }
        icons::paint(ui.painter(), r.shrink(6.0), icon, if resp.hovered() { t.text } else { t.text_dim });
        resp
    };
    if icons_shown > 0 && btn(ui, Icon::Fullscreen, "fullscreen", tl!("Full screen"), app).clicked() {
        let fs = ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
    }
    if icons_shown > 1 && btn(ui, Icon::Speaker, "volume", tl!("Volume"), app).clicked() {
        app.ui.status = tl!("Master volume: use the Audio Track Mixer").into();
    }
    if icons_shown > 2 && btn(ui, Icon::Search, "search", tl!("Search"), app).clicked() {
        app.show_panel(crate::dock::PanelKind::Effects);
    }
    if icons_shown > 3 && btn(ui, Icon::Bell, "notifications", tl!("Progress"), app).clicked() {
        app.set_mode(Mode::Export);
    }
    // Quick Export: a popup with File Name & Location, a preset list and Export (Premiere 26)
    let qx = rect.max.x - RIGHT_MARGIN - 4.0 * ICON_PITCH; // the fifth button from the right
    if icons_shown > 4 && btn(ui, Icon::Export, "quickExport", tl!("Quick Export"), app).clicked() {
        app.ui.export.quick_open = !app.ui.export.quick_open;
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("quick-export-toggled"), true));
    }
    crate::panels::export_mode::quick_export(app, ui.ctx(), pos2(qx - 340.0, rect.max.y + 4.0));
    // Appearance Mode: click for the next one (Auto, Light, Dark); the icon shows the current one.
    if icons_shown > 5 {
        let (icon, mode) = match app.session.prefs.appearance.appearance_mode.as_str() {
            "auto" => (Icon::Monitor, tl!("Sync with system")),
            "light" => (Icon::Sun, tl!("Light")),
            _ => (Icon::Moon, tl!("Dark")),
        };
        let tip = format!("{}: {mode}", tl!("Appearance Mode"));
        let appearance = btn(ui, icon, "appearance", &tip, app);
        appearance.context_menu(|ui| crate::panels::settings::appearance_context_menu(app, ui));
        if appearance.clicked() {
            crate::panels::settings::cycle_appearance(app, ui.ctx());
        }
    }
    let ws_resp = (icons_shown > 6).then(|| btn(ui, Icon::Workspaces, "workspaces", tl!("Workspaces"), app));
    (ws_resp, rx)
}

fn draw_discord(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, anchor_right: f32, mode: DiscordMode, label_galley: std::sync::Arc<egui::Galley>) {
    let t = app.tokens;
    let w = match mode {
        DiscordMode::Full => label_galley.size().x + 34.0,
        DiscordMode::IconOnly => DISCORD_ICON_ONLY_W,
        DiscordMode::Hidden => return,
    };
    let r = Rect::from_min_size(pos2(anchor_right - w, rect.center().y - 12.0), vec2(w, 24.0));
    let resp = ui.interact(r, egui::Id::unique("hdr-discord"), Sense::click()).on_hover_text(tl!("Join the ArtCraft Discord (discord.gg/artcraft)"));
    app.auto.add("header.discord", r, "Join the ArtCraft Discord");
    ui.painter().rect_filled(r, 12.0, if resp.hovered() { t.accent_hover } else { t.accent });
    match mode {
        DiscordMode::Full => {
            icons::paint(ui.painter(), Rect::from_center_size(pos2(r.min.x + 14.0, r.center().y), vec2(14.0, 14.0)), Icon::Chat, Color32::WHITE);
            ui.painter().galley(pos2(r.min.x + 25.0, r.center().y - label_galley.size().y / 2.0), label_galley, Color32::WHITE);
        }
        DiscordMode::IconOnly => {
            icons::paint(ui.painter(), Rect::from_center_size(r.center(), vec2(14.0, 14.0)), Icon::Chat, Color32::WHITE);
        }
        DiscordMode::Hidden => {}
    }
    if resp.clicked() {
        crate::links::open(app, ui.ctx(), crate::links::DISCORD);
    }
}

fn draw_document_title(p: &egui::Painter, t: &Tokens, rect: Rect, left_end: f32, cluster_left: f32, title: String) {
    // Localized menus and user titles can be wider than English. Use the actual gap.
    let left = left_end + MENU_GAP;
    let right = cluster_left - MENU_GAP;
    if right <= left + 40.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(title, Tokens::ui(14.0), t.tab_text_active);
    job.wrap.max_width = right - left;
    job.wrap.max_rows = 1;
    let galley = p.layout_job(job);
    let half = galley.size().x / 2.0;
    let center = if rect.center().x - half >= left && rect.center().x + half <= right { rect.center().x } else { (left + right) / 2.0 };
    p.with_clip_rect(Rect::from_min_max(pos2(left, rect.min.y), pos2(right, rect.max.y))).galley(
        pos2(center - half, rect.center().y - galley.size().y / 2.0),
        galley,
        t.tab_text_active,
    );
}

fn show_workspaces_popup(app: &mut FilmcraftApp, ctx: &egui::Context, anchor: egui::Pos2, toggle_clicked: bool) {
    let popup_id = egui::Id::unique("workspaces-popup");
    if toggle_clicked {
        ctx.data_mut(|d| d.insert_temp(popup_id, true));
    }
    let open = ctx.data(|d| d.get_temp::<bool>(popup_id).unwrap_or(false));
    if !open {
        return;
    }
    let area = egui::Area::new(popup_id.with("area")).order(egui::Order::Foreground).fixed_pos(anchor).show(ctx, |ui| {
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
    if area.response.clicked_elsewhere() && !toggle_clicked {
        ctx.data_mut(|d| d.insert_temp(popup_id, false));
    }
}

const COMPACT_LEFT_MARGIN: f32 = 6.0;
const COMPACT_RIGHT_MARGIN: f32 = 4.0;
const COMPACT_HOME_GAP: f32 = 8.0;
const COMPACT_TAB_GAP: f32 = 10.0;
const COMPACT_MENU_PAD: f32 = 6.0;

/// Distributes `avail` across three mode-tab labels: tabs that fit within the fair share keep
/// their full width, while longer labels share the remaining space equally.
fn allocate_tab_widths(natural: [f32; 3], avail: f32) -> [f32; 3] {
    let total = natural[0] + natural[1] + natural[2];
    if total <= avail {
        return natural;
    }
    let mut rem = avail.max(0.0);
    let mut fixed = [false; 3];
    let mut out = [0.0; 3];
    for _ in 0..3 {
        let open = fixed.iter().filter(|f| !**f).count();
        if open == 0 {
            break;
        }
        let share = rem / open as f32;
        let mut locked_any = false;
        for i in 0..3 {
            if !fixed[i] && natural[i] <= share {
                out[i] = natural[i];
                rem = (rem - natural[i]).max(0.0);
                fixed[i] = true;
                locked_any = true;
            }
        }
        if !locked_any {
            for i in 0..3 {
                if !fixed[i] {
                    out[i] = share;
                }
            }
            break;
        }
    }
    out
}

/// Draws Home and the three mode tabs (Import / Edit / Export). When the viewport is too narrow
/// for the normal left controls plus the `"»"` overflow menu (e.g. German at 300% UI zoom),
/// tightens spacing and truncates long tab labels so the overflow slot stays inside the viewport.
/// Returns `(left_end, menu_left)`.
fn draw_left_controls(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, menus_min_w: f32) -> (f32, f32) {
    let t = app.tokens;
    let p = ui.painter().clone();
    let tabs = [(Mode::Import, "Import", tl!("Import")), (Mode::Edit, "Edit", tl!("Edit")), (Mode::Export, "Export", tl!("Export"))];
    let natural = [
        p.layout_no_wrap(tabs[0].2.to_string(), Tokens::ui(14.0), t.tab_text).size().x,
        p.layout_no_wrap(tabs[1].2.to_string(), Tokens::ui(14.0), t.tab_text).size().x,
        p.layout_no_wrap(tabs[2].2.to_string(), Tokens::ui(14.0), t.tab_text).size().x,
    ];
    let normal_lead = if app.integrated_titlebar { 104.0 } else { 14.0 };
    let normal_end = rect.min.x + normal_lead + 23.0 + 16.0 + natural[0] + natural[1] + natural[2] + 3.0 * 24.0;
    let compact = app.ui.show_menu_bar && normal_end + 6.0 + menus_min_w > rect.max.x - RIGHT_MARGIN;

    let lead = if compact && !app.integrated_titlebar { COMPACT_LEFT_MARGIN } else { normal_lead };
    let mut x = rect.min.x + lead;
    // Home
    let home = Rect::from_center_size(pos2(x + 10.0, rect.center().y), vec2(26.0, 26.0));
    let hresp = ui.interact(home, egui::Id::unique("hdr-home"), Sense::click()).on_hover_text(tl!("Home"));
    app.auto.add("header.home", home, "Home");
    if hresp.hovered() {
        p.rect_filled(home, 4.0, t.hover);
    }
    icons::paint(&p, home.shrink(5.0), Icon::Home, if hresp.hovered() { t.text } else { t.text_dim });
    if hresp.clicked() {
        app.ui.mode = Mode::Import;
    }
    x = home.max.x + if compact { COMPACT_HOME_GAP } else { 16.0 };

    let slot_left = (rect.max.x - COMPACT_RIGHT_MARGIN - menus_min_w).max(rect.min.x);
    let caps = if compact {
        let tabs_avail = (slot_left - COMPACT_MENU_PAD - x - 2.0 * COMPACT_TAB_GAP).max(0.0);
        Some(allocate_tab_widths(natural, tabs_avail))
    } else {
        None
    };

    // Mode tabs (14 pt; active = primary text with a 2 pt underline under the label)
    for (i, (m, label, shown)) in tabs.into_iter().enumerate() {
        let active = app.ui.mode == m;
        let col_base = if active { t.tab_text_active } else { t.tab_text };
        let cap = caps.map(|c| c[i]);
        let truncated = cap.is_some_and(|w| w + 0.5 < natural[i]);
        let galley = if let Some(max_w) = cap.filter(|_| truncated) {
            let mut job = egui::text::LayoutJob::simple_singleline(shown.to_string(), Tokens::ui(14.0), col_base);
            job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.max(1.0));
            p.layout_job(job)
        } else {
            p.layout_no_wrap(shown.to_string(), Tokens::ui(14.0), col_base)
        };
        let gw = cap.map_or(galley.size().x, |w| galley.size().x.min(w));
        let pad_x = if compact { 4.0 } else { 6.0 };
        let r = Rect::from_min_size(pos2(x - pad_x, rect.min.y + 6.0), vec2(gw + pad_x * 2.0, rect.height() - 12.0));
        let mut resp = ui.interact(r, egui::Id::unique(("mode", label)), Sense::click());
        if truncated {
            resp = resp.on_hover_text(shown);
        }
        app.auto.add(&format!("header.mode.{}", label.to_ascii_lowercase()), r, label);
        let col = if active || resp.hovered() { t.tab_text_active } else { t.tab_text };
        let clip = Rect::from_min_max(pos2(x, rect.min.y), pos2(x + gw, rect.max.y)).intersect(rect);
        p.with_clip_rect(clip).galley_with_override_text_color(pos2(x, rect.center().y - galley.size().y / 2.0), galley, col);
        if active {
            p.line_segment([pos2(x, rect.min.y + 29.0), pos2(x + gw, rect.min.y + 29.0)], Stroke::new(2.0, t.tab_text_active));
        }
        if resp.clicked() {
            app.set_mode(m);
        }
        if compact {
            x += gw + if i < 2 { COMPACT_TAB_GAP } else { 0.0 };
        } else {
            x += gw + 24.0;
        }
    }
    let menu_left = if compact { (x + COMPACT_MENU_PAD).min(slot_left) } else { x + 6.0 };
    (x, menu_left)
}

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

    let (menus_full_w, menus_min_w) = if app.ui.show_menu_bar { crate::menus::menu_bar_widths(app, ui) } else { (0.0, 0.0) };
    let (mut left_end, menu_left) = draw_left_controls(app, ui, rect, menus_min_w);

    // Measure the right-hand cluster first so the menu bar is bounded to the space before it.
    let ws = crate::i18n::to_uppercase(crate::i18n::t(&app.ui.workspace));
    let wg = p.layout_no_wrap(ws.clone(), Tokens::ui(11.0), t.text_dim);
    let discord_galley = p.layout_no_wrap("Discord".to_string(), Tokens::ui(12.0), Color32::WHITE);
    let right_edge = rect.max.x - RIGHT_MARGIN;
    let ws_icon_left = icons_left(right_edge, ICON_COUNT);
    let plan = plan_right_cluster(ClusterBudget {
        menu_left,
        right_edge,
        ws_text_w: wg.size().x,
        discord_full_w: discord_galley.size().x + 34.0,
        menus_full_w,
        menus_min_w,
        show_menu_bar: app.ui.show_menu_bar,
    });

    // In-window menus when there is no native menu bar.
    if app.ui.show_menu_bar {
        let right_limit =
            if plan.icons_shown > 0 { (plan.cluster_left - MENU_GAP).min(rect.max.x - COMPACT_RIGHT_MARGIN) } else { rect.max.x - COMPACT_RIGHT_MARGIN };
        let menu_max_x = right_limit.max(menu_left);
        let menu_rect = Rect::from_min_max(pos2(menu_left, rect.min.y + 7.0), pos2(menu_max_x, rect.max.y - 7.0));
        let mut mu = ui.new_child(egui::UiBuilder::new().max_rect(menu_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
        mu.set_clip_rect(menu_rect.intersect(ui.clip_rect()));
        mu.style_mut().visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        mu.style_mut().visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        mu.style_mut().visuals.override_text_color = Some(t.text_dim);
        left_end = crate::menus::menu_bar_bounded(app, &mut mu).min(menu_max_x);
    }
    // Document title, centred
    let title = if app.session.is_dirty() { tlf!("{name} - Edited", name = app.session.project.name) } else { app.session.project.name.clone() };
    // Right cluster: icons at ~38 pt pitch, then workspace name in caps.
    let (ws_resp, rx) = draw_right_icons(app, ui, rect, plan.icons_shown);
    // workspace name (caps)
    let (ws_name_clicked, discord_anchor_right, popup_x) = if plan.show_ws_name {
        let wr = Rect::from_min_size(pos2(rx - wg.size().x + 10.0, rect.center().y - 10.0), vec2(wg.size().x + 8.0, 20.0));
        let wresp = ui.interact(wr, egui::Id::unique("hdr-ws-name"), Sense::click());
        app.auto.add("header.workspaceName", wr, &ws);
        p.galley_with_override_text_color(pos2(wr.min.x + 4.0, rect.center().y - wg.size().y / 2.0), wg, if wresp.hovered() { t.text } else { t.text_dim });
        (wresp.clicked(), wr.min.x - DISCORD_GAP, wr.min.x)
    } else {
        let anchor_x = ws_resp.as_ref().map_or(rect.max.x - 224.0, |r| r.rect.max.x - 220.0).max(rect.min.x + 4.0);
        (false, ws_icon_left - DISCORD_GAP_COMPACT, anchor_x)
    };
    // Community: a labelled Discord button, compacting to icon-only on narrow windows.
    draw_discord(app, ui, rect, discord_anchor_right, plan.discord, discord_galley);
    draw_document_title(&p, &t, rect, left_end, plan.cluster_left, title);
    let ws_clicked = ws_resp.as_ref().is_some_and(egui::Response::clicked);
    show_workspaces_popup(app, ui.ctx(), pos2(popup_x, rect.max.y + 4.0), ws_clicked || ws_name_clicked);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_name_uppercasing_is_turkish_aware() {
        crate::i18n::set_current(crate::i18n::Language::Tr);
        assert_eq!(crate::i18n::to_uppercase("Birleştirme"), "BİRLEŞTİRME");
        assert_eq!(crate::i18n::to_uppercase("Altyazılar ve Grafikler"), "ALTYAZILAR VE GRAFİKLER");
        crate::i18n::set_current(crate::i18n::Language::En);
        assert_eq!(crate::i18n::to_uppercase("Birleştirme"), "BIRLEŞTIRME");
    }

    #[test]
    fn right_cluster_degrades_in_order_as_window_narrows() {
        let budget = |window_w: f32, show_menu_bar: bool| ClusterBudget {
            menu_left: 220.0,
            right_edge: window_w - RIGHT_MARGIN,
            ws_text_w: 50.0,
            discord_full_w: 80.0,
            menus_full_w: 500.0,
            menus_min_w: 30.0,
            show_menu_bar,
        };
        // Wide window: everything shown.
        let wide = plan_right_cluster(budget(1600.0, true));
        assert_eq!(wide.icons_shown, ICON_COUNT);
        assert!(wide.show_ws_name);
        assert_eq!(wide.discord, DiscordMode::Full);
        // Medium window: Discord compacts to icon-only so all menus still fit.
        let medium = plan_right_cluster(budget(1100.0, true));
        assert_eq!(medium.icons_shown, ICON_COUNT);
        assert!(medium.show_ws_name);
        assert_eq!(medium.discord, DiscordMode::IconOnly);
        // Narrow window: workspace name also hides so menus get maximum space before overflow.
        let narrow = plan_right_cluster(budget(900.0, true));
        assert_eq!(narrow.icons_shown, ICON_COUNT);
        assert!(!narrow.show_ws_name);
        assert_eq!(narrow.discord, DiscordMode::IconOnly);
        // Very narrow window (e.g. 250% UI zoom on a 900 pt window -> 360 pt header):
        // Discord and excess right icons drop so the overflow button keeps at least menus_min_w.
        let zoomed = plan_right_cluster(budget(360.0, true));
        assert!(zoomed.icons_shown < ICON_COUNT);
        assert!(!zoomed.show_ws_name);
        assert_eq!(zoomed.discord, DiscordMode::Hidden);
        assert!(zoomed.cluster_left - MENU_GAP - 220.0 >= 30.0);
        // macOS (native menu bar): right cluster stays full.
        let mac = plan_right_cluster(budget(900.0, false));
        assert_eq!(mac.icons_shown, ICON_COUNT);
        assert!(mac.show_ws_name);
        assert_eq!(mac.discord, DiscordMode::Full);
    }

    #[test]
    fn tab_width_allocation_preserves_short_labels_and_caps_long_ones() {
        assert_eq!(allocate_tab_widths([50.0, 40.0, 50.0], 200.0), [50.0, 40.0, 50.0]);
        // Short middle tab (30) stays intact while longer tabs split remaining 120 -> 60 each.
        let capped = allocate_tab_widths([80.0, 30.0, 80.0], 150.0);
        assert_eq!(capped, [60.0, 30.0, 60.0]);
        // All three exceed fair share (210 / 3 = 70).
        let equal = allocate_tab_widths([85.0, 80.0, 90.0], 210.0);
        assert_eq!(equal, [70.0, 70.0, 70.0]);
    }
}
