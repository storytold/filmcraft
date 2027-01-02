//! The Home page's recent projects: a table of name, type, date modified, size and folder.
//!
//! The rows are File ▸ Open Recent's list (`file.recentProjects` gives the same details to the automation interface).
//! Each row shows the picture its project was saved with ([`super::project_thumbs`]).
//! A click or Enter opens a project; Delete or the minus sign at its row's end (shown on hover or focus) takes it off
//! the list, leaving its file; and the row menu also shows it in its folder or clears the list. The open project's row
//! says so, and its Close box and menu close it (File ▸ Close Project).
//! The files' details are read from the host off the UI thread, and kept for [`REFRESH`] once read.

use std::time::Duration;

use craft::behavior::{ColumnKey, ColumnWidth, DisplayOrder, IconId, ItemSource};
use craft::theme::variant::Tone;
use craft::ui::contract::{
    ActivateOn, CollectionEvent, ColumnSpec, Entry as MenuEntry, Gap, Props as _, SelectMode, Show as _, ShowCollection as _, ShowContainer as _, Sizing,
};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Stack;
use craft::ui::list::{CellStatus, ListRow, ThumbAspect, ThumbSize, ThumbTarget};
use craft::ui::menu::Menu;
use craft::ui::primitives::IconSpec;
use craft::ui::primitives::textures::{Priority, TextureState, ThumbPaint, ThumbRequest, ThumbnailOptions, Thumbnails};
use craft::ui::runtime::env::{AgeStyle, Env};
use craft::ui::runtime::focus::{self, FocusTarget};
use craft::ui::style::TypeRole;
use craft::ui::table::Table;
use filmcraft_engine::recent_projects::RecentProject;

use super::project_thumbs::{OpenThumb, ProjectThumbs};

const TYPE: ColumnKey = ColumnKey::new("type");
const MODIFIED: ColumnKey = ColumnKey::new("modified");
const SIZE: ColumnKey = ColumnKey::new("size");
const LOCATION: ColumnKey = ColumnKey::new("location");
const NAME: ColumnKey = ColumnKey::new("name");

/// The sequence icon of a project without a picture is this share of its frame's height.
const GLYPH_SHARE: f32 = 0.7;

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

/// The last read of the files' details, kept in the context's memory and filled by a background read.
#[derive(Default)]
struct Read {
    /// The list the rows were read for.
    paths: Vec<String>,
    /// When that read landed; `None` before any. Not when it started: a read of a share that answers slower than
    /// [`REFRESH`] would land stale and start the next one at once, for as long as Home shows.
    at: Option<web_time::Instant>,
    rows: Vec<RecentProject>,
    /// A read is running.
    busy: bool,
}

impl Read {
    /// Whether the details of `paths` need reading at `now`.
    fn stale(&self, paths: &[String], now: web_time::Instant) -> bool {
        self.paths != paths || self.at.is_none_or(|at| now.duration_since(at) >= REFRESH)
    }

    /// Takes a finished read of `paths`.
    fn land(&mut self, paths: Vec<String>, rows: Vec<RecentProject>, now: web_time::Instant) {
        *self = Self { paths, at: Some(now), rows, busy: false };
    }
}

/// The recent projects with their details. The details are read off the UI thread when the list changed or the last
/// read is older than [`REFRESH`]: a project on a network share that stopped answering can take a long time to look
/// at, and the page keeps drawing meanwhile. Until a read lands, a changed list shows its names with the details
/// unknown.
pub(super) fn rows(ctx: &egui::Context, paths: &[String], services: &std::sync::Arc<dyn filmcraft_engine::Services>) -> Vec<RecentProject> {
    use std::sync::{Arc, Mutex};
    let id = egui::Id::unique("filmcraft.home.recentProjects");
    let state = ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Read>>>(id).clone());
    let Ok(mut read) = state.lock() else { return names_only(paths) };
    if !read.busy && read.stale(paths, web_time::Instant::now()) {
        read.busy = true;
        let (list, services, shared, ctx) = (paths.to_vec(), services.clone(), state.clone(), ctx.clone());
        let work = move || {
            let rows = filmcraft_engine::recent_projects::recent_projects(&list, &*services);
            if let Ok(mut read) = shared.lock() {
                read.land(list, rows, web_time::Instant::now());
            }
            ctx.request_repaint();
        };
        // The web has no threads, and its host cannot look at a file's details (`Services::file_entry`), so the
        // read there returns at once.
        #[cfg(not(target_arch = "wasm32"))]
        if std::thread::Builder::new().name("filmcraft-recent-projects".into()).spawn(work).is_err() {
            // Tried again after a while, not on every pass.
            let rows = names_only(paths);
            read.land(paths.to_vec(), rows, web_time::Instant::now());
        }
        #[cfg(target_arch = "wasm32")]
        {
            drop(read);
            work();
            return state.lock().map_or_else(|_| names_only(paths), |read| read.rows.clone());
        }
    }
    if read.paths == paths { read.rows.clone() } else { names_only(paths) }
}

