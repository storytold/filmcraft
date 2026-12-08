//! The Home page's recent projects: a table of name, type, date modified, size and folder.
//!
//! The rows are File ▸ Open Recent's list (`file.recentProjects` gives the same details to the automation interface).
//! A click or Enter opens a project, Delete takes it off the list, and the row menu also shows it in its folder or
//! clears the list. The open project's row says so, and its menu closes it (File ▸ Close Project). The files' details are read from the host at most every [`REFRESH`], not on every pass.

use std::time::Duration;

use craft::behavior::{ColumnKey, ColumnWidth, DisplayOrder, IconId, ItemSource};
use craft::theme::variant::Tone;
use craft::ui::contract::{
    ActivateOn, CollectionEvent, ColumnSpec, Entry as MenuEntry, Gap, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, Sizing,
};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Stack;
use craft::ui::list::{CellStatus, ListRow};
use craft::ui::menu::Menu;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::{AgeStyle, Env};
use craft::ui::style::TypeRole;
use craft::ui::table::Table;
use filmcraft_engine::recent_projects::RecentProject;

const TYPE: ColumnKey = ColumnKey::new("type");
const MODIFIED: ColumnKey = ColumnKey::new("modified");
const SIZE: ColumnKey = ColumnKey::new("size");
const LOCATION: ColumnKey = ColumnKey::new("location");
const NAME: ColumnKey = ColumnKey::new("name");

/// How long the files' details are kept before they are read again: a project saved elsewhere shows its new date
/// soon after, and the page does not touch the disk on every pass.
const REFRESH: Duration = Duration::from_secs(5);

/// What the user asked of the list in a pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RecentAction {
    Open(String),
    Remove(String),
    Reveal(String),
    Clear,
    /// Close the open project.
    Close,
}

/// The rows of the last read and when they were read, kept in the context's memory.
#[derive(Clone)]
struct Read {
    paths: Vec<String>,
    at: web_time::Instant,
    rows: Vec<RecentProject>,
}

/// The recent projects with their details, read again when the list changed or the last read is older than
/// [`REFRESH`].
pub(super) fn rows(ctx: &egui::Context, paths: &[String], services: &dyn filmcraft_engine::Services) -> Vec<RecentProject> {
    let id = egui::Id::unique("filmcraft.home.recentProjects");
    let now = web_time::Instant::now();
    if let Some(read) = ctx.data(|d| d.get_temp::<Read>(id))
        && read.paths == paths
        && now.duration_since(read.at) < REFRESH
    {
        return read.rows;
    }
    let rows = filmcraft_engine::recent_projects::recent_projects(paths, services);
    ctx.data_mut(|d| d.insert_temp(id, Read { paths: paths.to_vec(), at: now, rows: rows.clone() }));
    rows
}

struct Rows<'a>(&'a [RecentProject]);

impl DisplayOrder<String> for Rows<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> String {
        self.0[at].path.clone()
    }
    fn text(&self, at: usize) -> Option<std::borrow::Cow<'_, str>> {
        self.0.get(at).map(|row| std::borrow::Cow::Borrowed(row.name.as_str()))
    }
}
impl ItemSource<String> for Rows<'_> {}

/// The Type column's text.
fn kind_text(row: &RecentProject) -> String {
    match row.extension.as_str() {
        "fcproj" => tl!("FilmCraft Project").to_string(),
        "" => tl!("Project").to_string(),
        ext => tlf!("{ext} Project", ext = ext.to_uppercase()),
    }
}

/// The Date Modified column's text: how long ago, or that the file is gone (in words, not only a colour).
fn modified_text(env: &Env, row: &RecentProject, now: u64) -> String {
    match (row.exists, row.modified) {
        (Some(false), _) => tl!("Missing").to_string(),
        (_, Some(at)) => env.relative_age(now.saturating_sub(at), AgeStyle::Long),
        _ => String::new(),
    }
}

/// Shows the Recent Projects heading and table (or the empty state) and returns what the user asked. `open` is the
/// open project's file, as the list holds it.
pub(super) fn show(ui: &mut egui::Ui, rows: &[RecentProject], open: Option<&str>) -> Option<RecentAction> {
    let mut action = None;
    Stack::new().gap(Gap::PageHeading).fill_width().show(ui, |ui, _| {
        Text::new(tl!("Recent Projects")).role(TypeRole::Heading).show(ui);
        if rows.is_empty() {
            Text::new(tl!("No recent projects yet. Projects you open or save are listed here."))
                .shade(Shade::Muted)
                .automation_key("home.recent.empty")
                .show(ui);
        } else {
            action = table(ui, rows, open);
        }
    });
    action
}

