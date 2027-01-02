//! Media Browser panel (M12.7): a directory tree (Favorites, Local Drives, Network, Recent
//! Directories) beside the media list (List or Thumbnails view with hover scrub), back / forward /
//! up navigation, the path field, the file-type filter, Ingest and Import as Image Sequence, Edit
//! Columns…, Import / Open In Source Monitor and dragging files to the Project panel or Timeline.
//!
//! Listing, navigation, Favorites, settings and import are engine commands
//! (`filmcraft_engine::media_browser`, `mediaBrowser.*`); this module draws them and keeps only view
//! state ([`MediaBrowserUi`], `ui.set {"mediaBrowser": …}`).

use std::collections::BTreeMap;
use std::sync::Arc;

use filmcraft_engine::media_browser::{self as mb, Entry};
use filmcraft_project::Project;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::panels::folder_walk::{self, Walk};

pub mod columns;
pub mod entries;
pub mod tree;

/// Frontend state of the Media Browser (`UiState::media_browser`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MediaBrowserUi {
    /// Expanded directories in the tree.
    pub expanded: Vec<String>,
    /// The entries' selection with its lead and anchor; its keys follow the engine's
    /// `session.browser.selection`.
    #[serde(skip)]
    pub selection: craft::behavior::Selection<String>,
    /// Width of the directory tree (points).
    pub tree_width: f32,
    /// The thumbnail under the pointer and the hovered fraction of its duration.
    pub hover: Option<(String, f32)>,
}

/// Cached directory listings (refreshed every few seconds or on Refresh).
#[derive(Clone, Default)]
struct Cache {
    lists: BTreeMap<(String, String), (f64, Arc<Vec<Entry>>)>,
    /// Preview items for thumbnails of files not in the project: path → id.
    preview_ids: BTreeMap<String, u64>,
    preview: Arc<Project>,
}

const PREVIEW_BASE: u64 = 1 << 44;
const CACHE_SECS: f64 = 3.0;
/// How often to look for background probe results.
pub(crate) const PROBE_POLL: std::time::Duration = std::time::Duration::from_millis(100);
/// The directory tree's share of the panel until the user moves the divider (production's start).
const TREE_SHARE: f32 = 0.32;

/// The engine's default tile size, which the grid shows at zoom 1 (the card side).
fn card_side() -> f64 {
    f64::from(mb::THUMBNAIL_SIZE_DEFAULT)
}

/// The saved tile size as the zoom factor the grid and the size slider take.
fn thumbnail_zoom(app: &FilmcraftApp) -> f64 {
    f64::from(app.session.prefs.media_browser.thumbnail_size) / card_side()
}

/// The size slider's range, step and default: the engine's tile sizes as factors of the card side.
fn zoom_steps() -> craft::ui::tile_grid::TileZoom {
    let side = card_side();
    craft::ui::tile_grid::TileZoom::bounded(
        f64::from(mb::THUMBNAIL_SIZE_MIN) / side,
        f64::from(mb::THUMBNAIL_SIZE_MAX) / side,
        f64::from(mb::THUMBNAIL_SIZE_STEP) / side,
        1.0,
    )
}

/// Temp-store key for the Media Browser cache: listings stay fresh for 3 s and preview texture ids start at `PREVIEW_BASE`.
fn cache_id() -> egui::Id {
    egui::Id::unique("media-browser-cache")
}

fn with_cache<R>(ctx: &egui::Context, f: impl FnOnce(&mut Cache) -> R) -> R {
    ctx.data_mut(|d| {
        let c = d.get_temp_mut_or_default::<Cache>(cache_id());
        f(c)
    })
}

/// The Media Browser's UI commands: id and label.
pub(crate) const COMMANDS: &[(&str, &str)] = &[
    ("mediaBrowser.menu.editColumns", "Edit Columns…"),
    ("mediaBrowser.menu.importAsImageSequence", "Import as Image Sequence"),
    ("mediaBrowser.menu.hoverScrub", "Hover Scrub"),
    ("mediaBrowser.menu.newPanel", "New Media Browser Panel"),
    ("mediaBrowser.menu.createFolderForImportedProjects", "Create Folder For Imported Projects"),
    ("mediaBrowser.menu.allowDuplicateMedia", "Allow Duplicate Media During Project Import"),
    ("mediaBrowser.menu.refresh", "Refresh"),
    ("mediaBrowser.menu.addFavorite", "Add to Favorites"),
    ("mediaBrowser.menu.removeFavorite", "Remove from Favorites"),
];

