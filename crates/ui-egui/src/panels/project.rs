//! Project panel (M12.7) on `MediaBin`: bins and items in List, Icon or Freeform view, with the
//! breadcrumb, search and selection count, the Preview Area, the footer (views, thumbnail size, Sort
//! Icons, Clear, New Item, Find, Automate to Sequence, New Bin) and the panel menu. A bin opened in
//! a new tab is a tab of the Project panel, and one opened in a new window a floating `Bin(n)` dock
//! panel; each has a `MediaBin` of its own.
//!
//! View settings, columns, sorting and view presets are engine preferences
//! (`filmcraft_engine::project_panel`, `project.view.*`, `project.columns.*`, `project.viewPreset.*`):
//! the Project panel's `BinSettings` are read from them each pass and its edits written back as
//! those commands. Freeform positions are item metadata (`project.freeform.*`). This module keeps
//! only what is on screen ([`ProjectPanelUi`], never saved): each panel's shown bin, search and open
//! bins, the bin panels, the rename to start, the hover-scrubbed item and the open context menu.
//!
//! The menus' rows are built by `project_views`; the dialogs (Metadata Display…, view presets,
//! Freeform View Options…, Save Arrangement…) open through `project_dialogs` and `project_forms`.

use std::collections::BTreeMap;

use craft::behavior::DropOperation;
use craft::behavior::dock::Action;
use craft::behavior::{ColumnKey, ColumnWidth, GesturePhase, IconId, Selection, SelectionChange};
use craft::browse::ui::bin::{BinEvent, BinSettings, BinState, BinView, MediaBin, OpenHow};
use craft::browse::ui::{FreePlacement, FreeformCard};
use craft::keymap::{CommandRef, Mods};
use craft::menu::Node;
use craft::theme::TypeRole;
use craft::ui::contract::overlay::Anchor;
use craft::ui::contract::{Bind, ColumnEvent, ColumnSort, ColumnSpec, Gap, ListDrag, Pad, PopupKind, Props as _, RowAlign, Show as _, ShowContainer as _};
use craft::ui::display::{Picture, PictureSize, Shade, Text};
use craft::ui::docking::{DockSizes, FloatSpace};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{OpenSet, ThumbAspect, ThumbSize};
use craft::ui::menu::{Menu, PanelRow};
use craft::ui::primitives::IconSpec;
use craft::ui::primitives::textures::{Priority, ThumbPaint, ThumbRequest, ThumbSource, ThumbnailOptions, Thumbnails};
use craft::ui::runtime::drag::{DropMark, DropTarget, DropZone, zone_target};
use craft::ui::sections::FooterAction;
use craft::ui::style::Span;
use craft::ui::tabs::{DocumentTab, DocumentTabs, DocumentTabsEvent};
use egui::vec2;
use filmcraft_engine::project_panel::{self as pp, FontSize, ViewMode};
use filmcraft_project::{BinId, ItemId};
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::dock::{LayoutExt as _, PanelKind};
use crate::drag::DragPayload;
use crate::i18n::{I18N, lang};
use crate::panels::project_views::{FilmBins, FilmThumbs};

pub use crate::panels::project_views::{item_icon, media_badge};

/// An entry of a Project panel: a bin or an item (bin and item ids share one space in the engine,
/// so the kind is part of the key).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProjectKey {
    /// A bin, by id.
    Bin(u64),
    /// An item, by id.
    Item(u64),
}

/// The card under the pointer while Hover Scrub is on (I / O set its In / Out).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hover {
    pub item: u64,
    /// Media time under the pointer (ticks).
    pub time: i64,
    pub frame: u64,
}

/// A bin opened in a panel of its own (Open in New Tab / Window): the bin it opened on and its
/// navigation, search, open bins and look.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BinPanel {
    /// The bin the panel opened on; its breadcrumb and Up stop there.
    pub bin: u64,
    pub state: BinState<ProjectKey>,
    /// The project the bin belongs to: another project (one opened over it) may number a bin of its own the same.
    pub project: std::sync::Arc<()>,
}

/// Which Project panel a body draws: the main one, or a bin panel by its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Panel {
    /// The Project panel.
    Main,
    /// A bin panel (`PanelKind::Bin(n)`).
    Bin(u32),
}

/// What an open context menu was opened on.
#[derive(Clone, Debug, PartialEq)]
enum MenuTarget {
    /// An item or a bin.
    Entry(ProjectKey),
    /// The empty area of the shown view.
    Background,
    /// The footer's New Item.
    NewItem,
}

/// The context menu open in a panel, where it opened.
#[derive(Clone, Debug, PartialEq)]
struct HeldMenu {
    panel: Panel,
    target: MenuTarget,
    /// Where the menu hangs: the pointer's press for a context menu, the button that opened it otherwise.
    anchor: Anchor,
}

/// Frontend state of the Project panels (`UiState::project_panel`, never saved).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectPanelUi {
    /// The Project panel's shown bin, search and open bins; its settings are the engine's
    /// preferences, read each pass.
    pub main: BinState<ProjectKey>,
    /// The bin panels, by number: tabs inside the Project panel, and bin windows (`PanelKind::Bin(n)`).
    pub bins: BTreeMap<u32, BinPanel>,
    /// The bin panels the Project panel shows as tabs after its own (Open in New Tab), in the order they opened.
    pub tabs: Vec<u32>,
    /// The tab the Project panel shows: a bin panel of `tabs`, or the project's own when `None`.
    pub active_tab: Option<u32>,
    /// The number the next bin panel takes.
    pub next_bin: u32,
    /// The bin selected alone (rename, open, Clear). Bins selected together, or beside items, are in the engine's
    /// `project_selection` with the items (#4382). Once anything else fills that selection (Select All,
    /// `project.select` from the control channel, CLI or MCP), [`settle_selected_bin`] clears this, so Delete and
    /// Clear act on that selection only and never take the bin along.
    pub selected_bin: Option<u64>,
    pub hover: Option<Hover>,
    /// The Project panel's zoom while a drag of its size slider holds it: the cards show it, and the preference is
    /// written only when the drag commits.
    pub zoom_drag: Option<f64>,
    /// The entry whose in-place rename the shown panel starts in its next pass.
    pub rename: Option<ProjectKey>,
    /// Reveal in Project: the item the Project panel scrolls into view in its next pass.
    pub reveal: Option<u64>,
    /// The panels' selection with its lead and anchor; its keys follow the engine's selection
    /// (items and bins) and `selected_bin`.
    selection: Selection<ProjectKey>,
    menu: Option<HeldMenu>,
    /// The project all this is of.
    project: Option<std::sync::Arc<()>>,
}

impl ProjectPanelUi {
    /// The panels start afresh when another project opens: it may number its bins and items as the one before did, so
    /// a bin shown or selected in that one would pass for one of its own.
    pub(crate) fn sync_project(&mut self, project: &std::sync::Arc<()>) {
        if self.project.as_ref().is_some_and(|previous| !std::sync::Arc::ptr_eq(previous, project)) {
            // a bin panel still docked keeps its number until the dock closes it
            *self = Self { next_bin: self.next_bin, ..Self::default() };
        }
        self.project = Some(project.clone());
    }
}

pub type Actions = Vec<(String, Value)>;

/// The footer's host actions, by their place as `MediaBin` counts them: the end actions, then the others.
const CLEAR: usize = 0;
const NEW_ITEM: usize = 1;
const FIND: usize = 2;
const AUTOMATE: usize = 3;

/// The framework's name column.
pub(crate) const NAME: ColumnKey = ColumnKey::new("name");

/// The card thumbnail side at zoom 1: the engine's default icon size.
fn card_side() -> f64 {
    f64::from(pp::ViewSettings::default().icon_size)
}

fn valid_bin(app: &FilmcraftApp, b: Option<u64>) -> Option<BinId> {
    b.map(BinId).filter(|b| app.session.project.root.find_bin(*b).is_some())
}

/// Text size of the panel (Font Size).
pub fn font(app: &FilmcraftApp) -> f32 {
    app.session.prefs.project_panel.view.font_size.points()
}

/// The panel the user works in: the focused bin window, else the Project panel's shown tab.
pub(crate) fn shown_panel(app: &FilmcraftApp) -> Panel {
    match app.ui.focused {
        PanelKind::Bin(n) if app.ui.project_panel.bins.contains_key(&n) => Panel::Bin(n),
        _ => shown_tab(app),
    }
}

/// The Project panel's shown tab: a bin tab, or the project's own.
fn shown_tab(app: &FilmcraftApp) -> Panel {
    let pp = &app.ui.project_panel;
    pp.active_tab.filter(|n| pp.tabs.contains(n) && pp.bins.contains_key(n)).map_or(Panel::Main, Panel::Bin)
}

/// Whether the bin panel `n` is a bin window: a floating dock panel, not a tab of the Project panel.
fn is_window(app: &FilmcraftApp, n: u32) -> bool {
    let panel = PanelKind::Bin(n);
    app.ui.dock.contains(&panel) && !app.ui.dock.is_docked(panel)
}

/// Each bin panel's title by its number, as production titles a bin's window: "Bin: name".
pub(crate) fn bin_titles(app: &FilmcraftApp) -> Vec<(u32, String)> {
    let root = &app.session.project.root;
    let pp = &app.ui.project_panel;
    pp.bins.iter().filter_map(|(n, panel)| root.find_bin(BinId(panel.bin)).map(|bin| (*n, tlf!("Bin: {name}", name = bin.name).to_string()))).collect()
}

/// Close the Project panel's bin tab `n`; the tab before it shows, else the project's own.
fn close_tab(app: &mut FilmcraftApp, n: u32) {
    let pp = &mut app.ui.project_panel;
    let Some(at) = pp.tabs.iter().position(|tab| *tab == n) else { return };
    pp.tabs.remove(at);
    pp.bins.remove(&n);
    if pp.active_tab == Some(n) {
        pp.active_tab = at.checked_sub(1).and_then(|before| pp.tabs.get(before).copied());
    }
}

/// The bin a panel opened on: the project's root for the Project panel.
fn top_of(app: &FilmcraftApp, panel: Panel) -> BinId {
    let root = app.session.project.root.id;
    match panel {
        Panel::Main => root,
        Panel::Bin(n) => valid_bin(app, app.ui.project_panel.bins.get(&n).map(|p| p.bin)).unwrap_or(root),
    }
}

fn state_of(app: &FilmcraftApp, panel: Panel) -> Option<&BinState<ProjectKey>> {
    match panel {
        Panel::Main => Some(&app.ui.project_panel.main),
        Panel::Bin(n) => app.ui.project_panel.bins.get(&n).map(|p| &p.state),
    }
}

fn state_mut(app: &mut FilmcraftApp, panel: Panel) -> Option<&mut BinState<ProjectKey>> {
    match panel {
        Panel::Main => Some(&mut app.ui.project_panel.main),
        Panel::Bin(n) => app.ui.project_panel.bins.get_mut(&n).map(|p| &mut p.state),
    }
}

