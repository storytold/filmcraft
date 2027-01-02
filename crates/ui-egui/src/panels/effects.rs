//! Effects panel: searchable folders, effects, transitions, and presets.

use crate::FilmcraftApp;
use craft::behavior::{DisplayOrder, IconId, ItemSource, SelectionChange, keyed};
use craft::theme::variant::Tone;
use craft::ui::contract::{Bind, CollectionEvent, LeastWidth, ListDrag, Props as _, Show as _, ShowCollection as _, ShowContainer as _, Sizing};
use craft::ui::layout_components::{Row as LayoutRow, Stack};
use craft::ui::list::{List, ListRow, RowInk, ThumbAspect, ThumbSize};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::IconSpec;
use craft::ui::text::TextField;
use craft::ui::tile_grid::{CardText, GridZoom, Tile, TileGrid};
use egui::{Rect, pos2};
use serde_json::json;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum RowKind {
    Folder(String, bool),
    Effect(String),
    Preset(String),
    Lumetri(String),
    Action(String),
}

pub(super) struct Row {
    kind: RowKind,
    label: String,
    depth: usize,
    open: Option<bool>,
    pub(super) tip: Option<String>,
    pub(super) accent: bool,
    /// Built-in rows pass through the interface catalog; user and imported preset names stay verbatim.
    pub(super) translate: bool,
    legacy: bool,
    transition: bool,
    badges: Vec<(&'static str, &'static str)>,
    /// The effect runs on the GPU: a gauge icon at the row's end, after the text badges.
    accelerated: bool,
    texture: Option<egui::TextureId>,
}
impl Row {
    pub(super) fn leaf(kind: RowKind, label: String, depth: usize) -> Self {
        Self {
            kind,
            label,
            depth,
            open: None,
            tip: None,
            accent: false,
            translate: true,
            legacy: false,
            transition: false,
            badges: Vec::new(),
            accelerated: false,
            texture: None,
        }
    }
    pub(super) fn folder(key: String, label: String, depth: usize, open: bool, preset: bool) -> Self {
        let mut row = Self::leaf(RowKind::Folder(key, preset), label, depth);
        row.open = Some(open);
        row
    }
    fn display_label(&self, show_english: bool) -> std::borrow::Cow<'_, str> {
        effect_display_label(&self.label, self.translate, self.legacy, show_english)
    }
    fn automation_key(&self) -> String {
        match &self.kind {
            // a folder inside Presets (`Presets/<path>`) keeps its own key; Presets itself is a top folder
            RowKind::Folder(key, true) if key.starts_with("Presets/") => format!("effects.presetFolder.{key}"),
            RowKind::Folder(key, _) => format!("effects.folder.{key}"),
            RowKind::Effect(key) => format!("effects.item.{key}"),
            RowKind::Preset(key) => format!("effects.preset.{key}"),
            RowKind::Lumetri(key) => format!("effects.lumetriPreset.{key}"),
            RowKind::Action(key) => format!("effects.{key}"),
        }
    }
}

pub(super) fn effect_display_label(label: &str, translate: bool, legacy: bool, show_english: bool) -> std::borrow::Cow<'_, str> {
    let marked = label.ends_with(" (Legacy)");
    let label = if translate { crate::i18n::display_name(label, show_english) } else { std::borrow::Cow::Borrowed(label) };
    if legacy && !marked { std::borrow::Cow::Owned(format!("{label} ({})", crate::i18n::t("Legacy"))) } else { label }
}

struct TreeRows<'a>(&'a [Row], bool);
impl DisplayOrder<RowKind> for TreeRows<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> RowKind {
        self.0[at].kind.clone()
    }
    fn depth(&self, at: usize) -> usize {
        self.0[at].depth
    }
    fn has_children(&self, at: usize) -> bool {
        self.0[at].open.is_some()
    }
    fn open(&self, at: usize) -> bool {
        self.0[at].open.unwrap_or(false)
    }
    fn text(&self, at: usize) -> Option<std::borrow::Cow<'_, str>> {
        Some(self.0[at].display_label(self.1))
    }
}
impl ItemSource<RowKind> for TreeRows<'_> {}

pub(super) fn is_open(app: &FilmcraftApp, key: &str, filter: &str) -> bool {
    !filter.is_empty() || app.ui.expanded_fx.iter().any(|saved| folder_key_matches(saved, key))
}