/// The rows of `paths` with no file details: what a changed list shows until its read lands.
fn names_only(paths: &[String]) -> Vec<RecentProject> {
    struct Blind;
    impl filmcraft_engine::Services for Blind {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, path.to_string()))
        }
        fn write_file(&self, path: &str, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, path.to_string()))
        }
    }
    filmcraft_engine::recent_projects::recent_projects(paths, &Blind)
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
/// open project's file, as the list holds it, and `saved` the picture its last save stored.
pub(super) fn show(ui: &mut egui::Ui, rows: &[RecentProject], open: Option<&str>, saved: Option<&OpenThumb>) -> Option<RecentAction> {
    let mut action = None;
    Stack::new().gap(Gap::PageHeading).fill_width().show(ui, |ui, _| {
        Text::new(tl!("Recent Projects")).role(TypeRole::Heading).show(ui);
        if rows.is_empty() {
            Text::new(tl!("No recent projects yet. Projects you open or save are listed here."))
                .shade(Shade::Muted)
                .automation_key("home.recent.empty")
                .show(ui);
        } else {
            action = table(ui, rows, open, saved);
        }
    });
    action
}

/// The table of the recent projects, and what the user asked of it.
fn table(ui: &mut egui::Ui, rows: &[RecentProject], open: Option<&str>, saved: Option<&OpenThumb>) -> Option<RecentAction> {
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
    let ctx = ui.ctx().clone();
    let pictures = Thumbnails::<String>::in_context(&ctx, "filmcraft.home.projectThumbnails", ThumbnailOptions::new());
    let picture_source = ProjectThumbs { rows, open: open.zip(saved) };
    let request = ThumbRequest::for_cell(env.tokens.size.thumb.md * 16.0 / 9.0, ctx.pixels_per_point());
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
            let list_row = ListRow::new(row.name.clone());
            // The open project's row says so in words, in the accent, where the others have their date; its date is in
            // the cell's tip. A row draws both a status and a text set for one column, so it has one or the other.
            let list_row = if open == Some(row.path.as_str()) {
                let status = CellStatus::new(Tone::Accent, tl!("Open")).tip(tlf!("This project is open. Saved: {modified}", modified));
                list_row.cell_status(MODIFIED, status)
            } else {
                list_row.cell(MODIFIED, modified).cell_muted(MODIFIED)
            };
            let picture = pictures.state(&ctx, &picture_source, path, &request, Priority::VISIBLE);
            let has_picture = matches!(picture, TextureState::Ready(_) | TextureState::Loading { stand_in: Some(_), .. });
            let pictures = pictures.clone();
            // The picture fitted in a 16:9 frame, so vertical and square projects keep their shape; the sequence icon
            // where a project has none.
            let list_row = list_row.thumb_aspect(ThumbSize::Medium, ThumbAspect::new(16, 9), move |cx, rect| {
                if !pictures.paint(cx, rect, &picture, &ThumbPaint::default().checker(false)) {
                    let side = rect.height() * GLYPH_SHARE;
                    cx.icon(egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(side)), &IconSpec::svg(IconId::new("sequence")));
                }
            });
            let list_row = if has_picture {
                list_row.thumb_name(ThumbTarget::First, tl!("Thumbnail of {row}"), None).thumb_key(format!("home.thumbnail.{at}"))
            } else {
                list_row
            };
            list_row
                .cells(icx.cells())
                .striped(icx.row.striped)
                .automation_key(format!("home.recent.{at}"))
                .cell(TYPE, kind_text(row))
                .cell_muted(TYPE)
                .cell(SIZE, size)
                .cell_muted(SIZE)
                .cell(LOCATION, row.folder.clone())
                .cell_muted(LOCATION)
        });
    let mut action = None;
    // The box at the end of the row the pointer or the keyboard is at: the open project's Close box, as on the open
    // demo's card, and the minus sign that takes any other project off the list.
    let list = out.response.id;
    for row in &out.shown {
        let Some((at, project)) = rows.iter().enumerate().find(|(_, project)| project.path == row.key) else { continue };
        let is_open = open == Some(row.key.as_str());
        let key = if is_open { "home.recent.close".to_string() } else { format!("home.recentRemove.{at}") };
        if !super::corner_shows(ui, (row.rect, row.id), (list, at), &[&key]) {
            continue;
        }
        if is_open {
            if super::close_box(ui, super::Corner::Row(row.rect), &project.name, &key) {
                action = Some(RecentAction::Close);
            }
        } else if super::remove_box(ui, row.rect, &project.name, &key) {
            // The box goes with its row: the keyboard's place stays with the list.
            if super::corner_focused(ui.ctx(), &key) {
                focus::request(ui.ctx(), FocusTarget::Id(list));
            }
            action = Some(RecentAction::Remove(row.key.clone()));
        }
    }
    let on_box = action.is_some();
    for event in out.events {
        match event {
            // A press on a row's box is not the row's.
            CollectionEvent::Activate(_) if on_box => {}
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A read that took longer than [`REFRESH`] still leaves that long before the next one, so a slow share isn't read
    /// without a break.
    #[test]
    fn details_are_kept_from_when_they_landed() {
        let paths = vec!["/share/a.fcproj".to_string()];
        let started = web_time::Instant::now();
        let landed = started + REFRESH * 3;
        let mut read = Read { busy: true, ..Read::default() };
        assert!(read.stale(&paths, started));
        read.land(paths.clone(), names_only(&paths), landed);
        assert!(!read.busy && !read.stale(&paths, landed));
        assert!(!read.stale(&paths, landed + REFRESH / 2));
        assert!(read.stale(&paths, landed + REFRESH));
        assert!(read.stale(&[], landed), "a changed list is read at once");
    }
}