/// The bin a panel shows now.
pub(crate) fn shown_bin_of(app: &FilmcraftApp, panel: Panel) -> BinId {
    let shown = state_of(app, panel).and_then(|s| match s.shown {
        Some(ProjectKey::Bin(b)) => Some(b),
        _ => None,
    });
    valid_bin(app, shown).unwrap_or_else(|| top_of(app, panel))
}

/// A panel's view, search and open bins.
pub(crate) fn view_state(app: &FilmcraftApp, panel: Panel) -> Option<(BinView, &str, &OpenSet<ProjectKey>)> {
    let state = state_of(app, panel)?;
    let view = match panel {
        Panel::Main => bin_view(app.session.prefs.project_panel.view.mode),
        Panel::Bin(_) => state.settings.view,
    };
    Some((view, state.search.as_str(), &state.expanded))
}

fn bin_view(mode: ViewMode) -> BinView {
    match mode {
        ViewMode::List => BinView::List,
        ViewMode::Icon => BinView::Icon,
        ViewMode::Freeform => BinView::Freeform,
    }
}

fn view_mode(view: BinView) -> ViewMode {
    match view {
        BinView::Icon => ViewMode::Icon,
        BinView::Freeform => ViewMode::Freeform,
        _ => ViewMode::List,
    }
}

/// The key of a saved column: Name is the framework's name column.
fn column_key(name: &str) -> ColumnKey {
    if name == "Name" { NAME } else { ColumnKey::named(name.to_owned()) }
}

/// The saved column a key stands for.
fn column_name(key: &ColumnKey) -> String {
    if *key == NAME { "Name".into() } else { key.as_str().unwrap_or_default().to_owned() }
}

fn sort_of(sort: &pp::SortSpec) -> Option<ColumnSort> {
    (!sort.column.is_empty()).then(|| ColumnSort::new(column_key(&sort.column), sort.descending))
}

/// The Project panel's settings as the engine's preferences hold them.
fn main_settings(app: &FilmcraftApp) -> BinSettings {
    let prefs = &app.session.prefs.project_panel;
    let mut settings = BinSettings::default();
    settings.view = bin_view(prefs.view.mode);
    settings.zoom = app.ui.project_panel.zoom_drag.unwrap_or_else(|| f64::from(prefs.view.icon_size) / card_side());
    settings.thumbnails = if prefs.thumbnails { ThumbSize::Medium } else { ThumbSize::None };
    settings.sort = sort_of(&prefs.view.sort);
    settings.icon_sort = sort_of(&prefs.view.icon_sort);
    settings.widths = prefs.view.columns.iter().map(|c| (column_key(&c.name), c.width)).collect();
    settings
}

/// The room the Name column keeps for the name beside a List view thumbnail.
const NAME_TEXT_ROOM: f32 = 120.0;

/// A zoomed List view thumbnail keeps room for the name beside it (#3774): the Name column is
/// drawn at least as wide as the thumbnail (16:9 at the zoomed medium side), the row's lead and
/// [`NAME_TEXT_ROOM`]. The saved width is unchanged; returns the width drawn when it is wider.
fn widen_name(ctx: &egui::Context, settings: &mut BinSettings) -> Option<f32> {
    if settings.view != BinView::List || settings.thumbnails == ThumbSize::None {
        return None;
    }
    let env = craft::ui::runtime::env::Env::of_root(ctx);
    let tokens = &env.tokens;
    let thumb = tokens.size.thumb.md * settings.zoom.max(0.0) as f32 * 16.0 / 9.0;
    let least = thumb + 2.0 * tokens.size.control.md + NAME_TEXT_ROOM;
    let saved = settings.widths.iter().find(|(key, _)| *key == NAME).map(|(_, w)| *w);
    if saved.is_some_and(|w| w >= least) {
        return None;
    }
    settings.widths.retain(|(key, _)| *key != NAME);
    settings.widths.insert(0, (NAME, least));
    Some(least)
}

/// The settings a panel shows: the Project panel's from the preferences (a zoom or column-width
/// drag holds its value in its own gesture until it commits), a bin panel's its own.
pub(crate) fn settings_of(app: &FilmcraftApp, panel: Panel) -> BinSettings {
    match panel {
        Panel::Main => main_settings(app),
        Panel::Bin(n) => app.ui.project_panel.bins.get(&n).map(|p| p.state.settings.clone()).unwrap_or_default(),
    }
}

/// Show a bin in place in a panel (None = its top: the root or the bin it opened on).
pub(crate) fn navigate(app: &mut FilmcraftApp, panel: Panel, bin: Option<u64>) {
    let top = top_of(app, panel).0;
    if let Some(state) = state_mut(app, panel) {
        state.shown = bin.filter(|b| *b != top).map(ProjectKey::Bin);
        state.search.clear();
    }
    deselect_bins(app);
}

/// How a Settings ▸ General ▸ Bins choice opens a bin.
fn how_of(setting: &str) -> OpenHow {
    match setting {
        "openNewTab" => OpenHow::NewTab,
        "openNewWindow" => OpenHow::NewWindow,
        _ => OpenHow::InPlace,
    }
}

/// The double-click rule of Settings ▸ General ▸ Bins for the modifiers held.
fn open_rule(app: &FilmcraftApp) -> impl Fn(Mods) -> OpenHow + use<> {
    let g = &app.session.prefs.general;
    let (plain, command, option) = (how_of(&g.bins_double_click), how_of(&g.bins_cmd_double_click), how_of(&g.bins_opt_double_click));
    move |mods: Mods| {
        if mods.cmd {
            command
        } else if mods.alt {
            option
        } else {
            plain
        }
    }
}

/// Hand dock actions to the dock area's pass, or apply them when no pass runs.
fn dock(app: &mut FilmcraftApp, ctx: &egui::Context, actions: Vec<Action<PanelKind>>) -> Result<(), String> {
    match craft::ui::docking::request_actions(ctx, actions) {
        Ok(()) => Ok(()),
        Err(actions) => actions.into_iter().try_for_each(|action| app.apply_dock(action)),
    }
}

/// Open `bin` from `from` as `how` says. A tab or window already open on the same bin comes
/// forward; otherwise a new tab opens in the Project panel after its others, or a bin window floats.
pub(crate) fn open_bin(app: &mut FilmcraftApp, ctx: &egui::Context, from: Panel, bin: u64, how: OpenHow) -> Result<Value, String> {
    if app.session.project.search_bins.iter().any(|sb| sb.id.0 == bin) {
        return Err(tl!("A search bin lists its matches under its disclosure; it does not open in place, in a tab or in a window").into());
    }
    if app.session.project.root.find_bin(BinId(bin)).is_none() {
        return Err(format!("no bin {bin}"));
    }
    match how {
        OpenHow::NewTab => return open_tab(app, ctx, from, bin),
        OpenHow::NewWindow => {}
        _ => {
            navigate(app, from, Some(bin));
            return Ok(json!({"opened": "inPlace", "bin": bin}));
        }
    }
    let existing = app.ui.project_panel.bins.iter().find(|(n, p)| p.bin == bin && is_window(app, **n)).map(|(n, _)| PanelKind::Bin(*n));
    if let Some(panel) = existing {
        dock(app, ctx, vec![Action::activate(panel)])?;
        return Ok(json!({"opened": "window", "bin": bin, "panel": panel.id()}));
    }
    let n = new_bin_panel(app, from, bin);
    let panel = PanelKind::Bin(n);
    // a bin window's own size (its spec's float size), which the float space held from the last
    // pass cannot know for a panel that did not exist then
    let fallback;
    let space = match &app.dock_float_space {
        Some(space) => space,
        None => {
            fallback = FloatSpace::new(app.float_bounds(ctx), &DockSizes::of(ctx));
            &fallback
        }
    };
    // The window opens through the Project panel's group, which shows Project again once the window
    // leaves it, and the window takes the focus.
    let actions = vec![
        Action::open(panel, Some(PanelKind::Project)),
        Action::float(panel, space.place(crate::dock::bin_float_size())),
        Action::activate(PanelKind::Project),
        Action::activate(panel),
    ];
    dock(app, ctx, actions)?;
    Ok(json!({"opened": "window", "bin": bin, "panel": panel.id()}))
}

/// Show `bin` in a tab of the Project panel: its tab if one is open, else a new one after the others.
fn open_tab(app: &mut FilmcraftApp, ctx: &egui::Context, from: Panel, bin: u64) -> Result<Value, String> {
    let pp = &app.ui.project_panel;
    let existing = pp.tabs.iter().copied().find(|n| pp.bins.get(n).is_some_and(|p| p.bin == bin));
    let n = match existing {
        Some(n) => n,
        None => {
            let n = new_bin_panel(app, from, bin);
            app.ui.project_panel.tabs.push(n);
            n
        }
    };
    app.ui.project_panel.active_tab = Some(n);
    dock(app, ctx, vec![Action::activate(PanelKind::Project)])?;
    Ok(json!({"opened": "tab", "bin": bin, "panel": PanelKind::Bin(n).id()}))
}

/// A new bin panel on `bin`, with the view and size of the panel it was opened from; its number.
fn new_bin_panel(app: &mut FilmcraftApp, from: Panel, bin: u64) -> u32 {
    let mut state = BinState::default();
    state.settings = settings_of(app, from);
    let project = app.session.project_instance.clone();
    let pp = &mut app.ui.project_panel;
    let n = pp.next_bin;
    pp.next_bin += 1;
    pp.bins.insert(n, BinPanel { bin, state, project });
    n
}

/// Whether the bin panel `n` has no bin to show any more (its bin was deleted, its project was replaced, or it
/// was never opened in this session): the dock closes it.
pub(crate) fn bin_panel_gone(app: &FilmcraftApp, n: u32) -> bool {
    let panel = app.ui.project_panel.bins.get(&n).filter(|p| std::sync::Arc::ptr_eq(&p.project, &app.session.project_instance));
    valid_bin(app, panel.map(|p| p.bin)).is_none()
}

/// Items of a panel in display order (Select All while a search filters).
pub(crate) fn visible_items(app: &FilmcraftApp, panel: Panel) -> Vec<ItemId> {
    crate::panels::project_views::items_in_view(app, panel)
}

/// The command Select All (Cmd+A) runs with a Project panel focused: the items of the shown bin,
/// plus those of sub-bins twirled open in List view (`project.selectAll {bin, expanded}`). Items in
/// closed bins and in bins of other panels stay unselected, as in Premiere (#456). While a search
/// filters the panel, exactly the rows it shows (`project.select {items}`).
pub fn select_all_command(app: &FilmcraftApp) -> (String, Value) {
    let panel = shown_panel(app);
    let Some((view, search, expanded)) = view_state(app, panel) else { return ("project.selectAll".into(), json!({})) };
    if !search.trim().is_empty() {
        let items: Vec<u64> = visible_items(app, panel).into_iter().map(|i| i.0).collect();
        return ("project.select".into(), json!({"items": items}));
    }
    let shown = shown_bin_of(app, panel);
    let mut open = Vec::new();
    if view == BinView::List
        && let Some(bin) = app.session.project.root.find_bin(shown)
    {
        fn walk(b: &filmcraft_project::Bin, expanded: &OpenSet<ProjectKey>, out: &mut Vec<u64>, depth: usize) {
            if depth > 256 {
                return;
            }
            for c in &b.children {
                if let filmcraft_project::BinEntry::Bin(sub) = c
                    && expanded.is_open(&ProjectKey::Bin(sub.id.0))
                {
                    out.push(sub.id.0);
                    walk(sub, expanded, out, depth + 1);
                }
            }
        }
        walk(bin, expanded, &mut open, 0);
    }
    ("project.selectAll".into(), json!({"bin": shown.0, "expanded": open}))
}