fn rows(app: &mut FilmcraftApp, ctx: &egui::Context, filter: &str) -> Vec<Row> {
    use filmcraft_render::lumetri_presets as lp;
    let mut rows = Vec::new();
    let show_english = app.session.prefs.general.show_english_labels;
    let defs = filmcraft_project::effect_defs();
    for &top in filmcraft_project::vtransition::EFFECT_TOP_FOLDERS {
        // the audio plug-ins on this computer follow the built-in audio effects
        if top == "Audio Transitions" {
            rows.extend(plugin_rows(app, filter));
        }
        if top == "Presets" {
            let matching = app.session.presets.all().iter().any(|p| super::presets::matches_preset(p, filter, show_english));
            if !filter.is_empty() && !matching {
                continue;
            }
            let open = is_open(app, top, filter);
            rows.push(Row::folder(top.into(), top.into(), 0, open, true));
            if open {
                rows.extend(super::presets::preset_rows(app, filter));
            }
            continue;
        }
        if top == filmcraft_project::vtransition::COLOR_PRESETS_FOLDER_KEY {
            let presets: Vec<_> = lp::presets()
                .into_iter()
                .filter(|p| {
                    crate::i18n::matches_query(p.name, filter) || crate::i18n::matches_query(&effect_display_label(p.name, true, false, show_english), filter)
                })
                .collect();
            if !filter.is_empty() && presets.is_empty() {
                continue;
            }
            let open = is_open(app, top, filter);
            rows.push(Row::folder(top.into(), filmcraft_project::vtransition::effect_folder_label(top).into(), 0, open, false));
            if !open {
                continue;
            }
            for folder in lp::FOLDERS {
                let items: Vec<_> = presets.iter().filter(|p| p.folder == folder).collect();
                if items.is_empty() {
                    continue;
                }
                let key = format!("{top}/{folder}");
                let open = is_open(app, &key, filter);
                rows.push(Row::folder(key, folder.to_string(), 1, open, false));
                if open {
                    for preset in items {
                        let mut row = Row::leaf(RowKind::Lumetri(preset.name.into()), preset.name.into(), 2);
                        row.tip = Some(preset.description.into());
                        row.texture = Some(preset_texture(app, ctx, preset, 64));
                        rows.push(row);
                    }
                }
            }
            continue;
        }
        let mut items: Vec<_> = defs.iter().filter(|d| d.category.first() == Some(&top) && matches_effect(d, filter, show_english)).collect();
        if top == "Video Effects" || top == "Legacy" {
            items.sort_by_key(|d| (d.category.get(1) == Some(&"Obsolete"), d.category.get(1).copied().unwrap_or(""), d.name.to_ascii_lowercase()));
        }
        if !filter.is_empty() && items.is_empty() {
            continue;
        }
        let open = is_open(app, top, filter);
        rows.push(Row::folder(top.into(), filmcraft_project::vtransition::effect_folder_label(top).into(), 0, open, false));
        if !open {
            continue;
        }
        let mut subs = Vec::new();
        for d in &items {
            let sub = d.category.get(1).copied().unwrap_or("");
            if !subs.contains(&sub) {
                subs.push(sub);
            }
        }
        subs.sort_by_key(|s| s.is_empty());
        for sub in subs {
            if !sub.is_empty() {
                let key = format!("{top}/{sub}");
                let open = is_open(app, &key, filter);
                rows.push(Row::folder(key, sub.into(), 1, open, false));
                if !open {
                    continue;
                }
            }
            for d in items.iter().filter(|d| d.category.get(1).copied().unwrap_or("") == sub) {
                let mut row = Row::leaf(RowKind::Effect(d.id.into()), d.name.into(), if sub.is_empty() { 1 } else { 2 });
                row.legacy = d.category.first() == Some(&"Legacy");
                row.transition = matches!(d.kind, filmcraft_project::EffectKind::VideoTransition | filmcraft_project::EffectKind::AudioTransition);
                for (on, text, name) in [(d.yuv, "YUV", "YUV"), (d.float32, "32", "32-bit")] {
                    if on {
                        row.badges.push((text, name));
                    }
                }
                row.accelerated = d.accelerated;
                rows.push(row);
            }
        }
    }
    rows
}

/// The Audio Plug-ins folder: one sub-folder per format with the effects found in it, and a row
/// that scans the plug-in folders again. Absent where plug-ins cannot be hosted (the web build).
fn plugin_rows(app: &FilmcraftApp, filter: &str) -> Vec<Row> {
    use filmcraft_project::plugin::{FOLDER, PluginDescriptor};
    let mut rows = Vec::new();
    let formats = filmcraft_engine::audio_plugins::formats();
    if formats.is_empty() {
        return rows;
    }
    let matches = |d: &PluginDescriptor| crate::i18n::matches_query(&d.name, filter) || crate::i18n::matches_query(&d.vendor, filter);
    let found: Vec<PluginDescriptor> = filmcraft_project::plugin::scanned().into_iter().filter(|d| matches(d)).collect();
    if !filter.is_empty() && found.is_empty() {
        return rows;
    }
    let open = is_open(app, FOLDER, filter);
    rows.push(Row::folder(FOLDER.into(), FOLDER.into(), 0, open, false));
    if !open {
        return rows;
    }
    for format in formats {
        let items: Vec<&PluginDescriptor> = found.iter().filter(|d| d.format == format).collect();
        if items.is_empty() {
            continue;
        }
        let key = format!("{FOLDER}/{}", format.name());
        let open = is_open(app, &key, filter);
        let mut folder = Row::folder(key, format.name().into(), 1, open, false);
        folder.translate = false;
        rows.push(folder);
        if !open {
            continue;
        }
        for d in items {
            let mut row = Row::leaf(RowKind::Effect(d.effect_id()), d.name.clone(), 2);
            row.translate = false;
            row.tip = Some(if d.vendor.is_empty() { d.path.clone() } else { format!("{} — {}", d.vendor, d.path) });
            rows.push(row);
        }
    }
    if filter.is_empty() {
        let label = if filmcraft_engine::audio_plugins::scanning() {
            "Scanning Plug-in Folders…"
        } else if found.is_empty() {
            "No plug-ins found: Rescan Plug-in Folders"
        } else {
            "Rescan Plug-in Folders"
        };
        rows.push(Row::leaf(RowKind::Action(PLUGIN_RESCAN.into()), label.into(), 1));
    }
    rows
}