/// The enablement and checks of the Media Browser's commands.
pub(crate) fn command_states(app: &FilmcraftApp, states: &mut craft::ui::runtime::commands::CommandStates) {
    use craft::keymap::CommandRef;
    use craft::ui::runtime::commands::CommandState;
    let prefs = &app.session.prefs.media_browser;
    for (id, checked) in [
        ("mediaBrowser.menu.importAsImageSequence", prefs.import_as_image_sequence),
        ("mediaBrowser.menu.hoverScrub", prefs.hover_scrub),
        ("mediaBrowser.menu.createFolderForImportedProjects", app.session.prefs.media.create_folder_for_imported_projects),
        ("mediaBrowser.menu.allowDuplicateMedia", app.session.prefs.media.allow_duplicate_media),
    ] {
        states.set(CommandRef::new(id), CommandState::new().checked(checked));
    }
    states.set(CommandRef::new("mediaBrowser.menu.newPanel"), CommandState::new().enabled(false));
    states.set(CommandRef::new("mediaBrowser.clearRecent"), CommandState::new().enabled(!prefs.recent.is_empty()));
    let selected = !app.session.browser.selection.is_empty();
    for id in ["mediaBrowser.import", "mediaBrowser.openInSource"] {
        states.set(CommandRef::new(id), CommandState::new().enabled(selected));
    }
}