// ------------------------------------------------------------------------------------ panel

/// The rows of a Project panel's menu, after the dock's own.
pub(crate) fn panel_rows(app: &FilmcraftApp, panel: Panel) -> Vec<PanelRow> {
    let command = |key: &str, id: &str| PanelRow::keyed(key.to_owned(), PanelRow::Command(id.into()));
    let with = |key: &str, id: &str, params: Value| PanelRow::keyed(key.to_owned(), PanelRow::Command(CommandRef::with_params(id, params)));
    // Rows the panel names more fully than the commands' titles in the File menu, as production named them.
    let named = |key: &str, label: &str, command: CommandRef| PanelRow::keyed(key.to_owned(), PanelRow::Labelled(label.to_string().into(), command));
    let prefs = &app.session.prefs.project_panel;
    let clear = crate::panels::project_views::clear_params(&app.session.state.project_selection, app.ui.project_panel.selected_bin);
    let mut rows = Vec::new();
    if panel == Panel::Main {
        rows.extend([
            command("closeProject", "file.closeProject"),
            command("closeAllOtherProjects", "file.closeAllOtherProjects"),
            named("saveProject", tl!("Save Project"), CommandRef::new("file.save")),
            command("revealProject", "projectPanel.revealProject"),
            PanelRow::Separator,
        ]);
    }
    let parent = (shown_bin_of(app, panel) != app.session.project.root.id).then_some(shown_bin_of(app, panel).0);
    rows.extend([
        named("newBin", tl!("New Bin"), CommandRef::with_params("file.newBin", json!({"parent": parent}))),
        named("newBinFromSelection", tl!("New Bin From Selection"), CommandRef::new("file.newBinFromSelection")),
        named("newSearchBin", tl!("New Search Bin"), CommandRef::new("file.newSearchBin")),
        command("rename", "projectPanel.rename"),
        named("delete", tl!("Delete"), CommandRef::with_params("project.delete", clear.unwrap_or_else(|| json!({"items": []})))),
        PanelRow::Separator,
        command("automateToSequence", "clip.automateToSequence"),
        command("find", "edit.find"),
        PanelRow::Separator,
        command("view.List", "projectPanel.viewList"),
        command("view.Icon", "projectPanel.viewIcon"),
        command("view.Freeform", "projectPanel.viewFreeform"),
        PanelRow::Separator,
    ]);
    // Hover Scrub stands among the thumbnail rows, before the pointing-device row, as production orders them.
    for (key, on) in [("previewArea", prefs.preview_area), ("thumbnails", prefs.thumbnails), ("thumbnailsShowEffects", prefs.thumbnails_show_effects)] {
        rows.push(with(key, "project.view.set", json!({key: !on})));
    }
    rows.push(command("hoverScrub", "projectPanel.hoverScrub"));
    rows.push(with("thumbnailControlsAllDevices", "project.view.set", json!({"thumbnailControlsAllDevices": !prefs.thumbnail_controls_all_devices})));
    rows.push(PanelRow::Separator);
    let fonts = FontSize::ALL.iter().map(|f| with(&format!("fontSize.{f:?}"), "project.view.set", json!({"fontSize": f}))).collect();
    rows.push(PanelRow::keyed("fontSize", PanelRow::Submenu(I18N.t(lang(), "Font Size").to_string().into(), fonts)));
    rows.push(PanelRow::Separator);
    let resort = CommandRef::with_params("project.sort", json!({"column": prefs.view.sort.column, "descending": prefs.view.sort.descending}));
    rows.push(named("refreshSortOrder", tl!("Refresh Sort Order"), resort));
    rows.push(PanelRow::Separator);
    rows.push(command("metadataDisplay", "projectPanel.metadataDisplay"));
    rows.push(command("saveViewPreset", "project.viewPreset.save"));
    rows.push(command("saveViewPresetAs", "projectPanel.saveViewPresetAs"));
    let presets = prefs
        .presets
        .iter()
        .enumerate()
        .filter(|(_, p)| p.is_some())
        .map(|(i, _)| with(&format!("restoreViewPreset.{}", i + 1), "project.viewPreset.restore", json!({"slot": i + 1})))
        .collect();
    rows.push(PanelRow::keyed("restoreViewPreset", PanelRow::Submenu(I18N.t(lang(), "Restore View Preset").to_string().into(), presets)));
    rows.push(command("manageViewPresets", "projectPanel.manageViewPresets"));
    rows.push(PanelRow::Separator);
    rows.push(command("freeformOptions", "projectPanel.freeformOptions"));
    rows
}

/// The labels and checks of the panel menu's view rows: each runs `project.view.set` with its own
/// parameters, so each names its setting and shows whether it is on, as production's rows did.
pub(crate) fn command_states(app: &FilmcraftApp, states: &mut craft::ui::runtime::commands::CommandStates) {
    use craft::ui::runtime::commands::CommandState;
    let prefs = &app.session.prefs.project_panel;
    for (key, label, on) in [
        ("previewArea", tl!("Preview Area"), prefs.preview_area),
        ("thumbnails", tl!("Thumbnails"), prefs.thumbnails),
        ("thumbnailsShowEffects", tl!("Thumbnails show effects applied"), prefs.thumbnails_show_effects),
        ("thumbnailControlsAllDevices", tl!("Thumbnail controls for all pointing devices"), prefs.thumbnail_controls_all_devices),
    ] {
        let state = CommandState::new().enabled(true).title(label.to_string()).checked(on);
        states.set(CommandRef::with_params("project.view.set", json!({key: !on})), state);
    }
    for size in FontSize::ALL {
        let state = CommandState::new().enabled(true).title(I18N.t(lang(), size.label()).to_string()).checked(prefs.view.font_size == size);
        states.set(CommandRef::with_params("project.view.set", json!({"fontSize": size})), state);
    }
    states.set(CommandRef::new("projectPanel.hoverScrub"), CommandState::new().enabled(true).checked(prefs.hover_scrub));
    // The view rows mark the shown panel's view, as production marked its current view.
    if let Some((view, ..)) = view_state(app, shown_panel(app)) {
        let views = [("projectPanel.viewList", BinView::List), ("projectPanel.viewIcon", BinView::Icon), ("projectPanel.viewFreeform", BinView::Freeform)];
        for (command, shown) in views {
            states.set(CommandRef::new(command), CommandState::new().enabled(true).checked(view == shown));
        }
    }
    // A bin's menu clears the bin it was opened on (the whole selection when the bin is in it), which
    // `project.delete` takes by id without a selection.
    if let Some(MenuTarget::Entry(ProjectKey::Bin(bin))) = app.ui.project_panel.menu.as_ref().map(|menu| &menu.target)
        && app.session.project.root.find_bin(BinId(*bin)).is_some()
    {
        states.set(CommandRef::with_params("project.delete", json!({"items": clear_targets(app, *bin)})), CommandState::new().enabled(true));
    }
}

/// What the Preview Area shows of the selected item.
struct Preview {
    key: ProjectKey,
    name: String,
    lines: Vec<String>,
    icon: IconId,
}

fn preview_of(app: &FilmcraftApp) -> Option<Preview> {
    let id = app.session.state.project_selection.first().copied()?;
    let it = app.session.project.item(id)?;
    let p = &app.session.project;
    let col = |c: &str| pp::cell(p, it, c).0;
    let (vu, au) = pp::usage(p, id);
    let lines = vec![
        format!("{}{}", I18N.t(lang(), it.type_label()), if it.has_video() { format!(", {}", col("Video Info")) } else { String::new() }),
        [col("Media Duration"), col("Frame Rate")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", "),
        col("Audio Info"),
        tlf!("Video Usage: {vu}  Audio Usage: {au}", vu, au).to_string(),
    ];
    Some(Preview { key: ProjectKey::Item(id.0), name: it.name.clone(), lines, icon: item_icon(&it.kind) })
}

/// Preview Area: the selected item's picture, from the panel's thumbnails, and its properties.
/// The Preview Area above the bin, keyed `<prefix>.previewArea` whether or not an item is selected.
fn preview_area(ui: &mut egui::Ui, key: &str, preview: Option<&Preview>, thumbnails: &Thumbnails<ProjectKey>, source: &dyn ThumbSource<ProjectKey>) {
    let Some(preview) = preview else {
        // Production keeps the area as tall as its picture with nothing selected, the quiet caption in its middle.
        let picture = craft::ui::runtime::env::Env::of(ui).tokens.size.thumb.lg;
        Row::new().fill_width().pad(Pad::Regular).align(RowAlign::Center).least_height(craft::ui::contract::LeastHeight::Points(picture)).show(ui, |ui, _| {
            Text::new(tl!("Select an item to preview it")).role(TypeRole::Caption).shade(Shade::Faint).automation_key(key.to_owned()).show(ui);
        });
        return;
    };
    // Production's preview: a large picture inset from the panel's edges, the name in the caption's strong face over
    // the muted detail lines.
    Row::new().fill_width().pad(Pad::Regular).show(ui, |ui, _| {
        Picture::painter(preview.name.clone(), ThumbAspect::new(16, 9), |cx, rect| {
            let request = ThumbRequest::for_cell(rect.width().max(rect.height()), cx.pixels_per_point());
            let state = thumbnails.state(cx.painter.ctx(), source, &preview.key, &request, Priority::VISIBLE);
            if !thumbnails.paint(cx, rect, &state, &ThumbPaint::default()) {
                cx.icon(rect, &IconSpec::svg(preview.icon.clone()));
            }
        })
        .extent(PictureSize::Thumb(ThumbSize::Large))
        .automation_key(key.to_owned())
        .show(ui);
        // The detail lines stand one caption line apart, with no gap between them.
        Stack::new().gap(Gap::None).show(ui, |ui, _| {
            let mut name = Span::new(preview.name.clone());
            name.strong = true;
            Text::styled(vec![name]).role(TypeRole::Caption).show(ui);
            for line in preview.lines.iter().filter(|line| !line.is_empty()) {
                Text::new(line.clone()).role(TypeRole::Caption).shade(Shade::Muted).show(ui);
            }
        });
    });
}

/// The List view's columns: the saved ones in their order, Name first.
fn columns_of(app: &FilmcraftApp) -> Vec<ColumnSpec> {
    let saved = &app.session.prefs.project_panel.view.columns;
    let name = saved.iter().find(|c| c.name == "Name");
    name.into_iter()
        .chain(saved.iter().filter(|c| c.name != "Name"))
        .map(|c| {
            let spec = ColumnSpec::new(column_key(&c.name), I18N.t(lang(), &c.name).to_string(), ColumnWidth::Fixed(c.width)).sortable().resizable();
            // The bin's own name column key is `name`; its header keeps production's `<prefix>.list.header.Name`.
            if column_key(&c.name) == NAME { spec.automation_part("Name") } else { spec }
        })
        .collect()
}