/// The Audio Plug-ins folder's rescan row runs this command.
const PLUGIN_RESCAN: &str = "plugins.scan";

/// Rescans the plug-in folders on a background job (the Rescan row and Settings' Rescan button):
/// the window keeps drawing, the status line says what is happening, and the lists update when
/// the scan publishes ([`poll_plugin_scan`]).
pub(crate) fn rescan_plugins(app: &mut FilmcraftApp) {
    if filmcraft_engine::audio_plugins::scanning() {
        app.ui.status = tl!("The plug-in folders are being scanned already.").to_string();
        return;
    }
    match app.session.execute(PLUGIN_RESCAN, json!({"background": true})) {
        Ok(v) => {
            app.ui.plugin_scan_job = v["job"].as_u64();
            app.ui.status = tl!("Scanning the audio plug-in folders…").to_string();
        }
        Err(e) => app.ui.status = e.to_string(),
    }
}

/// After the panels in every pass: when the scan a Rescan button started has ended, says what it
/// found (or why it failed), and keeps the window drawing while it runs.
pub(crate) fn poll_plugin_scan(app: &mut FilmcraftApp, ctx: &egui::Context) {
    // any scan (the one at startup too, which has no job here): the Audio Plug-ins folder says
    // it is scanning until a pass draws it again after the scan ended
    if filmcraft_engine::audio_plugins::scanning() {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
    let Some(id) = app.ui.plugin_scan_job else { return };
    let Some(job) = app.session.jobs.iter().find(|j| j.id == id) else {
        app.ui.plugin_scan_job = None;
        return;
    };
    let progress = &job.progress;
    if !progress.finished.load(std::sync::atomic::Ordering::Acquire) {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
        return;
    }
    let error = progress.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    // a cancelled scan leaves the previous list: it found nothing to report
    let cancelled = matches!(job.result.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref(), Some(Err(_)));
    app.ui.status = match error {
        Some(e) => tlf!("The plug-in scan failed: {error}", error = e),
        None if cancelled => tl!("The plug-in scan was cancelled; the plug-in list is unchanged.").to_string(),
        None => 'own: {
            // this job's own result (another scan may have finished since); when it is no longer
            // kept, the job's own closing line, never another scan's result
            let Some(scan) = filmcraft_engine::audio_plugins::take_job_scan(progress) else {
                break 'own progress.status.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            };
            let found = match scan.failures.len() {
                0 => tlf!("Audio plug-ins found: {n}.", n = scan.plugins.len()),
                failed => tlf!("Audio plug-ins found: {n}; {failed} plug-in file(s) could not be read.", n = scan.plugins.len(), failed),
            };
            match scan.save_error {
                Some(e) => format!("{found} {}", tlf!("The list was not saved ({error}): the next start without a scan uses the previous one.", error = e)),
                None => found,
            }
        }
    };
    app.ui.plugin_scan_job = None;
    // the status bar may have been drawn already this pass: draw again so the message shows
    ctx.request_repaint();
}

fn payload(kind: &RowKind) -> Option<crate::drag::DragPayload> {
    match kind {
        RowKind::Effect(id) => Some(crate::drag::DragPayload::Effect(id.clone())),
        RowKind::Preset(name) => Some(crate::drag::DragPayload::Effect(format!("preset:{name}"))),
        RowKind::Lumetri(name) => Some(crate::drag::DragPayload::Effect(format!("{}{name}", crate::drag::LUMETRI_PRESET_PREFIX))),
        _ => None,
    }
}

fn activate(app: &mut FilmcraftApp, ctx: &egui::Context, kind: &RowKind) {
    let command = match kind {
        RowKind::Effect(id) => Some(("effects.apply", json!({"effect": id}))),
        RowKind::Lumetri(name) => Some(("lumetri.applyPreset", json!({"name": name}))),
        RowKind::Preset(name) => {
            super::presets::run(app, ctx, "presets.apply", name);
            None
        }
        RowKind::Action(cmd) if cmd == PLUGIN_RESCAN => {
            rescan_plugins(app);
            None
        }
        RowKind::Action(cmd) => {
            super::presets::run(app, ctx, cmd, "");
            None
        }
        _ => None,
    };
    if let Some((cmd, args)) = command
        && let Err(e) = app.session.execute(cmd, args)
    {
        app.ui.status = e.to_string();
    }
}

fn menu_item(ui: &mut egui::Ui, action: &mut Option<(&'static str, String)>, label: &str, key: &str, cmd: &'static str, name: &str) {
    if MenuItem::new(label.to_string()).automation_key(key.to_string()).show(ui).ran {
        *action = Some((cmd, name.to_string()));
    }
}

fn menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, response: &egui::Response, kind: &RowKind, transition: bool) {
    let mut action: Option<(&str, String)> = None;
    Menu::context(tl!("Effects menu"), response).show(ui, |ui, _| match kind {
        RowKind::Effect(id) if transition => {
            menu_item(ui, &mut action, tl!("Set as Default Transition"), "effects.itemMenu.setDefaultTransition", "effects.setDefaultTransition", id)
        }
        RowKind::Lumetri(name) => menu_item(ui, &mut action, tl!("Apply to Selected Clips"), "effects.presetMenu.apply", "lumetri.applyPreset", name),
        RowKind::Preset(name) => {
            menu_item(ui, &mut action, tl!("Apply to Selected Clips"), "effects.presetMenu.apply", "presets.apply", name);
            let source = app.session.presets.source_of(name).map(str::to_owned);
            let builtin = app.session.presets.all().iter().find(|p| p.name == *name).is_some_and(|p| p.builtin);
            if let Some(path) = &source {
                MenuItem::heading(format!("{} {path}", tl!("From preset file:"))).show(ui);
            }
            if !builtin && source.is_none() {
                menu_item(ui, &mut action, tl!("Delete Preset"), "effects.presetMenu.delete", "presets.delete", name);
            }
            menu_item(ui, &mut action, tl!("Export Preset…"), "effects.presetMenu.export", "presets.export", name);
            menu_item(ui, &mut action, tl!("Open Presets Folder"), "effects.presetMenu.open", "presets.revealFolder", "");
            menu_item(ui, &mut action, tl!("Import Presets…"), "effects.presetMenu.import", "presets.import", "");
            menu_item(ui, &mut action, tl!("Scan Presets Folder"), "effects.presetMenu.scan", "presets.scan", "");
        }
        RowKind::Folder(_, true) => {
            menu_item(ui, &mut action, tl!("Import Presets…"), "effects.presetMenu.import", "presets.import", "");
            menu_item(ui, &mut action, tl!("Open Presets Folder"), "effects.presetMenu.open", "presets.revealFolder", "");
            menu_item(ui, &mut action, tl!("Scan Presets Folder"), "effects.presetMenu.scan", "presets.scan", "");
        }
        _ => {}
    });
    if let Some((cmd, name)) = action {
        if cmd.starts_with("presets.") {
            super::presets::run(app, ui.ctx(), cmd, &name);
        } else {
            let args = if cmd == "effects.setDefaultTransition" { json!({"effect": name}) } else { json!({"name": name}) };
            if let Err(e) = app.session.execute(cmd, args) {
                app.ui.status = e.to_string();
            }
        }
    }
}

fn set_folder_open(app: &mut FilmcraftApp, key: &str, open: bool) {
    let was_open = app.ui.expanded_fx.iter().any(|saved| folder_key_matches(saved, key));
    if open == was_open {
        return;
    }
    app.ui.expanded_fx.retain(|saved| !folder_key_matches(saved, key));
    if !open {
        return;
    }
    app.ui.expanded_fx.push(key.to_owned());
    if key == "Presets" {
        match app.session.execute("presets.scan", json!({})) {
            Ok(v) => {
                let imported = v["imported"].as_u64().unwrap_or(0);
                let removed = v["removed"].as_u64().unwrap_or(0);
                if imported > 0 || removed > 0 {
                    app.ui.status = tlf!("Preset library updated: {imported} loaded, {removed} removed", imported = imported, removed = removed);
                } else if let Some(e) = v["errors"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                    app.ui.status = e.to_string();
                }
            }
            Err(e) => app.ui.status = e.to_string(),
        }
    }
    let prefix = format!("{}/", filmcraft_project::vtransition::COLOR_PRESETS_FOLDER_KEY);
    if let Some(folder) = key.strip_prefix(&prefix) {
        app.ui.lumetri_grid_folder = Some(folder.to_string());
    }
}

fn pick_row(app: &mut FilmcraftApp, ctx: &egui::Context, key: &RowKind, filter: &str) {
    match key {
        RowKind::Action(cmd) if cmd == PLUGIN_RESCAN => rescan_plugins(app),
        RowKind::Action(cmd) => super::presets::run(app, ctx, cmd, ""),
        RowKind::Folder(key, _) if filter.is_empty() => set_folder_open(app, key, !is_open(app, key, filter)),
        _ => {}
    }
}

/// The width above which the Color Grading preset grid shows beside the tree.
const WIDE_PANEL: f32 = 640.0;

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, _rect: Rect) {
    Stack::new().fill().show(ui, |ui, _| {
        // Production's search spans the panel and says what it searches while it is empty.
        let mut search = TextField::search(tl!("Search effects"), Bind::bound(&mut app.ui.effects_search))
            .placeholder(tl!("Search effects"))
            .sizing(Sizing::FillWidth)
            .automation_key("effects.search");
        // Select Find Box (Shift+F) focuses it by this key
        if let Some(key) = crate::panels::keyboard::find_key(crate::dock::PanelKind::Effects) {
            search = search.doc_key(key);
        }
        search.show(ui);
        let filter = app.ui.effects_search.trim().to_string();
        // the tree fills the panel; a wide panel shows the open Color Grading folder's grid beside it, the tree a
        // fixed side pane and the grid the rest, as production's
        if ui.available_width() > WIDE_PANEL {
            LayoutRow::new().fill().show(ui, |ui, _| {
                Stack::new().width(LeastWidth::DockColumn).show(ui, |ui, _| list(app, ui, &filter));
                Stack::new().fill().show(ui, |ui, _| preset_grid(app, ui));
            });
        } else {
            list(app, ui, &filter);
        }
    });
}