/// Runs a Media Browser command; `None` for any other id.
pub(crate) fn route(app: &mut FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<Result<Value, String>> {
    let _ = params;
    let prefs = &app.session.prefs.media_browser;
    let (command, args) = match id {
        "mediaBrowser.menu.editColumns" => {
            columns::open(app, ctx);
            return Some(Ok(Value::Null));
        }
        "mediaBrowser.menu.importAsImageSequence" => ("mediaBrowser.settings", json!({"importAsImageSequence": !prefs.import_as_image_sequence})),
        "mediaBrowser.menu.hoverScrub" => ("mediaBrowser.settings", json!({"hoverScrub": !prefs.hover_scrub})),
        "mediaBrowser.menu.createFolderForImportedProjects" => {
            ("prefs.set", json!({"key": "media.createFolderForImportedProjects", "value": !app.session.prefs.media.create_folder_for_imported_projects}))
        }
        "mediaBrowser.menu.allowDuplicateMedia" => {
            ("prefs.set", json!({"key": "media.allowDuplicateMedia", "value": !app.session.prefs.media.allow_duplicate_media}))
        }
        "mediaBrowser.menu.refresh" => {
            refresh(ctx);
            app.session.browser.clear_probes();
            return Some(Ok(Value::Null));
        }
        "mediaBrowser.menu.addFavorite" => ("mediaBrowser.favorite", json!({"remove": false})),
        "mediaBrowser.menu.removeFavorite" => ("mediaBrowser.favorite", json!({"remove": true})),
        "mediaBrowser.menu.newPanel" => return Some(Err("New Media Browser Panel is unavailable".into())),
        _ => return None,
    };
    Some(crate::menus::invoke(app, ctx, command, args))
}

/// Drop cached listings (Refresh, after navigation).
pub fn refresh(ctx: &egui::Context) {
    with_cache(ctx, |c| c.lists.clear());
}

fn listing(app: &FilmcraftApp, ctx: &egui::Context, dir: &str, filter: &str) -> Result<Arc<Vec<Entry>>, String> {
    let now = ctx.input(|i| i.time);
    let key = (dir.to_string(), filter.to_string());
    if let Some(v) = with_cache(ctx, |c| c.lists.get(&key).filter(|(t, _)| now - *t < CACHE_SECS).map(|(_, v)| v.clone())) {
        return Ok(v);
    }
    let v = Arc::new(mb::list(&*app.session.services, dir, filter).map_err(|e| e.to_string())?);
    with_cache(ctx, |c| c.lists.insert(key, (now, v.clone())));
    Ok(v)
}

fn exec(app: &mut FilmcraftApp, ctx: &egui::Context, cmd: &str, p: Value) -> Option<Value> {
    match crate::menus::invoke(app, ctx, cmd, p) {
        Ok(v) => Some(v),
        Err(e) => {
            app.ui.status = e;
            None
        }
    }
}

/// The Media Browser panel's menu rows.
pub(crate) fn panel_rows(app: &FilmcraftApp) -> Vec<craft::ui::menu::PanelRow> {
    use craft::keymap::CommandRef;
    use craft::ui::menu::PanelRow;
    // Each row keyed `mediaBrowser.menu.<part>`, the panel menu's rows key.
    let row = |part: &str, id: &str| PanelRow::keyed(part.to_owned(), PanelRow::Command(CommandRef::new(id)));
    let favorite = if app.session.prefs.media_browser.favorites.contains(&mb::current_dir(&app.session)) {
        "mediaBrowser.menu.removeFavorite"
    } else {
        "mediaBrowser.menu.addFavorite"
    };
    vec![
        row("editColumns", "mediaBrowser.menu.editColumns"),
        row("importAsImageSequence", "mediaBrowser.menu.importAsImageSequence"),
        row("hoverScrub", "mediaBrowser.menu.hoverScrub"),
        row("newPanel", "mediaBrowser.menu.newPanel"),
        row("createFolderForImportedProjects", "mediaBrowser.menu.createFolderForImportedProjects"),
        row("allowDuplicateMedia", "mediaBrowser.menu.allowDuplicateMedia"),
        row("refresh", "mediaBrowser.menu.refresh"),
        PanelRow::Separator,
        row("favorite", favorite),
        row("clearRecent", "mediaBrowser.clearRecent"),
        row("import", "mediaBrowser.import"),
        row("openInSource", "mediaBrowser.openInSource"),
    ]
}

/// The panel: the two toolbar rows, the directory tree beside the entries, and the status line with the
/// thumbnail size slider.
pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    use craft::behavior::Axis;
    use craft::behavior::dock::SplitSize;
    use craft::ui::contract::{Pad, Show as _, ShowContainer as _, SizeLimits};
    use craft::ui::display::Text;
    use craft::ui::docking::{SplitArea, SplitFramesCx as _, tree::FrameRules};
    use craft::ui::layout_components::Stack;

    let ctx = ui.ctx().clone();
    // The mouse's Back and Forward buttons over the panel.
    if let Some(walk) = folder_walk::pressed(ui) {
        let (way, any) = match walk {
            Walk::Back => ("back", !app.session.browser.back.is_empty()),
            Walk::Forward => ("forward", !app.session.browser.forward.is_empty()),
        };
        if any {
            exec(app, &ctx, "mediaBrowser.navigate", json!({(way): true}));
            refresh(&ctx);
        }
    }
    let dir = mb::current_dir(&app.session);
    let prefs = app.session.prefs.media_browser.clone();
    // The tree's saved width is a share of the panel's room.
    let room = ui.available_width();
    // The toolbar, the tree, the entries and the status line stand the control padding from the panel's edges, as
    // the Project panel's bars do.
    Stack::new().fill().pad(Pad::Control).show(ui, |ui, _| {
        toolbar(app, ui, &ctx, &dir, &prefs);
        let entries = listing(app, &ctx, &dir, &prefs.file_types);
        let tree_width = app.ui.media_browser.tree_width;
        let share = if tree_width > 0.0 && room > 0.0 { (tree_width / room).clamp(0.0, 1.0) } else { TREE_SHARE };
        let limits = |_: &bool| SizeLimits::default();
        let stripless = |_: &bool| true;
        let rules = FrameRules::new(&limits).stripless(&stripless);
        let split = SplitArea::pair(tl!("Resize folders"), Axis::X, (false, true), SplitSize::Ratio(share), rules, 0)
            .divider_label(tl!("Resize folders"))
            .show(ui, |ui, body_cx| {
                for (side, frame) in body_cx.group_frames::<bool>() {
                    if side {
                        Stack::new().show_at(ui, frame, |ui, _| match &entries {
                            Ok(entries) => entries::show(app, ui, entries),
                            Err(e) => {
                                Text::new(tlf!("Cannot open {dir}: {e}", dir, e)).show(ui);
                            }
                        });
                    } else {
                        Stack::new().show_at(ui, frame, |ui, _| tree::show(app, ui, &dir));
                    }
                }
            });
        // The pair is given a ratio, so its edits come back as one.
        let to_share = |size: SplitSize| if let SplitSize::Ratio(edited) = size { edited } else { share };
        if let Some(share) = split.output.pair_size().map(to_share).value() {
            app.ui.media_browser.tree_width = *share * room;
        }
        footer(app, ui, &ctx, entries.as_ref().ok().map(|entries| entries.as_slice()), &prefs);
    });
}