/// The columns Sort Icons offers, production's fixed list whatever columns the List view shows.
fn icon_sort_columns() -> Vec<ColumnSpec> {
    ["Name", "Label", "Media Type", "Frame Rate", "Media Start", "Media End", "Media Duration", "Video Info", "Audio Info", "Date Created"]
        .into_iter()
        .map(|name| ColumnSpec::new(column_key(name), I18N.t(lang(), name).to_string(), ColumnWidth::Fixed(0.0)))
        .collect()
}

/// The footer's host actions, as production orders them from the end edge: Clear and New Item (a menu, and a drop
/// target that makes a sequence from the dropped clips, #2855) between New Bin and the end edge, then Find and
/// Automate to Sequence past New Bin. Returns the end actions and the others.
fn footer_actions(app: &FilmcraftApp) -> ([FooterAction; 2], [FooterAction; 2]) {
    let clear = crate::panels::project_views::clear_params(&app.session.state.project_selection, app.ui.project_panel.selected_bin);
    // in the order of CLEAR and NEW_ITEM, then FIND and AUTOMATE
    let end = [
        FooterAction::new(IconId::new("trash"), tl!("Clear (Delete)")).key("button.project.delete").enabled(clear.is_some()),
        FooterAction::new(IconId::new("new_file"), tl!("New Item"))
            .key("button.new-item")
            .popup(PopupKind::Menu)
            .accepts_drops::<ListDrag<ProjectKey>>(|drag| drag.keys.iter().any(|key| matches!(key, ProjectKey::Item(_)))),
    ];
    let others = [
        FooterAction::new(IconId::new("search"), tl!("Find")).key("button.find"),
        FooterAction::new(IconId::new("automate"), tl!("Automate to Sequence"))
            .key("button.clip.automateToSequence")
            .enabled(app.session.is_enabled("clip.automateToSequence")),
    ];
    (end, others)
}

/// What a drag of the panel's rows carries to other panels: the dragged items, else the bins.
fn payload_of(drag: &ListDrag<ProjectKey>) -> Option<DragPayload> {
    let items: Vec<ItemId> = drag.keys.iter().filter_map(|k| if let ProjectKey::Item(i) = k { Some(ItemId(*i)) } else { None }).collect();
    if !items.is_empty() {
        return Some(DragPayload::Item(items));
    }
    let bins: Vec<BinId> = drag.keys.iter().filter_map(|k| if let ProjectKey::Bin(b) = k { Some(BinId(*b)) } else { None }).collect();
    (!bins.is_empty()).then_some(DragPayload::Bin(bins))
}

/// The entry `id` of the engine's selection names: bins and items share one id space, and the selection holds both.
fn key_of(project: &filmcraft_project::Project, id: ItemId) -> ProjectKey {
    let bin = || project.root.find_bin(BinId(id.0)).is_some() || project.search_bins.iter().any(|bin| bin.id.0 == id.0);
    if project.item(id).is_none() && bin() { ProjectKey::Bin(id.0) } else { ProjectKey::Item(id.0) }
}

/// A bin selected alone stops counting once anything (Select All, `project.select`) fills the engine's selection, so
/// Clear cannot take it along (#4382).
pub(crate) fn settle_selected_bin(app: &mut FilmcraftApp) {
    if !app.session.state.project_selection.is_empty() {
        app.ui.project_panel.selected_bin = None;
    }
}

/// Take the bins out of the selection and leave the items: a panel that goes to another bin no longer shows them.
fn deselect_bins(app: &mut FilmcraftApp) {
    app.ui.project_panel.selected_bin = None;
    let project = app.session.project.clone();
    app.session.state.project_selection.retain(|id| matches!(key_of(&project, *id), ProjectKey::Item(_)));
}

/// The ids of everything selected in the panels: items and bins, or the bin selected alone.
fn selected_ids(app: &FilmcraftApp) -> Vec<u64> {
    let mut ids: Vec<u64> = app.session.state.project_selection.iter().map(|i| i.0).collect();
    ids.extend(app.ui.project_panel.selected_bin.filter(|bin| !ids.contains(bin)));
    ids
}

/// What Clear in the context menu of the item or bin `id` removes: every selected item and bin when `id` is among
/// them, else `id` alone (Premiere's rule, #4382).
fn clear_targets(app: &FilmcraftApp, id: u64) -> Vec<u64> {
    let selected = selected_ids(app);
    if selected.contains(&id) { selected } else { vec![id] }
}

/// The panels' selection as the engine holds it: the selected items and bins, else the bin selected alone. The
/// lead and anchor stay while they are still selected.
fn sync_selection(app: &mut FilmcraftApp) {
    let project = &app.session.project;
    let mut keys: Vec<ProjectKey> = app.session.state.project_selection.iter().map(|i| key_of(project, *i)).collect();
    keys.extend(app.ui.project_panel.selected_bin.map(ProjectKey::Bin));
    let held = &mut app.ui.project_panel.selection;
    if held.items != keys {
        let keep = |key: Option<ProjectKey>| key.filter(|k| keys.contains(k));
        *held = Selection::new(keys.clone(), keep(held.lead), keep(held.anchor));
    }
}

/// Write a selection the panel made back to the engine: its items, then its bins, so the commands that act on the
/// first selected item find one. A bin alone goes to `selected_bin` instead (#587).
fn apply_selection(app: &mut FilmcraftApp, selection: Selection<ProjectKey>, actions: &mut Actions) {
    let alone = if let [ProjectKey::Bin(bin)] = selection.items.as_slice() { Some(*bin) } else { None };
    let (mut keys, bins): (Vec<ProjectKey>, Vec<ProjectKey>) = selection.items.iter().partition(|k| matches!(k, ProjectKey::Item(_)));
    if alone.is_none() {
        keys.extend(bins);
    }
    let ids = ids_of(&keys);
    if ids.iter().copied().ne(app.session.state.project_selection.iter().map(|i| i.0)) {
        actions.push(("project.select".into(), json!({"items": ids})));
    }
    app.ui.project_panel.selected_bin = alone;
    app.ui.project_panel.selection = selection;
}

/// Whether one of `events` is the list's own Select All, which it runs when it has the keyboard focus: several rows
/// set at once by a key without Shift. A range takes Shift, and a marquee the pointer.
fn selects_all(ctx: &egui::Context, events: &[BinEvent<ProjectKey>]) -> bool {
    events.iter().any(|event| matches!(event, BinEvent::Selection(SelectionChange::Set(keys)) if keys.len() > 1))
        && ctx.input(|i| !i.modifiers.shift && !i.pointer.any_down() && !i.pointer.any_released())
}

/// The automation prefix of a panel's ids.
fn prefix_of(panel: Panel) -> String {
    match panel {
        Panel::Main => "project".into(),
        Panel::Bin(n) => format!("projectBin.{n}"),
    }
}

pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, panel: Panel) {
    let panel = match panel {
        Panel::Main => tab_strip(app, ui),
        bin => bin,
    };
    show_body(app, ui, panel);
}

/// The Project panel's tabs while it has bin tabs: its own ("Project: name") first, then each bin's
/// ("Bin: name") with its close button. Returns the panel of the shown tab.
fn tab_strip(app: &mut FilmcraftApp, ui: &mut egui::Ui) -> Panel {
    let project = &app.session.project;
    let instance = &app.session.project_instance;
    let pp = &mut app.ui.project_panel;
    let bins = &pp.bins;
    pp.tabs.retain(|n| bins.get(n).is_some_and(|p| std::sync::Arc::ptr_eq(&p.project, instance) && project.root.find_bin(BinId(p.bin)).is_some()));
    if pp.tabs.is_empty() {
        pp.active_tab = None;
        return Panel::Main;
    }
    let mut tabs = vec![DocumentTab::new(None, tlf!("Project: {name}", name = project.name)).closable(false).key("project.tab.project")];
    for n in &app.ui.project_panel.tabs {
        let bin = app.ui.project_panel.bins.get(n).map(|p| BinId(p.bin));
        let name = bin.and_then(|bin| project.root.find_bin(bin)).map(|bin| bin.name.clone()).unwrap_or_default();
        tabs.push(DocumentTab::new(Some(*n), tlf!("Bin: {name}", name)).closable(true).key(format!("project.tab.{n}")));
    }
    let shown = shown_tab(app);
    let selected = match shown {
        Panel::Bin(n) => Some(n),
        Panel::Main => None,
    };
    let out = DocumentTabs::new(tl!("Project"), &tabs).selected(selected).show(ui);
    for event in out.events {
        match event {
            DocumentTabsEvent::Selected(tab) | DocumentTabsEvent::Picked(tab) => app.ui.project_panel.active_tab = tab,
            DocumentTabsEvent::CloseRequested(Some(n)) => close_tab(app, n),
            _ => {}
        }
    }
    shown_tab(app)
}