fn list(app: &mut FilmcraftApp, ui: &mut egui::Ui, filter: &str) {
    let entries = rows(app, ui.ctx(), filter);
    let show_english = app.session.prefs.general.show_english_labels;
    let source = TreeRows(&entries, show_english);
    let out = List::new(tl!("Effects")).tree(true).automation_key("effects.list").drag_payload(|drag: &ListDrag<RowKind>| payload(&drag.grabbed)).show_items(
        ui,
        &source,
        &mut |_, cx| {
            let row = &entries[cx.at];
            let mut item = ListRow::new(row.display_label(show_english).into_owned()).depth(row.depth).automation_key(row.automation_key());
            if let Some(open) = row.open {
                item = item.group(open).icon(IconSpec::svg(IconId::new("folder")));
            }
            if matches!(row.kind, RowKind::Preset(_)) {
                item = item.icon(IconSpec::svg(IconId::new("sparkle_filled"))).tone(if row.accent { Tone::Accent } else { Tone::Neutral });
                if !row.accent {
                    item = item.ink(RowInk::Muted);
                }
            }
            if let RowKind::Action(cmd) = &row.kind {
                let glyph = if cmd == "presets.import" { "import" } else { "refresh" };
                item = item.icon(IconSpec::svg(IconId::new(glyph)));
            }
            if matches!(row.kind, RowKind::Effect(_)) {
                item = item.icon(if row.transition { IconSpec::initial("/") } else { IconSpec::svg(IconId::new("fx_boxed")) });
            }
            // Each capability is a small filled tag in the muted ink: `32` for 32-bit colour; GPU acceleration is an
            // icon, as no bundled font draws a bolt glyph.
            for (badge, name) in &row.badges {
                let name = crate::i18n::t(name).to_string();
                let tag = craft::ui::display::Badge::new(*badge)
                    .shape(craft::ui::display::BadgeShape::Tag)
                    .variant(craft::ui::style::Variant::look(craft::theme::variant::Emphasis::Filled, Tone::Neutral))
                    .muted()
                    .tooltip(name.clone())
                    .description(name);
                item = item.trailing_field(tag, |_| {});
            }
            if row.accelerated {
                item = item.trailing_icon(IconSpec::svg(IconId::new("gauge")), crate::i18n::t("Accelerated").to_string());
            }
            if let Some(tip) = &row.tip {
                let tip = if row.translate { crate::i18n::t(tip) } else { tip.as_str() };
                item = item.tooltip(tip.to_string());
            }
            if let Some(texture) = row.texture {
                item = item.thumb_aspect(ThumbSize::Small, ThumbAspect::new(16, 9), move |cx, rect| {
                    cx.picture(texture, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), 0.0)
                });
            }
            item
        },
    );
    if let Some(request) = &out.menu {
        let transition = entries.iter().find(|row| row.kind == request.key).is_some_and(|row| row.transition);
        menu(app, ui, &out.response, &request.key, transition);
    }
    // A folder toggles on one event: `Open` from its disclosure, and a click on its row, which either
    // selects the row alone (`Selection`) or finds it already selected alone (`Picked`).
    for event in super::without_key_moves(ui.ctx(), &out.shown, out.events) {
        match event {
            CollectionEvent::Open(change) if filter.is_empty() => {
                if let RowKind::Folder(key, _) = change.key {
                    set_folder_open(app, &key, change.open);
                }
            }
            CollectionEvent::Activate(key) => activate(app, ui.ctx(), &key),
            CollectionEvent::Selection { change: SelectionChange::Set(keys), .. } if keys.len() == 1 => {
                pick_row(app, ui.ctx(), &keys[0], filter);
            }
            CollectionEvent::Picked { key, .. } => pick_row(app, ui.ctx(), &key, filter),
            _ => {}
        }
    }
}