/// The status line under the tree and the entries, and in the Thumbnails view the tile size slider at its end.
fn footer(app: &mut FilmcraftApp, ui: &mut egui::Ui, ctx: &egui::Context, entries: Option<&[Entry]>, prefs: &mb::MediaBrowserPrefs) {
    use craft::behavior::EditEvent;
    use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Sizing};
    use craft::ui::display::Text;
    use craft::ui::layout_components::Row;
    use craft::ui::tile_grid::ThumbnailSlider;

    Row::new().fill_width().show(ui, |ui, _| {
        if let Some(entries) = entries {
            // every listed row counts, folders too: a selected folder is one of them
            let n = entries.len();
            let sel = app.session.browser.selection.len();
            let status = if sel > 0 {
                tlf!("{sel} of {total} items selected", sel, total = n)
            } else if n == 1 {
                tl!("1 item").to_string()
            } else {
                tlf!("{total} items", total = n)
            };
            Text::new(status).sizing(Sizing::FillWidth).automation_key("mediaBrowser.count").show(ui);
        }
        if prefs.view == "thumbnails" {
            let slider = ThumbnailSlider::new(tl!("Thumbnail size"), Bind::given(thumbnail_zoom(app)), zoom_steps())
                .automation_key("mediaBrowser.thumbnailSize")
                .show(ui);
            for event in &slider.events {
                if let EditEvent::Commit { after, .. } | EditEvent::Set { after, .. } = event {
                    exec(app, ctx, "mediaBrowser.settings", json!({"thumbnailSize": after * card_side()}));
                }
            }
        }
    });
}