/// One panel's bin: its header, view and footer.
fn show_body(app: &mut FilmcraftApp, ui: &mut egui::Ui, panel: Panel) {
    let ctx = ui.ctx().clone();
    if let Panel::Bin(n) = panel
        && bin_panel_gone(app, n)
    {
        return;
    }
    let top = top_of(app, panel);
    let prefix = prefix_of(panel);
    // A bin panel's path starts at the project file as the Project panel's does, as production's header reads
    // ("Demo.fcproj / Footage"); its first crumb is the bin the panel opened on, which is as far up as it goes.
    let mut root_label = format!("{}.fcproj", app.session.project.name);
    for name in bin_path(&app.session.project.root, top) {
        root_label.push_str(" / ");
        root_label.push_str(&name);
    }
    sync_selection(app);
    let Some(held) = state_of(app, panel).cloned() else { return };
    let mut state = held;
    state.settings = settings_of(app, panel);
    let saved_name = state.settings.widths.iter().find(|(key, _)| *key == NAME).cloned();
    let widened = widen_name(&ctx, &mut state.settings);
    let mut selection = app.ui.project_panel.selection.clone();
    // A measuring run drops the bin's one-shot requests: the real run takes them.
    let measuring = craft::ui::runtime::measure::active(&ctx);
    let rename = if shown_panel(app) == panel && !measuring { app.ui.project_panel.rename.take() } else { None };
    let reveal = if panel == Panel::Main && !measuring { app.ui.project_panel.reveal.take().map(ProjectKey::Item) } else { None };
    let prefs = app.session.prefs.project_panel.clone();
    let preview = prefs.preview_area.then(|| preview_of(app));
    let shown = shown_bin_of(app, panel);
    // the canvas width the Freeform cards wrap at, unscaled: the layout commands get the same one
    let width = ui.available_width() / state.settings.zoom.max(0.01) as f32;
    // the Freeform layout only where it shows: a large bin's layout is too slow to work out on every pass of the others
    let laid_out =
        if state.settings.view == BinView::Freeform { pp::freeform_layout(&app.session.project, Some(shown), &prefs.freeform, width) } else { Vec::new() };
    let cards: Vec<FreeformCard<ProjectKey>> = laid_out
        .into_iter()
        .filter(|c| app.session.project.item(ItemId(c.item)).is_some_and(|it| pp::listed(&app.session.project, it)))
        .map(|c| {
            let card = FreeformCard::new(ProjectKey::Item(c.item), vec2(c.x, c.y));
            match c.stack.and_then(|s| u32::try_from(s).ok()) {
                Some(stack) => card.in_stack(stack),
                None => card,
            }
        })
        .collect();
    let snap = prefs.freeform.snap.then_some(prefs.freeform.grid.max(pp::FREEFORM_GRID_MIN));
    let thumbnails = Thumbnails::<ProjectKey>::in_context(&ctx, "filmcraft.project.thumbnails", ThumbnailOptions::new());
    let (zoom_min, zoom_max) = zoom_range();
    let out = {
        let durations = state.settings.view != BinView::Freeform || prefs.freeform.show_durations;
        let model = FilmBins::new(app, top, panel == Panel::Main && state.settings.view == BinView::List, durations);
        let source = FilmThumbs { app };
        let label = if panel == Panel::Main { tl!("Project") } else { tl!("Bin") };
        let (end_actions, other_actions) = footer_actions(app);
        let mut bin = MediaBin::new(label, Bind::bound(&mut state), &model)
            .selection(Bind::bound(&mut selection))
            .thumbnails(&thumbnails, &source)
            .columns(columns_of(app))
            .sort_columns(icon_sort_columns())
            .hover_scrub(prefs.hover_scrub)
            .footer_end_actions(end_actions)
            .footer_actions(other_actions)
            .freeform(&cards)
            .snap(snap)
            .freeform_grid(snap)
            // every card at the engine's card size, as production draws them
            .freeform_card_size(Some(prefs.freeform.card_size))
            .freeform_placement(FreePlacement::Canvas)
            // production's card drag moves the card and leaves the selection alone: only a click selects
            .freeform_drag_selection(craft::ui::contract::DragSelection::Preserve)
            .zoom_range(zoom_min, zoom_max)
            .root_label(root_label)
            .search_actions([(IconId::new("search"), CommandRef::new("edit.find"))])
            .open_how(open_rule(app))
            .drag_payload(payload_of)
            .header_commands(vec![CommandRef::new("projectPanel.metadataDisplay")])
            .list_thumb_zoom(true)
            .automation_prefix(prefix.clone())
            .item_key(|key: &ProjectKey| match key {
                ProjectKey::Item(id) => format!("item.{id}"),
                ProjectKey::Bin(id) if app.session.project.search_bins.iter().any(|bin| bin.id.0 == *id) => format!("searchBin.{id}"),
                ProjectKey::Bin(id) => format!("bin.{id}"),
            })
            .reveal(reveal);
        if let Some(key) = rename {
            bin = bin.start_rename(key);
        }
        if let Some(preview) = &preview {
            let (thumbnails, source) = (&thumbnails, &source);
            let key = format!("{prefix}.previewArea");
            bin = bin.header(move |ui| preview_area(ui, &key, preview.as_ref(), thumbnails, source));
        }
        bin.show(ui)
    };
    let mut actions: Actions = Vec::new();
    let selection_changed = out.events.iter().any(|event| matches!(event, BinEvent::Selection(_)));
    if selects_all(&ctx, &out.events) {
        // Select All takes the shown items and no bin, as the command does (`select_all_command`)
        selection.items.retain(|key| matches!(key, ProjectKey::Item(_)));
    }
    let new_item = out.footer.get(NEW_ITEM).map(|button| button.rect);
    apply_events(app, &ctx, panel, width, out.events, new_item, &mut actions);
    forget_stale_hover(app, &ctx);
    // Media Browser files dropped on the bin import into the bin it shows, once the drop lands: a drag let go
    // elsewhere imports nothing.
    let zone = DropZone::new(ui.layer_id(), out.response.rect);
    if let Some(paths) = zone_target::<DragPayload, _>(ui, ui.scope_id().with(("project-files-drop", prefix.as_str())), zone, &FilesTarget(out.response.rect)) {
        let bin = shown_bin_of(app, panel).0;
        actions.push(("mediaBrowser.import".into(), json!({"paths": paths, "bin": bin, "includeProjects": false})));
    }
    match panel {
        // the settings are the preferences', written through the events
        Panel::Main => {
            let main = &mut app.ui.project_panel.main;
            main.shown = state.shown;
            main.search = state.search;
            main.expanded = state.expanded;
        }
        Panel::Bin(n) => {
            // the Name column drawn wider for a thumbnail keeps its saved width, unless it was dragged
            if let Some(drawn) = widened
                && state.settings.widths.iter().any(|(key, w)| *key == NAME && *w == drawn)
            {
                state.settings.widths.retain(|(key, _)| *key != NAME);
                if let Some(saved) = saved_name {
                    state.settings.widths.insert(0, saved);
                }
            }
            if let Some(p) = app.ui.project_panel.bins.get_mut(&n) {
                p.state = state;
            }
        }
    }
    if selection_changed {
        apply_selection(app, selection, &mut actions);
    }
    show_menu(app, ui, panel, &out.response, width);
    run(app, &ctx, actions);
}

/// A card scrubs every pass the pointer is over its picture: a hover older than that is a scrub that ended when the
/// pointer left, and it goes, so the thumbnail shows its poster frame again and a later Set Poster Frame does not take
/// the old time. A context menu opened on the card keeps it while it shows (its Set Poster Frame is that time). The
/// frames keep coming while one is held, so it goes even when nothing else moves.
fn forget_stale_hover(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(hover) = app.ui.project_panel.hover else { return };
    if app.ui.project_panel.menu.is_some() {
        return;
    }
    if ctx.cumulative_frame_nr().saturating_sub(hover.frame) > HOVER_FRESH_FRAMES {
        app.ui.project_panel.hover = None;
    } else {
        ctx.request_repaint();
    }
}

/// How many frames a hover-scrubbed time stays current after the pass that scrubbed it.
const HOVER_FRESH_FRAMES: u64 = 2;

/// The bin as a drop target of Media Browser files.
struct FilesTarget(egui::Rect);

impl DropTarget<DragPayload> for FilesTarget {
    type Drop = Vec<String>;

    fn accept(&self, payload: &DragPayload, _at: egui::Pos2, _op: DropOperation) -> Option<Vec<String>> {
        match payload {
            DragPayload::Files(paths) if !paths.is_empty() => Some(paths.iter().map(|p| p.to_string_lossy().into_owned()).collect()),
            _ => None,
        }
    }

    fn mark(&self, _drop: &Vec<String>) -> DropMark {
        DropMark::Into(self.0)
    }
}

/// Shows the context menu open in `panel`, hung from the bin's response.
fn show_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, panel: Panel, response: &egui::Response, width: f32) {
    let Some(held) = app.ui.project_panel.menu.clone().filter(|m| m.panel == panel) else { return };
    let prefix = prefix_of(panel);
    let shown = shown_bin_of(app, panel);
    let bin = (shown != app.session.project.root.id).then_some(shown.0);
    let freeform = view_state(app, panel).is_some_and(|(view, ..)| view == BinView::Freeform);
    let mut nodes: Vec<Node> = match &held.target {
        MenuTarget::Entry(ProjectKey::Bin(b)) if app.session.project.search_bins.iter().any(|sb| sb.id.0 == *b) => {
            crate::panels::project_views::search_bin_nodes(&prefix, *b)
        }
        MenuTarget::Entry(ProjectKey::Bin(b)) => crate::panels::project_views::bin_nodes(&prefix, *b, &clear_targets(app, *b)),
        MenuTarget::Entry(ProjectKey::Item(i)) => {
            // Clear takes the bins selected beside the item too; the other rows act on items only
            let clear = clear_targets(app, *i);
            let targets: Vec<u64> = clear.iter().copied().filter(|id| app.session.project.item(ItemId(*id)).is_some()).collect();
            if freeform {
                crate::panels::project_views::card_nodes(app, &prefix, ItemId(*i), (&targets, &clear), shown, width)
            } else {
                crate::panels::project_views::item_nodes(app, ItemId(*i), &targets, &clear)
            }
        }
        MenuTarget::Background if freeform => crate::panels::project_views::canvas_nodes(app, &prefix, shown, width),
        MenuTarget::Background => crate::panels::project_views::background_nodes(&prefix, bin),
        MenuTarget::NewItem => crate::panels::project_views::new_item_nodes(&prefix, bin),
    };
    if app.session.is_enabled("project.recoveryVersions") && !matches!(held.target, MenuTarget::NewItem) {
        nodes.push(Node::Separator);
        for (command, label, key) in [
            ("project.recoveryVersions", "Sequence Recovery…", "recovery"),
            ("project.recoveryRetention", "Bin Backup Limits…", "limits"),
            ("project.previewCleanup", "Preview Backup Cleanup…", "cleanup"),
        ] {
            nodes.push(super::project_views::row(command, json!({}), label, format!("{prefix}.backups.{key}")));
        }
    }
    let mut open = true;
    let shown_menu =
        Menu::context(tl!("Project"), response).anchor(held.anchor).open(Bind::bound(&mut open)).show(ui, |ui, _| craft::menu::context::rows(ui, &nodes));
    if shown_menu.output.closed.is_some() {
        open = false;
    }
    if !open {
        app.ui.project_panel.menu = None;
    }
}

/// The bin `into` names for a drop (`None`: the shown bin), as `project.moveToBin` takes it
/// (null: the root).
fn drop_bin(app: &FilmcraftApp, panel: Panel, into: Option<&ProjectKey>) -> Option<u64> {
    let bin = match into {
        Some(ProjectKey::Bin(b)) => BinId(*b),
        _ => shown_bin_of(app, panel),
    };
    (bin != app.session.project.root.id).then_some(bin.0)
}

fn ids_of(keys: &[ProjectKey]) -> Vec<u64> {
    keys.iter().map(|(ProjectKey::Bin(id) | ProjectKey::Item(id))| *id).collect()
}