fn preset_grid(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let presets: Vec<_> =
        filmcraft_render::lumetri_presets::presets().into_iter().filter(|p| app.ui.lumetri_grid_folder.as_deref() == Some(p.folder)).collect();
    let textures: Vec<_> = presets.iter().map(|p| preset_texture(app, ui.ctx(), p, 160)).collect();
    let keys: Vec<String> = presets.iter().map(|p| p.name.to_string()).collect();
    let source = keyed(&keys, |key: &String| key.clone());
    let out = TileGrid::new(tl!("Color Grading Presets"))
        .automation_key("effects.presetGrid")
        .aspect(16.0 / 9.0)
        .zoom(GridZoom::Fixed(1.0))
        // production's preset cards: the picture on a raised card, its name under it at the reading start
        .card()
        .card_text(CardText::Library)
        .drag_payload(|drag: &ListDrag<String>| Some(crate::drag::DragPayload::Effect(format!("{}{}", crate::drag::LUMETRI_PRESET_PREFIX, drag.grabbed))))
        .show_items(ui, &source, &mut |_, cx| {
            let preset = &presets[cx.at];
            let texture = textures[cx.at];
            Tile::new(crate::i18n::display_name(preset.name, app.session.prefs.general.show_english_labels).into_owned())
                .automation_key(format!("effects.presetGrid.{}", preset.name))
                .tooltip(crate::i18n::t(preset.description).to_string())
                .thumb(ThumbAspect::new(16, 9), move |cx, rect| cx.picture(texture, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), 0.0))
        });
    if let Some(request) = &out.response.menu {
        menu(app, ui, &out.response.response, &RowKind::Lumetri(request.key.clone()), false);
    }
    for event in out.response.events {
        if let CollectionEvent::Activate(name) = event {
            activate(app, ui.ctx(), &RowKind::Lumetri(name));
        }
    }
}