/// The table of the recent projects, and what the user asked of it.
fn table(ui: &mut egui::Ui, rows: &[RecentProject], open: Option<&str>) -> Option<RecentAction> {
    let env = Env::of(ui);
    let now = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let specs = vec![
        ColumnSpec::new(NAME, tl!("Name"), ColumnWidth::fill_at_least(2.0, 120.0)).resizable(),
        ColumnSpec::new(TYPE, tl!("Type"), ColumnWidth::Content).resizable(),
        ColumnSpec::new(MODIFIED, tl!("Date Modified"), ColumnWidth::Content).resizable(),
        ColumnSpec::new(SIZE, tl!("Size"), ColumnWidth::Content).resizable().numeric(),
        ColumnSpec::new(LOCATION, tl!("Location"), ColumnWidth::fill(3.0)).resizable(),
    ];
    let source = Rows(rows);
    let out = Table::<String>::new(tl!("Recent Projects"), specs)
        .automation_key("home.recent")
        .select(SelectMode::Single)
        .allow_empty(true)
        .activate(ActivateOn::Click)
        .deletable(true)
        .striped(true)
        .sizing(Sizing::FillWidth)
        .natural_height(true)
        .show_items(ui, &source, &mut |path, icx| {
            let Some((at, row)) = rows.iter().enumerate().find(|(_, row)| &row.path == path) else { return ListRow::spacer() };
            let size = row.size.map(filmcraft_engine::media_browser::format_size).unwrap_or_default();
            let modified = modified_text(&env, row, now);
            let mut list_row = ListRow::new(row.name.clone());
            if open == Some(row.path.as_str()) {
                // The open project's row says so in words, in the accent, where its date stood; the date stays in the
                // cell's tip.
                let status = CellStatus::new(Tone::Accent, tl!("Open")).tip(tlf!("This project is open. Saved: {modified}", modified));
                list_row = list_row.cell_status(MODIFIED, status);
            }
            list_row
                .cells(icx.cells())
                .striped(icx.row.striped)
                .icon(IconSpec::svg(IconId::new("sequence")))
                .automation_key(format!("home.recent.{at}"))
                .cell(TYPE, kind_text(row))
                .cell_muted(TYPE)
                .cell(MODIFIED, modified)
                .cell_muted(MODIFIED)
                .cell(SIZE, size)
                .cell_muted(SIZE)
                .cell(LOCATION, row.folder.clone())
                .cell_muted(LOCATION)
        });
    let mut action = None;
    // The open project's row: the red Close box at its end, as on the open demo's card.
    if let Some(row) = open.and_then(|open| out.shown.iter().find(|row| row.key == open)) {
        let inset = env.tokens.space.pad.chip;
        let side = (row.rect.height() - 2.0 * inset).min(env.tokens.size.control.sm);
        let name = rows.iter().find(|r| r.path == row.key).map_or("", |r| r.name.as_str());
        if super::close_box(ui, row.rect, row.id, (inset, side), name, "home.recent.close") {
            action = Some(RecentAction::Close);
        }
    }
    for event in out.events {
        match event {
            // A press on the Close box is not the row's.
            CollectionEvent::Activate(_) if action == Some(RecentAction::Close) => {}
            CollectionEvent::Activate(path) => action = Some(RecentAction::Open(path)),
            CollectionEvent::Delete(paths) => {
                if let Some(path) = paths.into_iter().next() {
                    action = Some(RecentAction::Remove(path));
                }
            }
            _ => {}
        }
    }
    if let Some(request) = out.menu.as_ref() {
        let path = request.key.clone();
        let mut choices = vec![MenuEntry::new("open", tl!("Open")).full_key("home.recentMenu.open")];
        if open == Some(path.as_str()) {
            choices.push(MenuEntry::new("close", tl!("Close")).full_key("home.recentMenu.close"));
        }
        choices.extend([
            MenuEntry::new("reveal", tl!("Reveal in Finder")).full_key("home.recentMenu.reveal"),
            MenuEntry::new("remove", tl!("Remove from Recent Files")).full_key("home.recentMenu.remove"),
            MenuEntry::new("clear", tl!("Clear Recent Files")).full_key("home.recentMenu.clear"),
        ]);
        match Menu::context(tl!("Recent Projects"), &out.response).pick(ui, &choices).picked {
            Some("open") => action = Some(RecentAction::Open(path)),
            Some("reveal") => action = Some(RecentAction::Reveal(path)),
            Some("remove") => action = Some(RecentAction::Remove(path)),
            Some("clear") => action = Some(RecentAction::Clear),
            Some("close") => action = Some(RecentAction::Close),
            _ => {}
        }
    }
    action
}