/// What the bin of `panel` reported this pass; `width` is the Freeform canvas width.
fn apply_events(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    panel: Panel,
    width: f32,
    events: Vec<BinEvent<ProjectKey>>,
    new_item: Option<egui::Rect>,
    actions: &mut Actions,
) {
    let main = panel == Panel::Main;
    for event in events {
        match event {
            BinEvent::Activate(ProjectKey::Item(id)) => {
                if let Some(kind) = app.session.project.item(ItemId(id)).map(|it| it.kind.clone()) {
                    actions.extend(crate::panels::project_views::activate_commands(ItemId(id), &kind));
                }
            }
            BinEvent::OpenBin { key: ProjectKey::Bin(bin), how, .. } => {
                // in place, the bin's state already shows it
                if how == OpenHow::InPlace {
                    deselect_bins(app);
                } else if let Err(e) = open_bin(app, ctx, panel, bin, how) {
                    app.ui.status = e;
                }
            }
            BinEvent::Navigate(_) => deselect_bins(app),
            BinEvent::View(view) if main => actions.push(("project.view.set".into(), json!({"view": view_mode(view)}))),
            // a drag's in-flight value is its gesture's: the preference is written once, when it
            // commits, and not at all when it is cancelled
            BinEvent::Zoom(edit) if main => match (edit.phase(), edit.value()) {
                // the held drag shows its zoom in the next passes too, which read the settings again
                (Some(GesturePhase::Begin | GesturePhase::Update), Some(zoom)) => app.ui.project_panel.zoom_drag = Some(*zoom),
                (Some(GesturePhase::Cancel), _) => app.ui.project_panel.zoom_drag = None,
                (None | Some(GesturePhase::Commit), Some(zoom)) => {
                    app.ui.project_panel.zoom_drag = None;
                    actions.push(("project.view.set".into(), json!({"iconSize": zoom * card_side()})));
                }
                _ => {}
            },
            BinEvent::Column(ColumnEvent::Resized { key, width, settled: true }) if main => {
                actions.push(("project.columns.resize".into(), json!({"column": column_name(&key), "width": width})));
            }
            BinEvent::Column(ColumnEvent::Sort { key, descending, .. }) if main => {
                actions.push(("project.sort".into(), json!({"column": column_name(&key), "descending": descending})));
            }
            BinEvent::Column(ColumnEvent::Reset) if main => {
                let columns: Vec<Value> =
                    app.session.prefs.project_panel.view.columns.iter().map(|c| json!({"name": c.name, "width": pp::default_width(&c.name)})).collect();
                actions.push(("project.columns.set".into(), json!({"columns": columns})));
            }
            BinEvent::IconSort(sort) if main => {
                let (column, descending) = sort.map_or((String::new(), false), |s| (column_name(&s.key), s.descending));
                actions.push(("project.view.set".into(), json!({"iconSort": {"column": column, "descending": descending}})));
            }
            BinEvent::Rename { key, text, .. } => commit_rename(app, key, &text),
            BinEvent::Drop { items, into, .. } => {
                let bin = drop_bin(app, panel, into.as_ref());
                actions.push(("project.moveToBin".into(), json!({"items": ids_of(&items), "bin": bin})));
            }
            BinEvent::Remove(keys) => {
                app.ui.project_panel.rename = None;
                // The list names the row clicked last when it is not selected (a bin Ctrl/Cmd-clicked out of the
                // selection, or clicked before Select All): Delete then takes the selection, as Clear does (#4382).
                let (named, selected) = (ids_of(&keys), selected_ids(app));
                let ids = if selected.is_empty() || named.iter().any(|id| selected.contains(id)) { named } else { selected };
                actions.push(("project.delete".into(), json!({"items": ids})));
            }
            BinEvent::Scrub { key: ProjectKey::Item(id), fraction, .. } => {
                if let Some(time) = crate::panels::project_views::hover_time(&app.session.project, ItemId(id), fraction) {
                    app.ui.project_panel.hover = Some(Hover { item: id, time: time.0, frame: ctx.cumulative_frame_nr() });
                }
            }
            BinEvent::FreeformMoved { keys, to, .. } => {
                let items = ids_of(&keys);
                if let Some(lead) = to.first() {
                    actions.push(("project.freeform.move".into(), json!({"items": items, "x": lead.x.max(0.0), "y": lead.y.max(0.0), "width": width})));
                }
            }
            BinEvent::Footer { action, .. } => match action {
                CLEAR => {
                    if let Some(params) = crate::panels::project_views::clear_params(&app.session.state.project_selection, app.ui.project_panel.selected_bin) {
                        app.ui.project_panel.rename = None;
                        actions.push(("project.delete".into(), params));
                    }
                }
                NEW_ITEM => {
                    // Production's menu hangs from the button, however it was pressed.
                    let anchor = new_item.map_or(Anchor::Pointer, Anchor::Rect);
                    app.ui.project_panel.menu = Some(HeldMenu { panel, target: MenuTarget::NewItem, anchor });
                }
                FIND => actions.push(("edit.find".into(), json!({}))),
                AUTOMATE => actions.push(("clip.automateToSequence".into(), json!({}))),
                _ => {}
            },
            BinEvent::FooterDrop { action: NEW_ITEM, keys, .. } => {
                let items: Vec<u64> = keys.iter().filter_map(|k| if let ProjectKey::Item(i) = k { Some(*i) } else { None }).collect();
                actions.push(("file.newSequenceFromClip".into(), json!({"items": items})));
            }
            BinEvent::NewBin => {
                let shown = shown_bin_of(app, panel);
                let parent = (shown != app.session.project.root.id).then_some(shown.0);
                actions.push(("file.newBin".into(), json!({"parent": parent})));
            }
            BinEvent::BackgroundActivate => {
                // the panel's own bin, so a floating bin window imports into the bin it shows; the root's import goes
                // to the default
                let shown = shown_bin_of(app, panel);
                let params = if shown == app.session.project.root.id { json!({}) } else { json!({"bin": shown.0}) };
                actions.push(("file.import".into(), params));
            }
            BinEvent::BackgroundMenu(at) => app.ui.project_panel.menu = Some(HeldMenu { panel, target: MenuTarget::Background, anchor: Anchor::Point(at) }),
            BinEvent::ContextMenu(request) => {
                // A click's menu opens at the pointer, as production's; a key's at the item.
                let anchor = Anchor::Point(request.pointer.unwrap_or(request.at));
                app.ui.project_panel.menu = Some(HeldMenu { panel, target: MenuTarget::Entry(request.key), anchor });
            }
            _ => {}
        }
    }
}

fn run(app: &mut FilmcraftApp, ctx: &egui::Context, actions: Actions) {
    for (cmd, p) in actions {
        if let Err(e) = crate::menus::invoke(app, ctx, &cmd, p) {
            app.ui.status = e;
        }
    }
}

/// The names of the bins from the root down to `target` (empty at the root).
pub fn bin_path(root: &filmcraft_project::Bin, target: BinId) -> Vec<String> {
    fn walk(b: &filmcraft_project::Bin, target: BinId, path: &mut Vec<String>) -> bool {
        for c in &b.children {
            if let filmcraft_project::BinEntry::Bin(sub) = c {
                path.push(sub.name.clone());
                if sub.id == target || walk(sub, target, path) {
                    return true;
                }
                path.pop();
            }
        }
        false
    }
    let mut p = Vec::new();
    if root.id != target {
        walk(root, target, &mut p);
    }
    p
}

/// The bin containing bin `id` (None at the root).
pub fn parent_bin(root: &filmcraft_project::Bin, id: BinId) -> Option<BinId> {
    for c in &root.children {
        if let filmcraft_project::BinEntry::Bin(b) = c {
            if b.id == id {
                return Some(root.id);
            }
            if let Some(p) = parent_bin(b, id) {
                return Some(p);
            }
        }
    }
    None
}

/// Thumbnail times are cached on a quarter-second grid.
pub fn quantize(t: filmcraft_time::Tick) -> filmcraft_time::Tick {
    let q = filmcraft_time::TICKS_PER_SECOND / 4;
    filmcraft_time::Tick((t.0 / q) * q)
}

pub const NEW_ITEMS: [(&str, &str); 8] = [
    ("Sequence…", "file.newSequence"),
    ("Adjustment Layer…", "file.newAdjustmentLayer"),
    ("Bars and Tone…", "file.newBarsAndTone"),
    ("Black Video…", "file.newBlackVideo"),
    ("Color Matte…", "file.newColorMatte"),
    ("Universal Counting Leader…", "file.newCountingLeader"),
    ("Transparent Video…", "file.newTransparentVideo"),
    ("Demo Footage", "file.importDemoFootage"),
];

/// The bin of a New Item menu action (`{"bin": .., "newItem": true}`, nothing else): `Some(None)` is
/// the root, as in the engine (`bin` null). The dialogs of Sequence and Color Matte open with it
/// instead of the shown bin; the same params without the marker still run the command directly.
pub fn bin_only(params: &Value) -> Option<Option<u64>> {
    let m = params.as_object().filter(|m| m.len() == 2 && m.get("newItem") == Some(&Value::Bool(true)))?;
    let bin = m.get("bin")?;
    if bin.is_null() { Some(None) } else { bin.as_u64().map(Some) }
}

// ------------------------------------------------------------------------------------ commands

/// The engine's thumbnail size range as `MediaBin` takes it: factors of the card thumbnail side.
fn zoom_range() -> (f64, f64) {
    let side = card_side();
    (f64::from(pp::ICON_SIZE_MIN) / side, f64::from(pp::ICON_SIZE_MAX) / side)
}

/// The panels' thumbnail size steps: the engine's range and key step, Reset at the default size.
fn zoom_steps() -> craft::ui::tile_grid::TileZoom {
    let (min, max) = zoom_range();
    let default = f64::from(pp::ViewSettings::default().icon_size) / card_side();
    craft::ui::tile_grid::TileZoom::bounded(min, max, f64::from(pp::ICON_SIZE_KEY_STEP), default)
}