/// The two toolbar rows: navigation, the path, the file types and the view; Ingest and Import as Image Sequence.
fn toolbar(app: &mut FilmcraftApp, ui: &mut egui::Ui, ctx: &egui::Context, dir: &str, prefs: &mb::MediaBrowserPrefs) {
    use craft::behavior::{EditPolicy, IconId};
    use craft::theme::ControlSize;
    use craft::ui::buttons::{Button, IconButton};
    use craft::ui::choice::{Checkbox, Segmented};
    use craft::ui::contract::{Bind, Entry as MenuEntry, PopupKind, Props as _, Show as _, ShowContainer as _, Sizing, Trigger};
    use craft::ui::controls::disclosure::DisclosureGlyph;
    use craft::ui::layout_components::Row;
    use craft::ui::menu::{Menu, MenuRow, menu_rows};
    use craft::ui::text::TextField;

    let dir = dir.to_owned();
    // The first row never wraps: the path field gives way to the controls after it.
    Row::new().fill_width().show(ui, |ui, _| {
        for (icon, id, tip, enabled) in [
            ("chevron_left", "back", tl!("Go Back"), !app.session.browser.back.is_empty()),
            ("chevron_right", "forward", tl!("Go Forward"), !app.session.browser.forward.is_empty()),
            ("arrow_up", "up", tl!("Up One Level"), mb::parent(&dir).is_some()),
        ] {
            let button = IconButton::new(IconId::new(icon)).label(tip).enabled(enabled).automation_key(format!("mediaBrowser.{id}")).show(ui);
            if button.clicks > 0 {
                exec(app, ctx, "mediaBrowser.navigate", json!({(id): true}));
                refresh(ctx);
            }
        }
        let path = TextField::new(tl!("Path"), Bind::given(dir.clone()).policy(EditPolicy::OnCommit))
            .sizing(Sizing::FillWidth)
            .automation_key("mediaBrowser.path")
            .show(ui);
        if let Some(path) = path.events.committed().filter(|path| **path != dir) {
            exec(app, ctx, "mediaBrowser.navigate", json!({"path": path}));
            refresh(ctx);
        }
        let label =
            mb::FILE_TYPES.iter().find(|f| f.0 == prefs.file_types).map(|f| crate::i18n::t(f.1).to_owned()).unwrap_or_else(|| format!(".{}", prefs.file_types));
        let opener = Button::new(label).trailing_icon(DisclosureGlyph::menu_button()).popup(PopupKind::Menu).automation_key("mediaBrowser.fileTypes").show(ui);
        let mut rows: Vec<_> = mb::FILE_TYPES
            .iter()
            .map(|(key, label)| {
                MenuRow::Entry(
                    MenuEntry::new((*key).to_owned(), crate::i18n::t(label).to_owned())
                        .checked(prefs.file_types == *key)
                        .full_key(format!("mediaBrowser.fileTypes.{key}")),
                )
            })
            .collect();
        let extensions = mb::extensions()
            .into_iter()
            .map(|ext| MenuRow::Entry(MenuEntry::new(ext.to_owned(), format!(".{ext}")).checked(prefs.file_types == ext)))
            .collect();
        // Production ruled the file kinds off from the File Extension submenu.
        rows.push(MenuRow::Entry(MenuEntry::separator()));
        rows.push(MenuRow::Submenu(tl!("File Extension").into(), extensions));
        let picked = Menu::new(tl!("File Types Displayed")).opened_by(&opener.response, Trigger::Click).show(ui, |ui, _| menu_rows(ui, &rows));
        if let Some(kind) = picked.inner.flatten() {
            exec(app, ctx, "mediaBrowser.settings", json!({"fileTypes": kind}));
        }
        let views = [
            MenuEntry::new("list".to_owned(), tl!("List View")).icon(IconId::new("list")).full_key("mediaBrowser.view.list"),
            MenuEntry::new("thumbnails".to_owned(), tl!("Thumbnail View")).icon(IconId::new("grid")).full_key("mediaBrowser.view.thumbnails"),
        ];
        let view = Segmented::new(tl!("View"), Bind::given(prefs.view.clone()), &views).show(ui);
        if let Some(view) = view.value() {
            exec(app, ctx, "mediaBrowser.settings", json!({"view": view}));
        }
    });
    Row::new().fill_width().wrap(true).show(ui, |ui, _| {
        let mut ingest = app.session.project.settings.ingest.enabled;
        let edit = Checkbox::new(Bind::bound(&mut ingest)).label(tl!("Ingest")).automation_key("mediaBrowser.ingest").show(ui);
        if edit.value().is_some() {
            exec(app, ctx, "project.ingestSettings", json!({"enabled": ingest}));
        }
        let settings = IconButton::new(IconId::new("settings"))
            .label(tl!("Open Ingest Settings"))
            .size(ControlSize::Sm)
            .automation_key("mediaBrowser.ingestSettings")
            .show(ui);
        if settings.clicks > 0 {
            exec(app, ctx, "project.ingestSettings", json!({}));
        }
        let mut sequence = prefs.import_as_image_sequence;
        let edit =
            Checkbox::new(Bind::bound(&mut sequence)).label(tl!("Import as Image Sequence")).automation_key("mediaBrowser.importAsImageSequence").show(ui);
        if edit.value().is_some() {
            exec(app, ctx, "mediaBrowser.settings", json!({"importAsImageSequence": sequence}));
        }
    });
}