/// Whether the Effects panel's search shows `d` for `filter`: its English name, the label its row
/// shows (in the interface language, with the English beside it when `show_english` is set), or a
/// search alias (`"Lumetri"` still finds Color Grading, `"Color Mixer"` finds Channel Mix,
/// `"Motion Tile"` finds Clone).
fn matches_effect(d: &filmcraft_project::EffectDef, filter: &str, show_english: bool) -> bool {
    let legacy = d.category.first() == Some(&"Legacy");
    let source_label = if legacy && !d.name.ends_with(" (Legacy)") { format!("{} (Legacy)", d.name) } else { d.name.to_string() };
    crate::i18n::matches_query(d.name, filter)
        || crate::i18n::matches_query(&source_label, filter)
        || crate::i18n::matches_query(&effect_display_label(d.name, true, legacy, show_english), filter)
        || filmcraft_project::search_aliases(d).iter().any(|alias| crate::i18n::matches_query(alias, filter))
}

fn folder_key_matches(saved: &str, key: &str) -> bool {
    if saved == key {
        return true;
    }
    let Some(tail) = key.strip_prefix(filmcraft_project::vtransition::COLOR_PRESETS_FOLDER_KEY) else { return false };
    (tail.is_empty() || tail.starts_with('/')) && ["Color Grade Presets", "Color Grading Presets"].iter().any(|alias| saved.strip_prefix(alias) == Some(tail))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// #1868: the search still finds Color Grading by the names it used to have, so someone who
    /// types "Lumetri" is not left with an empty panel.
    #[test]
    fn effects_search_finds_grading_by_its_old_names() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let host = craft::ui::runtime::windows::WindowHost::of(&ctx);
        host.keep_access_tree();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, 600.0));
        let shows = |app: &mut FilmcraftApp, query: &str| {
            app.ui.effects_search = query.to_string();
            for _ in 0..3 {
                // the preset thumbnails' uploads have no renderer here
                ctx.run_ui(egui::RawInput::default(), |ui| show(app, ui, rect)).textures_delta.clear();
            }
            host.access_tree_view(egui::ViewportId::ROOT).is_some_and(|tree| !tree.find_key("effects.item.lumetri").is_empty())
        };
        for query in ["Lumetri", "lumetri color", "LUMETRI", "Color Grade", "Color Grading"] {
            assert!(shows(&mut app, query), "query `{query}` must find Color Grading");
        }
        for query in ["Gaussian", "Ultra", "Scopes"] {
            assert!(!shows(&mut app, query), "query `{query}` must not show Color Grading");
        }
    }

    #[test]
    fn legacy_effect_names_are_searchable_and_accessible_without_changing_ids() {
        crate::i18n::in_english(|| {
            let ctx = egui::Context::default();
            crate::framework::install_headless(&ctx);
            let host = craft::ui::runtime::windows::WindowHost::of(&ctx);
            host.keep_access_tree();
            let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
            app.ui.expanded_fx = vec!["Legacy".into(), "Legacy/Video Effects".into(), "Legacy/Video Transitions".into()];
            let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(500.0, 800.0));
            let show_query = |app: &mut FilmcraftApp, query: &str| {
                app.ui.effects_search = query.to_string();
                for _ in 0..3 {
                    ctx.run_ui(egui::RawInput::default(), |ui| show(app, ui, rect)).textures_delta.clear();
                }
                host.access_tree_view(egui::ViewportId::ROOT).expect("access tree recorded")
            };
            let names = [
                ("alpha_glow", "Alpha Glow"),
                ("block_dissolve", "Block Dissolve"),
                ("camera_blur", "Camera Blur"),
                ("crop", "Crop"),
                ("edge_feather", "Edge Feather"),
                ("ramp", "Ramp"),
                ("replicate", "Replicate"),
                ("barn_doors", "Barn Doors"),
                ("center_split", "Center Split"),
                ("inset", "Inset"),
                ("iris_box", "Iris Box"),
                ("iris_cross", "Iris Cross"),
                ("iris_diamond", "Iris Diamond"),
                ("iris_round", "Iris Round"),
                ("non_additive_dissolve", "Non-Additive Dissolve"),
                ("wipe", "Wipe"),
            ];
            for (id, name) in names {
                let tree = show_query(&mut app, &format!("{name} (Legacy)"));
                let key = format!("effects.item.{id}");
                let nodes = tree.find_key(&key);
                assert_eq!(nodes.len(), 1, "saved effect id `{id}` must remain the picker key");
                let expected = format!("{name} (Legacy)");
                assert_eq!(tree.name_of(nodes[0]), Some(expected.as_str()));
            }
            let tree = show_query(&mut app, "Directional Blur (Legacy)");
            let marked = tree.find_key("effects.item.directional_blur_legacy");
            assert_eq!(marked.len(), 1);
            assert_eq!(tree.name_of(marked[0]), Some("Directional Blur (Legacy)"));
            let tree = show_query(&mut app, "Camera Blur (Legacy)");
            let camera_blur = tree.find_key("effects.item.camera_blur");
            assert_eq!(camera_blur.len(), 1, "the complete displayed label remains searchable");
            let french = crate::i18n::code_lang("fr").expect("French catalog is bundled");
            crate::i18n::set_lang(&ctx, french);
            let tree = show_query(&mut app, "Camera Blur");
            let camera_blur = tree.find_key("effects.item.camera_blur");
            assert_eq!(camera_blur.len(), 1, "the source English name remains searchable in French");
            assert_eq!(tree.name_of(camera_blur[0]), Some("Flou de caméra (Anciens)"));
            let tree = show_query(&mut app, "Flou de caméra (Anciens)");
            let camera_blur = tree.find_key("effects.item.camera_blur");
            assert_eq!(camera_blur.len(), 1, "the complete translated label remains searchable");
        });
    }

    /// #6205: the current reference names find the closest FilmCraft effects — "Color Mixer"
    /// finds Channel Mix and "Motion Tile" finds Clone — once each, in any case, while the
    /// existing names keep working and related-but-different effects are not conflated.
    #[test]
    fn effects_search_finds_channel_mix_and_clone_by_their_current_names() {
        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let host = craft::ui::runtime::windows::WindowHost::of(&ctx);
        host.keep_access_tree();
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, 600.0));
        let count = |app: &mut FilmcraftApp, query: &str, key: &str| {
            app.ui.effects_search = query.to_string();
            for _ in 0..3 {
                // the preset thumbnails' uploads have no renderer here
                ctx.run_ui(egui::RawInput::default(), |ui| show(app, ui, rect)).textures_delta.clear();
            }
            host.access_tree_view(egui::ViewportId::ROOT).map(|tree| tree.find_key(key).len()).unwrap_or(0)
        };
        for query in ["Color Mixer", "color mixer", "COLOR MIXER", "Channel Mix", "channel mix"] {
            assert_eq!(count(&mut app, query, "effects.item.channel_mix"), 1, "query `{query}` must find Channel Mix exactly once");
        }
        for query in ["Motion Tile", "motion tile", "MOTION TILE", "Clone", "clone"] {
            assert_eq!(count(&mut app, query, "effects.item.clone"), 1, "query `{query}` must find Clone exactly once");
        }
        // The search is a case-insensitive substring match on the label or an alias, so a
        // related name is a different result, never an equivalent one: the audio Channel Mixer
        // is not the video Channel Mix, in either direction.
        assert_eq!(count(&mut app, "Color Mixer", "effects.item.channel_mixer_a"), 0, "`Color Mixer` must not show the audio Channel Mixer");
        assert_eq!(count(&mut app, "Channel Mixer", "effects.item.channel_mixer_a"), 1, "`Channel Mixer` must still find the audio Channel Mixer");
        assert_eq!(count(&mut app, "Channel Mixer", "effects.item.channel_mix"), 0, "`Channel Mixer` must not show the video Channel Mix");
        assert_eq!(count(&mut app, "Motion Tile", "effects.item.channel_mix"), 0, "`Motion Tile` must not show Channel Mix");
        assert_eq!(count(&mut app, "Color Mixer", "effects.item.clone"), 0, "`Color Mixer` must not show Clone");
    }

    /// #6205: in a translated UI the English current names still find Channel Mix and Clone,
    /// and so do their translated display labels.
    #[test]
    fn effects_search_current_names_work_in_a_translated_ui() {
        struct RestoreLang(egui::Context, craft::i18n::Lang);
        impl Drop for RestoreLang {
            fn drop(&mut self) {
                crate::i18n::set_lang(&self.0, self.1);
            }
        }

        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let host = craft::ui::runtime::windows::WindowHost::of(&ctx);
        host.keep_access_tree();
        let prev = crate::i18n::lang();
        let _restore = RestoreLang(ctx.clone(), prev);
        let fr = crate::i18n::code_lang("fr").expect("French catalog is bundled");
        crate::i18n::set_lang(&ctx, fr);
        assert_eq!(crate::i18n::t("Channel Mix"), "Mixage des canaux", "sanity check: Channel Mix is a French catalog key");
        assert_eq!(crate::i18n::t("Clone"), "Cloner", "sanity check: Clone is a French catalog key");
        assert_eq!(effect_display_label("Clone", true, false, true), "Cloner (Clone)");
        assert_eq!(effect_display_label("Clone", false, false, true), "Clone", "user presets keep their names");
        assert_eq!(effect_display_label("Unlisted XYZ", true, false, true), "Unlisted XYZ", "no duplicate on fallback");

        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, 600.0));
        let count = |app: &mut FilmcraftApp, query: &str, key: &str| {
            app.ui.effects_search = query.to_string();
            for _ in 0..3 {
                ctx.run_ui(egui::RawInput::default(), |ui| show(app, ui, rect)).textures_delta.clear();
            }
            host.access_tree_view(egui::ViewportId::ROOT).map(|tree| tree.find_key(key).len()).unwrap_or(0)
        };
        for (query, key) in [
            ("Color Mixer", "effects.item.channel_mix"),
            ("Mixage des canaux", "effects.item.channel_mix"),
            ("Motion Tile", "effects.item.clone"),
            ("Cloner", "effects.item.clone"),
        ] {
            assert_eq!(count(&mut app, query, key), 1, "in French, query `{query}` must find `{key}` exactly once");
        }
        assert_eq!(count(&mut app, "Color Mixer", "effects.item.channel_mixer_a"), 0, "in French, `Color Mixer` must not show the audio Channel Mixer");

        app.session.prefs.general.show_english_labels = true;
        assert_eq!(count(&mut app, "Cloner (Clone)", "effects.item.clone"), 1, "the label a row shows finds it");
        assert_eq!(count(&mut app, "Entrée floue (Blur In)", "effects.preset.Blur In"), 1, "the label a preset row shows finds it");
    }

    /// User and imported preset leaves and folders whose text happens to match a UI catalog key
    /// (such as `"Export"` in French) must stay verbatim, while built-in preset labels still translate.
    #[test]
    fn user_preset_leaves_stay_verbatim_in_translated_ui() {
        struct RestoreLang(egui::Context, craft::i18n::Lang);
        impl Drop for RestoreLang {
            fn drop(&mut self) {
                crate::i18n::set_lang(&self.0, self.1);
            }
        }

        let ctx = egui::Context::default();
        crate::framework::install_headless(&ctx);
        let host = craft::ui::runtime::windows::WindowHost::of(&ctx);
        host.keep_access_tree();
        let prev = crate::i18n::lang();
        let _restore = RestoreLang(ctx.clone(), prev);
        let fr = crate::i18n::code_lang("fr").expect("French catalog is bundled");
        crate::i18n::set_lang(&ctx, fr);
        assert_eq!(crate::i18n::t("Export"), "Exporter", "sanity check: Export is a French catalog key");

        let data = tempfile::tempdir().unwrap();
        let mut session = filmcraft_engine::Session::default();
        session.presets.set_dir(data.path());
        let library = session.presets.library_dir().unwrap();
        let base = serde_json::to_value(&session.presets.all()[0]).unwrap();
        let mut imported_leaf = base.clone();
        imported_leaf["name"] = json!("Client ▸ Export");
        imported_leaf["description"] = json!("Export");
        let mut imported_folder = base;
        imported_folder["name"] = json!("Export ▸ MyLook");
        imported_folder["description"] = json!("");
        let file = json!({"format": "filmcraft.effect-presets", "version": 1, "presets": [imported_leaf, imported_folder]});
        std::fs::write(library.join("client.json"), serde_json::to_vec(&file).unwrap()).unwrap();
        session.execute("presets.scan", json!({})).unwrap();

        let mut app = FilmcraftApp::new(session, &ctx);
        app.ui.expanded_fx = vec!["Presets".into(), "Presets/Client".into(), "Presets/Export".into()];
        let rect = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, 900.0));
        for _ in 0..3 {
            ctx.run_ui(egui::RawInput::default(), |ui| show(&mut app, ui, rect)).textures_delta.clear();
        }
        let tree = host.access_tree_view(egui::ViewportId::ROOT).expect("access tree recorded");
        let label_of = |key: &str| {
            let nodes = tree.find_key(key);
            assert_eq!(nodes.len(), 1, "expected one node for `{key}`, found {nodes:?}");
            tree.name_of(nodes[0]).map(str::to_owned)
        };
        assert_eq!(label_of("effects.preset.Client ▸ Export").as_deref(), Some("Export"));
        assert_eq!(label_of("effects.presetFolder.Presets/Export").as_deref(), Some("Export"));
        assert_eq!(label_of("effects.preset.Blur In").as_deref(), Some("Entrée floue"));

        let preset_rows = crate::panels::presets::preset_rows(&app, "");
        let imported = preset_rows.iter().find(|r| r.kind == RowKind::Preset("Client ▸ Export".into())).unwrap();
        assert!(!imported.translate, "imported preset row must not translate its leaf or tooltip");
        let builtin = preset_rows.iter().find(|r| r.kind == RowKind::Preset("Blur In".into())).unwrap();
        assert!(builtin.translate, "built-in preset row must remain translatable");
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