/// Project panel UI commands routed from `projectPanel.*` (see `panels::keyboard`). The bin zoom
/// keys are the framework's `MediaBinCommand` set (`mediaBin.zoom_in` / `mediaBin.zoom_out`).
pub fn route(app: &mut FilmcraftApp, ctx: &egui::Context, op: &str, params: &Value) -> Option<Result<Value, String>> {
    let panel = shown_panel(app);
    Some(match op {
        "viewList" | "viewIcon" | "viewFreeform" | "toggleView" => {
            let current = view_state(app, panel).map_or(BinView::List, |(view, ..)| view);
            let view = match op {
                "viewList" => BinView::List,
                "viewIcon" => BinView::Icon,
                "viewFreeform" => BinView::Freeform,
                _ if current == BinView::List => BinView::Icon,
                _ => BinView::List,
            };
            match panel {
                Panel::Main => {
                    app.session.execute("project.view.set", json!({"view": view_mode(view)})).map(|_| json!({"view": view})).map_err(|e| e.to_string())
                }
                Panel::Bin(_) => {
                    if let Some(state) = state_mut(app, panel) {
                        state.settings.view = view;
                    }
                    Ok(json!({"view": view}))
                }
            }
        }
        "hoverScrub" => {
            let on = !app.session.prefs.project_panel.hover_scrub;
            app.session.execute("project.view.set", json!({"hoverScrub": on})).map(|_| json!({"hoverScrub": on})).map_err(|error| error.to_string())
        }
        "zoomIn" | "zoomOut" => {
            use craft::ui::tile_grid::ZoomStep;
            let step = if op.ends_with("zoomIn") { ZoomStep::In } else { ZoomStep::Out };
            let next = zoom_steps().step(settings_of(app, panel).zoom, step);
            match panel {
                Panel::Main => {
                    app.session.execute("project.view.set", json!({"iconSize": next * card_side()})).map(|_| json!({"zoom": next})).map_err(|e| e.to_string())
                }
                Panel::Bin(_) => {
                    if let Some(state) = state_mut(app, panel) {
                        state.settings.zoom = next;
                    }
                    Ok(json!({"zoom": next}))
                }
            }
        }
        "markIn" | "markOut" => hover_mark(app, ctx, op == "markIn"),
        "rename" => start_rename(app, params),
        "queueBin" => {
            let target = match params.get("bin").filter(|value| !value.is_null()) {
                Some(value) => match value.as_u64() {
                    Some(bin) => Some(bin),
                    None => return Some(Err(tlf!("bin must be a Project bin id, not {value}", value))),
                },
                None => app.ui.project_panel.selected_bin,
            };
            let Some(bin) = target else {
                return Some(Err(tl!("Select a bin in the Project panel").into()));
            };
            if app.session.project.root.find_bin(filmcraft_engine::project::BinId(bin)).is_none() {
                return Some(Err(tlf!("No Project bin {bin}", bin)));
            }
            let ex = &app.ui.export;
            let mut queue_params = json!({"bin": bin, "settings": ex.settings});
            if !ex.location.is_empty() {
                queue_params["path"] = json!(ex.location);
            }
            if ex.preset != crate::panels::export_mode::CUSTOM {
                queue_params["preset"] = json!(ex.preset);
            }
            app.session.execute("export.queue.addBin", queue_params).map_err(|e| e.to_string()).inspect(|result| {
                let added = result["added"].as_array().map_or(0, Vec::len);
                let skipped = result["skipped"].as_array().map(Vec::as_slice).unwrap_or_default();
                app.ui.status = if skipped.is_empty() {
                    tlf!("{added} added to the export queue", added)
                } else {
                    // name each skipped item and why, as the command reports them
                    let details = skipped
                        .iter()
                        .map(|entry| {
                            let reason = entry["reason"].as_str().unwrap_or_default();
                            let reason = if let Some(format) = reason.strip_suffix(" export requires picture") {
                                tlf!("{format} export requires picture", format)
                            } else if let Some(format) = reason.strip_suffix(" export requires sound") {
                                tlf!("{format} export requires sound", format)
                            } else {
                                crate::i18n::t(reason).to_owned()
                            };
                            match entry["name"].as_str() {
                                Some(name) => tlf!("{name} ({reason})", name, reason),
                                None => reason,
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                    let skipped = skipped.len();
                    tlf!("{added} added to the export queue, {skipped} skipped: {details}", added, skipped, details)
                };
            })
        }
        "openBin" => {
            let Some(bin) = params.get("bin").and_then(Value::as_u64).or(app.ui.project_panel.selected_bin) else {
                return Some(Err("need `bin` (or select a bin)".into()));
            };
            let how = match params.get("how").and_then(Value::as_str) {
                Some("inPlace" | "openInPlace") => OpenHow::InPlace,
                Some("newTab" | "tab" | "openNewTab") => OpenHow::NewTab,
                Some("newWindow" | "window" | "openNewWindow") => OpenHow::NewWindow,
                Some(other) => return Some(Err(format!("unknown bin open mode `{other}`"))),
                // no `how`: as a double-click with these modifiers (Settings ▸ General ▸ Bins)
                None => {
                    let flag = |k: &str| params.get(k).and_then(Value::as_bool).unwrap_or(false);
                    open_rule(app)(Mods { cmd: flag("command"), alt: flag("alt"), ..Mods::NONE })
                }
            };
            open_bin(app, ctx, panel, bin, how)
        }
        "up" => {
            let shown = shown_bin_of(app, panel);
            let parent = if shown == top_of(app, panel) { None } else { parent_bin(&app.session.project.root, shown) };
            navigate(app, panel, parent.map(|b| b.0));
            Ok(json!({"bin": shown_bin_of(app, panel).0}))
        }
        // `tab` names a bin tab by its place in the Project panel's strip (0 is the first bin tab); without it, the
        // focused bin panel's tab closes.
        "closeBinTab" if params.get("tab").is_some() => {
            let tab = params.get("tab").and_then(Value::as_u64).and_then(|at| usize::try_from(at).ok());
            match tab.and_then(|at| app.ui.project_panel.tabs.get(at).copied()) {
                Some(n) => {
                    close_tab(app, n);
                    Ok(Value::Null)
                }
                None => Err("no such bin tab".into()),
            }
        }
        "closeBinTab" => match panel {
            Panel::Bin(n) if app.ui.project_panel.tabs.contains(&n) => {
                close_tab(app, n);
                Ok(Value::Null)
            }
            Panel::Bin(n) => dock(app, ctx, vec![Action::close(PanelKind::Bin(n))]).map(|()| Value::Null),
            Panel::Main => Err("focus a bin panel to close it".into()),
        },
        "metadataDisplay" => {
            super::project_dialogs::open_metadata_display(app, ctx);
            Ok(Value::Null)
        }
        "saveViewPresetAs" => {
            super::project_dialogs::open_save_preset(app, ctx);
            Ok(Value::Null)
        }
        "manageViewPresets" => {
            super::project_dialogs::open_manage_presets(app, ctx);
            Ok(Value::Null)
        }
        "freeformOptions" => {
            super::project_forms::open_freeform_options(app, ctx);
            Ok(Value::Null)
        }
        "saveArrangement" => {
            // the canvas the menu was opened on, which may be a bin panel's; a `bin` that is not a
            // bin id, or names no bin, is refused, as the engine would save to the root bin instead
            // (an omitted or null `bin` is the shown view's)
            let given = params.get("bin").filter(|v| !v.is_null());
            let id = given.map(|v| v.as_u64().ok_or_else(|| format!("`bin` is a bin id, not {v}")));
            if let Some(Err(e)) = id {
                Err(e)
            } else if let Some(Ok(b)) = id
                && app.session.project.root.find_bin(BinId(b)).is_none()
            {
                Err(format!("no bin {b}"))
            } else {
                let bin = id.and_then(Result::ok).unwrap_or_else(|| shown_bin_of(app, panel).0);
                let width = params.get("width").and_then(Value::as_f64).map(|w| w as f32);
                super::project_forms::open_save_arrangement(app, ctx, bin, width);
                Ok(Value::Null)
            }
        }
        "revealProject" => {
            let Some(p) = app.session.path.clone() else { return Some(Err("the project has not been saved".into())) };
            craft::ui::runtime::open::request_open(ctx, craft::ui::runtime::open::OpenRequest::Reveal(p.clone().into()));
            Ok(json!({"path": p}))
        }
        "newPanel" => {
            // a second Project panel: the project's root in a floating bin panel
            let root = app.session.project.root.id.0;
            open_bin(app, ctx, panel, root, OpenHow::NewWindow)
        }
        "forItems" => {
            // a menu row on items: select them, then run the row's command (Premiere's rule)
            let Some(command) = params.get("command").and_then(Value::as_str) else { return Some(Err("need `command`".into())) };
            let items = params.get("items").cloned().unwrap_or_else(|| json!([]));
            let then = params.get("params").cloned().unwrap_or_else(|| json!({}));
            crate::menus::invoke(app, ctx, "project.select", json!({"items": items})).and_then(|_| crate::menus::invoke(app, ctx, command, then))
        }
        "sequenceSettings" => {
            // the dialog edits the active sequence: the item opens first, as in Premiere
            let Some(item) = params.get("item").and_then(Value::as_u64) else { return Some(Err("need `item`".into())) };
            crate::menus::invoke(app, ctx, "sequence.open", json!({"item": item})).and_then(|_| crate::menus::invoke(app, ctx, "sequence.settings", json!({})))
        }
        "moveUp" | "moveDown" | "moveLeft" | "moveRight" | "moveHome" | "moveEnd" | "movePageUp" | "movePageDown" | "extendUp" | "extendDown"
        | "extendLeft" | "extendRight" => move_selection(app, panel, op),
        _ => return None,
    })
}

/// Move Selection and Extend Selection (`projectPanel.move*`, `projectPanel.extend*`), which saved shortcuts may
/// name: the selection steps through the shown panel's items in display order. In List view Up and Down step a row
/// and Left and Right stay; in Icon and Freeform views every direction steps one card in reading order, as the bin
/// reports no column count. A page is ten steps; Extend keeps the first selected item as the anchor.
fn move_selection(app: &mut FilmcraftApp, panel: Panel, op: &str) -> Result<Value, String> {
    const PAGE: isize = 10;
    let items = visible_items(app, panel);
    let Some(last_index) = items.len().checked_sub(1) else { return Ok(json!({"items": []})) };
    let list = view_state(app, panel).is_none_or(|(view, ..)| view == BinView::List);
    let across = if list { 0 } else { 1 };
    let (step, extend): (Option<isize>, bool) = match op {
        "moveUp" => (Some(-1), false),
        "moveDown" => (Some(1), false),
        "moveLeft" => (Some(-across), false),
        "moveRight" => (Some(across), false),
        "movePageUp" => (Some(-PAGE), false),
        "movePageDown" => (Some(PAGE), false),
        "extendUp" => (Some(-1), true),
        "extendDown" => (Some(1), true),
        "extendLeft" => (Some(-across), true),
        "extendRight" => (Some(across), true),
        _ => (None, false),
    };
    // the bins selected beside the items take no part: only items are stepped through
    let selection: Vec<ItemId> = app.session.state.project_selection.iter().copied().filter(|id| app.session.project.item(*id).is_some()).collect();
    let at = |id: Option<&ItemId>| id.and_then(|id| items.iter().position(|item| item == id));
    let target = match (step, at(selection.last())) {
        (None, _) if op == "moveHome" => 0,
        (None, _) => last_index,
        (Some(d), Some(i)) => i.saturating_add_signed(d).min(last_index),
        (Some(d), None) if d < 0 => last_index,
        (Some(_), None) => 0,
    };
    let chosen: Vec<ItemId> = if extend {
        let anchor = at(selection.first()).unwrap_or(target);
        let span = items.get(anchor.min(target)..=anchor.max(target)).unwrap_or_default();
        // the anchor first and the moving end last
        if target < anchor { span.iter().rev().copied().collect() } else { span.to_vec() }
    } else {
        items.get(target).copied().into_iter().collect()
    };
    let ids: Vec<u64> = chosen.iter().map(|item| item.0).collect();
    app.session.execute("project.select", json!({"items": ids})).map_err(|e| e.to_string())?;
    Ok(json!({"items": ids}))
}

/// I / O over a hover-scrubbed card set that item's In / Out at the hovered time; otherwise the
/// keys keep their usual meaning (Mark In / Out).
fn hover_mark(app: &mut FilmcraftApp, ctx: &egui::Context, is_in: bool) -> Result<Value, String> {
    let fresh = app.ui.project_panel.hover.filter(|h| ctx.cumulative_frame_nr().saturating_sub(h.frame) <= HOVER_FRESH_FRAMES);
    let Some(h) = fresh else {
        let id = if is_in { "markers.markIn" } else { "markers.markOut" };
        return app.session.execute(id, json!({})).map_err(|e| e.to_string());
    };
    let key = if is_in { "in" } else { "out" };
    app.session.execute("project.setMarks", json!({"item": h.item, key: h.time})).map_err(|e| e.to_string())?;
    Ok(json!({"item": h.item, key: h.time}))
}

fn start_rename(app: &mut FilmcraftApp, params: &Value) -> Result<Value, String> {
    let item = params.get("item").and_then(Value::as_u64);
    let bin = params.get("bin").and_then(Value::as_u64);
    let (item, bin) = match (item, bin) {
        (None, None) => match (app.session.state.project_selection.first(), app.ui.project_panel.selected_bin) {
            // the selection wins over a bin clicked earlier; its first entry is a bin when no item is selected
            (Some(i), _) => match key_of(&app.session.project, *i) {
                ProjectKey::Item(item) => (Some(item), None),
                ProjectKey::Bin(bin) => (None, Some(bin)),
            },
            (None, Some(b)) => (None, Some(b)),
            _ => return Err("select an item or bin to rename".into()),
        },
        x => x,
    };
    let key = match (item, bin) {
        (Some(i), _) => app.session.project.item(ItemId(i)).map(|_| ProjectKey::Item(i)).ok_or("no such item")?,
        (_, Some(b)) => app.session.project.root.find_bin(BinId(b)).map(|_| ProjectKey::Bin(b)).ok_or("no such bin")?,
        _ => return Err("rename needs an item or a bin".to_string()),
    };
    app.ui.project_panel.rename = Some(key);
    Ok(json!({"item": item, "bin": bin}))
}

/// New Bin from a menu, a shortcut or the panel's buttons (no `name`): make a "New Bin" in `parent`
/// (left out: the bin the panel the user works in shows; null: the project's root) and start
/// renaming it, so its name can be typed right away (#456). Agents pass `name` to `file.newBin` to
/// name the bin directly.
pub fn new_bin(app: &mut FilmcraftApp, params: &Value) -> Result<Value, String> {
    let panel = shown_panel(app);
    let shown = shown_bin_of(app, panel);
    let parent = match params.get("parent") {
        None => (shown != app.session.project.root.id).then_some(shown.0),
        Some(Value::Null) => None,
        Some(p) => Some(p.as_u64().ok_or("`parent` must be a bin id")?),
    };
    let r = app.session.execute("file.newBin", json!({"name": tl!("New Bin"), "parent": parent})).map_err(|e| e.to_string())?;
    let bin = r.get("bin").and_then(Value::as_u64).ok_or("the new bin has no id")?;
    // a bin made inside a collapsed bin of the list opens it, so the name field is visible
    if let Some(p) = parent
        && let Some(state) = state_mut(app, panel)
    {
        state.expanded.set(&ProjectKey::Bin(p), true);
    }
    // Clicking a bin already clears the item selection so Clear targets the bin (#587). New Bin
    // must do the same: leftover clips would otherwise steal the trash button and Delete.
    let _ = app.session.execute("project.select", json!({"items": []}));
    app.ui.project_panel.selected_bin = Some(bin);
    app.ui.project_panel.rename = Some(ProjectKey::Bin(bin));
    Ok(r)
}

/// Destination of imports and of New Item / File ▸ New without a bin of their own: the bin the
/// Project panel shows, its bin tab included. A focused bin window docked in its group counts; a floating one does not, so
/// File ▸ New still lands in the bin the Project panel shows while a bin window has focus (#4093).
/// A floating panel's own New Item and Import pass its bin.
pub(crate) fn import_bin(app: &FilmcraftApp) -> BinId {
    let panel = match shown_panel(app) {
        Panel::Bin(n) if is_window(app, n) => shown_tab(app),
        panel => panel,
    };
    shown_bin_of(app, panel)
}

/// The bin the panel the user works in shows, `None` at the project's root: where a New Item or
/// File ▸ New puts what it makes.
pub fn shown_bin(app: &FilmcraftApp) -> Option<u64> {
    let bin = import_bin(app);
    (bin != app.session.project.root.id).then_some(bin.0)
}

/// Commit an in-place rename of `key` to `text`.
pub(crate) fn commit_rename(app: &mut FilmcraftApp, key: ProjectKey, text: &str) {
    let name = text.trim().to_string();
    if name.is_empty() {
        return;
    }
    let res = match key {
        ProjectKey::Item(i) if app.session.project.item(ItemId(i)).is_some_and(|x| x.name != name) => {
            app.session.execute("clip.rename", json!({"item": i, "name": name}))
        }
        ProjectKey::Bin(b) if app.session.project.root.find_bin(BinId(b)).is_some_and(|x| x.name != name) => {
            app.session.execute("project.renameBin", json!({"bin": b, "name": name}))
        }
        _ => return,
    };
    if let Err(e) = res {
        app.ui.status = e.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bin panel's keyboard order (Select All while filtered, Move and Extend Selection) follows the sort it draws
    /// with, its own, not the Project panel's.
    #[test]
    fn a_bin_panel_steps_through_its_items_in_its_own_sort() {
        let mut session = filmcraft_engine::Session::default();
        session.execute("file.openDemoProject", json!({})).unwrap();
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.session.execute("project.view.set", json!({"view": "list"})).unwrap();
        app.session.execute("project.sort", json!({"column": "Name", "descending": false})).unwrap();
        // the demo's items sit in bins: both panels show the fullest one
        let fullest = |bin: &filmcraft_project::Bin| bin.children.iter().filter(|e| matches!(e, filmcraft_project::BinEntry::Item(_))).count();
        let bin = app
            .session
            .project
            .root
            .children
            .iter()
            .filter_map(|e| if let filmcraft_project::BinEntry::Bin(b) = e { Some(b) } else { None })
            .max_by_key(|b| fullest(b))
            .map(|b| b.id.0);
        let bin = bin.unwrap_or(app.session.project.root.id.0);
        navigate(&mut app, Panel::Main, Some(bin));
        let n = new_bin_panel(&mut app, Panel::Main, bin);
        let panel = app.ui.project_panel.bins.get_mut(&n).unwrap();
        panel.state.settings.view = BinView::List;
        panel.state.settings.sort = Some(ColumnSort::new(NAME, true));
        let main = visible_items(&app, Panel::Main);
        assert!(main.len() > 1, "the premise: several items to order");
        let mut descending = main.clone();
        descending.reverse();
        assert_eq!(visible_items(&app, Panel::Bin(n)), descending);
    }

    /// An app whose project holds one clip per `(name, bytes)`, in that order, shown in the List view sorted by File
    /// Size ascending.
    fn app_with_sizes(clips: &[(&str, u64)]) -> (FilmcraftApp, Vec<ItemId>) {
        let mut session = filmcraft_engine::Session::default();
        let mut project = (*session.project).clone();
        let ids: Vec<ItemId> = clips
            .iter()
            .map(|(name, bytes)| {
                let info = filmcraft_media::MediaInfo {
                    name: format!("{name}.mov"),
                    kind: filmcraft_media::MediaKind::Movie,
                    duration: filmcraft_time::Tick(filmcraft_time::TICKS_PER_SECOND),
                    video: None,
                    audio_streams: Vec::new(),
                    container: "mov".into(),
                    start_timecode: None,
                    drop_frame_timecode: false,
                    file_size: Some(*bytes),
                };
                let clip = filmcraft_project::MediaClip {
                    media: filmcraft_project::MediaRef::File { path: format!("{name}.mov") },
                    info,
                    interpret: Default::default(),
                    mark_in: None,
                    mark_out: None,
                    markers: vec![],
                    offline: false,
                    proxy: None,
                    proxy_made_from: None,
                    identity: None,
                    last_read: None,
                };
                project.add_item(name, filmcraft_project::Label::Iris, filmcraft_project::ItemKind::Media(Box::new(clip)), None)
            })
            .collect();
        session.project = std::sync::Arc::new(project);
        let mut app = FilmcraftApp::new(session, &egui::Context::default());
        app.session.execute("project.view.set", json!({"view": "list"})).unwrap();
        app.session.execute("project.sort", json!({"column": "File Size", "descending": false})).unwrap();
        (app, ids)
    }

    /// The premise of the File Size tests: the sizes' shown texts, in the order of their bytes, do not sort as text
    /// in that order, so only a sort by value gives it.
    fn assert_text_order_differs_from_byte_order(app: &FilmcraftApp, by_bytes: &[ItemId]) {
        let texts: Vec<String> = by_bytes.iter().map(|id| pp::cell(&app.session.project, app.session.project.item(*id).unwrap(), "File Size").0).collect();
        let collator = craft::i18n::Collator::new("en");
        let mut as_text = texts.clone();
        as_text.sort_by(|a, b| collator.compare(a, b));
        assert_ne!(as_text, texts, "the premise: the shown sizes sort differently as text");
    }

    /// Sorted by File Size, the List view orders items by their bytes, not by the text it shows (`1.5 MB` before
    /// `12.0 KB` before `900 bytes` as text), and keyboard stepping walks that order (AutoCraft review on #5581).
    #[test]
    fn file_size_sorts_by_bytes_and_keyboard_steps_follow() {
        // names in the opposite order, so neither the shown text nor the name gives the bytes' order
        let (mut app, ids) = app_with_sizes(&[("a", 1_572_864), ("b", 12 * 1024), ("c", 900)]);
        let [mb, kb, bytes] = ids[..] else { unreachable!() };
        assert_text_order_differs_from_byte_order(&app, &[bytes, kb, mb]);
        assert_eq!(visible_items(&app, Panel::Main), [bytes, kb, mb]);
        app.session.execute("project.select", json!({"items": [bytes.0]})).unwrap();
        move_selection(&mut app, Panel::Main, "moveDown").unwrap();
        assert_eq!(app.session.state.project_selection, [kb]);
        move_selection(&mut app, Panel::Main, "moveDown").unwrap();
        assert_eq!(app.session.state.project_selection, [mb]);
        app.session.execute("project.sort", json!({"column": "File Size", "descending": true})).unwrap();
        assert_eq!(visible_items(&app, Panel::Main), [mb, kb, bytes]);
    }

    /// With a search typed, the matches keep the sort the panel draws (by bytes), not the order of the bin, and the
    /// items whose names do not match stay out.
    #[test]
    fn a_search_keeps_the_file_size_order_for_keyboard_steps_and_select_all() {
        let (mut app, ids) = app_with_sizes(&[("clip a", 1_572_864), ("clip b", 12 * 1024), ("clip c", 900), ("other", 2_000)]);
        let [mb, kb, bytes, other] = ids[..] else { unreachable!() };
        assert_text_order_differs_from_byte_order(&app, &[bytes, kb, mb]);
        assert_eq!(visible_items(&app, Panel::Main), [bytes, other, kb, mb]);
        app.ui.project_panel.main.search = "clip".into();
        assert_eq!(visible_items(&app, Panel::Main), [bytes, kb, mb]);
        let (command, params) = select_all_command(&app);
        assert_eq!(command, "project.select");
        assert_eq!(params["items"], json!([bytes.0, kb.0, mb.0]));
        app.session.execute("project.select", json!({"items": [bytes.0]})).unwrap();
        move_selection(&mut app, Panel::Main, "moveDown").unwrap();
        assert_eq!(app.session.state.project_selection, [kb]);
        app.session.execute("project.sort", json!({"column": "File Size", "descending": true})).unwrap();
        assert_eq!(visible_items(&app, Panel::Main), [mb, kb, bytes]);
    }
}
