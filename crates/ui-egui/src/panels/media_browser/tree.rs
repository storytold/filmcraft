//! Directory sections and their expanded folders.

use std::borrow::Cow;

use craft::behavior::{DisplayOrder, IconId, ItemSource, Selection};
use craft::ui::contract::{ActivateOn, Bind, CollectionEvent, Entry, Props as _, SelectMode, ShowCollection as _};
use craft::ui::list::{HueTarget, List, ListRow, RowInk};
use craft::ui::menu::Menu;
use craft::ui::primitives::IconSpec;
use craft::ui::style::{DataColor, TypeRole};
use egui::Ui;
use serde_json::json;

use super::{exec, listing, refresh};
use crate::FilmcraftApp;

struct Row {
    name: String,
    path: Option<String>,
    section: &'static str,
    depth: usize,
    expandable: bool,
    open: bool,
    icon: &'static str,
    key: String,
}

struct Rows(Vec<Row>);

impl DisplayOrder<usize> for Rows {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> usize {
        at
    }
    fn depth(&self, at: usize) -> usize {
        self.0[at].depth
    }
    fn has_children(&self, at: usize) -> bool {
        self.0[at].expandable
    }
    fn open(&self, at: usize) -> bool {
        self.0[at].open
    }
    fn is_section(&self, at: usize) -> bool {
        self.0[at].path.is_none()
    }
    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        self.0.get(at).map(|row| Cow::Borrowed(row.name.as_str()))
    }
}
impl ItemSource<usize> for Rows {}

fn add_folder(app: &FilmcraftApp, ctx: &egui::Context, rows: &mut Vec<Row>, mut row: Row) {
    let Some(path) = row.path.clone() else { return };
    row.open = row.expandable && app.ui.media_browser.expanded.contains(&path);
    row.key = if row.depth == 0 { format!("mediaBrowser.tree.{}.{}", row.section, row.name) } else { format!("mediaBrowser.tree.dir.{path}") };
    let (open, depth, section) = (row.open, row.depth, row.section);
    rows.push(row);
    if open && let Ok(children) = listing(app, ctx, &path, "all") {
        for child in children.iter().filter(|entry| entry.is_dir) {
            add_folder(
                app,
                ctx,
                rows,
                Row {
                    name: child.name.clone(),
                    path: Some(child.path.clone()),
                    section,
                    depth: depth + 1,
                    expandable: true,
                    open: false,
                    icon: "folder",
                    key: String::new(),
                },
            );
        }
    }
}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut Ui, current_dir: &str) {
    let ctx = ui.ctx().clone();
    let roots = app.session.execute("mediaBrowser.roots", json!({})).unwrap_or_default();
    let sections = [
        ("favorites", tl!("Favorites"), "star"),
        ("localDrives", tl!("Local Drives"), "drive"),
        ("network", tl!("Network"), "network"),
        ("recent", tl!("Recent Directories"), "clock"),
    ];
    let mut rows = Vec::new();
    for (section, title, icon) in sections {
        rows.push(Row {
            name: title.to_owned(),
            path: None,
            section,
            depth: 0,
            expandable: false,
            open: false,
            icon,
            key: format!("mediaBrowser.tree.{section}"),
        });
        let entries = roots[section].as_array();
        if entries.is_none_or(|entries| entries.is_empty()) {
            rows.push(Row { name: tl!("(none)").to_owned(), path: None, section, depth: 0, expandable: false, open: false, icon, key: String::new() });
        }
        if let Some(entries) = entries {
            for entry in entries {
                if let (Some(name), Some(path)) = (entry["name"].as_str(), entry["path"].as_str()) {
                    add_folder(
                        app,
                        &ctx,
                        &mut rows,
                        Row {
                            name: name.to_owned(),
                            path: Some(path.to_owned()),
                            section,
                            depth: 0,
                            expandable: section != "recent",
                            open: false,
                            icon,
                            key: String::new(),
                        },
                    );
                }
            }
        }
    }
    let rows = Rows(rows);
    let mut selected = rows.0.iter().position(|row| row.path.as_deref() == Some(current_dir)).map_or_else(Selection::default, Selection::single);
    let out = List::<usize>::new(tl!("Folders"))
        .tree(true)
        .select(SelectMode::Single)
        .activate(ActivateOn::Click)
        .selection(Bind::bound(&mut selected))
        .show_items(ui, &rows, &mut |key, _| {
            let row = &rows.0[*key];
            let mut line = ListRow::new(row.name.clone()).depth(row.depth);
            if !row.key.is_empty() {
                line = line.automation_key(row.key.clone());
            }
            // A section's title is a small dim caption over its places, as the framework's places list draws its
            // headings; its "(none)" is a disabled line: there is nothing in it to choose, and production drew it in
            // the disabled ink.
            if row.path.is_none() {
                return if row.key.is_empty() { line.ink(RowInk::Dimmed).enabled(false) } else { line.heading().role(TypeRole::Caption).ink(RowInk::Dimmed) };
            }
            // A section's places carry their section's glyph; the folders opened under them a folder in production's
            // folder orange, as the entries list draws its folders.
            line = line.icon(IconSpec::svg(IconId::new(row.icon)));
            if row.depth > 0 {
                line = line.hue(DataColor::new(egui::Color32::from(crate::panels::labels::FOLDER)), HueTarget::Icon);
            }
            if row.expandable { line.group(row.open) } else { line }
        });
    let double = out.activation_clicks == 2;
    for event in &out.events {
        match event {
            CollectionEvent::Activate(key) => {
                let row = &rows.0[*key];
                if let Some(path) = &row.path {
                    if double && row.expandable {
                        set_open(app, path, !row.open);
                    } else {
                        exec(app, &ctx, "mediaBrowser.navigate", json!({"path": path}));
                        refresh(&ctx);
                    }
                }
            }
            CollectionEvent::Open(change) => {
                if let Some(path) = rows.0.get(change.key).and_then(|row| row.path.as_ref()) {
                    set_open(app, path, change.open);
                }
            }
            _ => {}
        }
    }
    if let Some(row) = out.menu.as_ref().and_then(|request| rows.0.get(request.key)).filter(|row| row.path.is_some()) {
        let Some(path) = row.path.as_ref() else { return };
        let fav = app.session.prefs.media_browser.favorites.contains(path);
        let label = if fav { tl!("Remove from Favorites") } else { tl!("Add to Favorites") };
        let mut entries = vec![
            Entry::new("favorite", label).full_key("mediaBrowser.treeMenu.favorite"),
            Entry::new("import", tl!("Import")).full_key("mediaBrowser.treeMenu.import"),
        ];
        if row.section == "recent" {
            entries.push(Entry::new("clear", tl!("Clear Recent Directories")));
        }
        match Menu::context(tl!("Folder"), &out.response).pick(ui, &entries).picked {
            Some("favorite") => {
                exec(app, &ctx, "mediaBrowser.favorite", json!({"path": path, "remove": fav}));
            }
            Some("import") => {
                exec(app, &ctx, "mediaBrowser.import", json!({"paths": [path]}));
            }
            Some("clear") => {
                exec(app, &ctx, "mediaBrowser.clearRecent", json!({}));
            }
            _ => {}
        }
    }
}

fn set_open(app: &mut FilmcraftApp, path: &str, open: bool) {
    let expanded = &mut app.ui.media_browser.expanded;
    expanded.retain(|held| held != path);
    if open {
        expanded.push(path.to_owned());
    }
}
