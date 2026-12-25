//! Media Browser entry previews.

use std::sync::Arc;

use egui::{Color32, Rect, pos2, vec2};
use filmcraft_engine::media_browser::{self as mb, Entry};
use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, Project, ProjectItem};

use super::{PREVIEW_BASE, with_cache};
use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};

/// A preview item for a file's thumbnail (files not in the project), or the project item.
fn preview_item(
    app: &mut FilmcraftApp,
    ctx: &egui::Context,
    e: &Entry,
) -> Option<(Arc<Project>, ItemId, filmcraft_time::Tick, filmcraft_time::FrameRate, u32)> {
    if let Some(i) = mb::item_for_path(&app.session, &e.path) {
        let it = app.session.project.item(i)?;
        let w = it.as_media()?.info.video.as_ref()?.width;
        return Some((app.session.project.clone(), i, it.duration(), it.frame_rate(), w));
    }
    let info = app.session.browser.probes.get(&e.path).cloned().flatten()?;
    let v = info.video.as_ref()?;
    let (rate, w, dur) = (v.frame_rate, v.width, info.duration);
    let (proj, id) = with_cache(ctx, |c| {
        let n = c.preview_ids.len() as u64;
        let id = *c.preview_ids.entry(e.path.clone()).or_insert(PREVIEW_BASE + n);
        if c.preview.item(ItemId(id)).is_none() {
            let mut p = (*c.preview).clone();
            p.items.insert(
                ItemId(id),
                ProjectItem {
                    custom_label_color: None,
                    id: ItemId(id),
                    name: e.name.clone(),
                    label: Label::Iris,
                    kind: ItemKind::Media(Box::new(MediaClip {
                        media: MediaRef::File { path: e.path.clone() },
                        info: info.clone(),
                        interpret: Default::default(),
                        mark_in: None,
                        mark_out: None,
                        markers: vec![],
                        offline: false,
                        proxy: None,
                        proxy_made_from: None,
                        identity: None,
                        last_read: None,
                    })),
                    metadata: Default::default(),
                    created: 0,
                    split: Default::default(),
                },
            );
            c.preview = Arc::new(p);
        }
        (c.preview.clone(), ItemId(id))
    });
    Some((proj, id, dur, rate, w))
}

pub(super) fn draw_preview(app: &mut FilmcraftApp, painter: &egui::Painter, ctx: &egui::Context, e: &Entry, r: Rect, frac: f32, scrubbing: bool) -> bool {
    let Some((proj, id, dur, rate, src_w)) = preview_item(app, ctx, e) else { return false };
    let t = filmcraft_time::Tick((dur.0 as f64 * frac as f64) as i64);
    let frame = rate.frame_at(crate::panels::project::quantize(t));
    let width = craft::ui::primitives::textures::ThumbRequest::for_cell(r.width(), ctx.pixels_per_point()).side;
    let rev = if proj.item(id).is_some() && id.0 < PREVIEW_BASE { app.item_revision(id) } else { 0 };
    let key = FrameKey { target: Target::Item(id), frame, size: width, revision: rev, draft: false };
    let name = format!("mbthumb-{}-{}", id.0, width);
    let tex = if let Some((matched, img)) = app.frames.get_thumb_match(key) {
        app.frames.drop_queued_scrub_thumbs(key.target, key.size, crate::frames::SCRUB_VIEW_MEDIA_BROWSER, Some(matched));
        let tid = app.texture_for(ctx, &name, matched, &img);
        Some((tid, vec2(img.w as f32, img.h as f32)))
    } else {
        let time = rate.tick_of(frame);
        let scale = width as f32 / src_w.max(1) as f32;
        if scrubbing {
            app.frames.focus_warm(key.target);
            app.frames.request_scrub_thumb(key, time, scale, &proj, crate::frames::SCRUB_VIEW_MEDIA_BROWSER);
        } else {
            app.frames.drop_queued_scrub_thumbs(key.target, key.size, crate::frames::SCRUB_VIEW_MEDIA_BROWSER, Some(key));
            app.frames.request(key, time, scale, &proj, 50);
        }
        if let Some((near_key, img)) = app.frames.nearest_cached(key) {
            if app.texture_key(&name) == Some(near_key) {
                app.texture_existing(&name)
            } else {
                let bounded = (near_key.size != key.size).then(|| img.downscaled_to(width)).flatten();
                let shown = bounded.as_ref().unwrap_or(&*img);
                let tid = app.texture_for(ctx, &name, near_key, shown);
                Some((tid, vec2(shown.w as f32, shown.h as f32)))
            }
        } else if app.texture_key(&name).is_some_and(|k| k.revision == rev) {
            app.texture_existing(&name)
        } else {
            None
        }
    };
    match tex {
        Some((tid, sz)) => {
            painter.image(tid, crate::panels::monitor::fit(r, sz.x, sz.y), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            true
        }
        None => false,
    }
}

struct Rows<'a>(&'a [Entry]);

impl craft::behavior::DisplayOrder<String> for Rows<'_> {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn key(&self, at: usize) -> String {
        self.0[at].path.clone()
    }
    fn text(&self, at: usize) -> Option<std::borrow::Cow<'_, str>> {
        self.0.get(at).map(|entry| std::borrow::Cow::Borrowed(entry.name.as_str()))
    }
}
impl craft::behavior::ItemSource<String> for Rows<'_> {}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, entries: &[Entry]) {
    let prefs = app.session.prefs.media_browser.clone();
    if prefs.view == "thumbnails" {
        thumbnails(app, ui, entries);
    } else {
        list(app, ui, entries, &prefs.columns);
    }
}

/// The collection's selection with its lead and anchor, its keys following the engine's paths: a click order the
/// engine does not keep (the lead a Shift-click extends from) stays while the paths are the same.
fn held_selection(app: &mut FilmcraftApp) -> craft::behavior::Selection<String> {
    let paths = &app.session.browser.selection;
    let held = &mut app.ui.media_browser.selection;
    if held.items != *paths {
        let keep = |key: &Option<String>| key.clone().filter(|key| paths.contains(key));
        *held = craft::behavior::Selection::new(paths.clone(), keep(&held.lead), keep(&held.anchor));
    }
    held.clone()
}

/// Keeps the selection the collection made and writes its paths to the engine when they changed.
fn apply_selection(app: &mut FilmcraftApp, ctx: &egui::Context, selection: craft::behavior::Selection<String>) {
    if selection.items != app.session.browser.selection {
        super::exec(app, ctx, "mediaBrowser.select", serde_json::json!({"paths": selection.items}));
    }
    app.ui.media_browser.selection = selection;
}

/// The frame a tile's picture shows: the hovered fraction the grid reported with Hover Scrub on, else 0.3.
const RESTING_FRACTION: f32 = 0.3;

/// The files a drag carries out of the browser: not folders, and not FilmCraft projects (File ▸
/// Import or Import from the browser brings a project in; a drag does not).
fn draggable(entries: &[Entry]) -> std::collections::HashSet<String> {
    let project = |path: &str| std::path::Path::new(path).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("fcproj"));
    entries.iter().filter(|entry| !entry.is_dir && !project(&entry.path)).map(|entry| entry.path.clone()).collect()
}

/// The directory's thumbnail view.
fn thumbnails(app: &mut FilmcraftApp, ui: &mut egui::Ui, entries: &[Entry]) {
    use crate::drag::DragPayload;
    use craft::behavior::IconId;
    use craft::ui::contract::{Bind, CollectionEvent, DragPayload as Carry, ListDrag, Props as _, ShowCollection as _};
    use craft::ui::list::ThumbAspect;
    use craft::ui::primitives::IconSpec;
    use craft::ui::runtime::env::Env;
    use craft::ui::style::DataColor;
    use craft::ui::tile_grid::{CaptionPlace, GridZoom, Tile, TileGrid, TilePartEvent};

    let ctx = ui.ctx().clone();
    let mut selection = held_selection(app);
    let files = draggable(entries);
    let carried = files.clone();
    let carry = Carry::new(move |drag: &ListDrag<String>| {
        if !carried.contains(&drag.grabbed) {
            return None;
        }
        Some(DragPayload::Files(drag.keys.iter().filter(|path| carried.contains(*path)).map(std::path::PathBuf::from).collect()))
    });
    let zoom = super::thumbnail_zoom(app);
    let icon_size = Env::of(ui).tokens.size.icon.lg;
    let hover_scrub = app.session.prefs.media_browser.hover_scrub;
    // The fraction the grid reported for the hovered tile; the grid reports it again while the pointer stays.
    let scrubbed = app.ui.media_browser.hover.take().filter(|_| hover_scrub);
    let app = std::cell::RefCell::new(app);
    let rows = Rows(entries);
    let grid = TileGrid::<String>::new(tl!("Media Browser"))
        .selection(Bind::bound(&mut selection))
        .allow_empty(true)
        .can_drag(|path| files.contains(path))
        .carry(carry)
        .caption(CaptionPlace::BelowInline)
        .aspect(16.0 / 9.0)
        .zoom(GridZoom::Fixed(zoom));
    let out = grid.show_items(ui, &rows, &mut |path, _| {
        let Some(entry) = entries.iter().find(|entry| &entry.path == path) else { return Tile::new("") };
        let mut tile = Tile::new(entry.name.clone()).automation_key(format!("mediaBrowser.entry.{}", entry.name));
        if entry.is_dir {
            let hue = DataColor::new(egui::Color32::from(crate::panels::labels::FOLDER));
            return tile.folder().hue(hue).icon_zoom(zoom as f32 * craft::browse::ui::bin::FOLDER_ZOOM);
        }
        let (fraction, is_scrubbing) = match &scrubbed {
            Some((held, fraction)) if held == path => {
                tile = tile.scrub(*fraction);
                (*fraction, true)
            }
            _ => (RESTING_FRACTION, false),
        };
        let icon = match entry.kind {
            "audio" => "audio",
            "image" => "image",
            "caption" => "captions",
            "project" => "file",
            _ => "film",
        };
        let ready = {
            let mut app = app.borrow_mut();
            if matches!(entry.kind, "video" | "image") && mb::probe_background(&mut app.session, &entry.path).is_none() {
                ctx.request_repaint_after(mb::probe_retry_in(&app.session).unwrap_or(super::PROBE_POLL));
            }
            preview_item(&mut app, &ctx, entry).is_some()
        };
        if ready {
            let app = &app;
            let ctx = ctx.clone();
            tile = tile.thumb(ThumbAspect::new(16, 9), move |cx, rect| {
                let mut app = app.borrow_mut();
                if !draw_preview(&mut app, &cx.painter, &ctx, entry, rect, fraction, is_scrubbing) {
                    let icon_rect = Rect::from_center_size(rect.center(), egui::Vec2::splat(icon_size));
                    cx.with_draw(|draw| draw.icon(icon_rect, &IconSpec::svg(IconId::new(icon))));
                }
            });
        } else {
            tile = tile.icon(IconSpec::svg(IconId::new(icon)));
        }
        tile
    });
    let app = app.into_inner();
    apply_selection(app, &ctx, selection);
    for event in &out.response.events {
        if let CollectionEvent::Item(path, TilePartEvent::Scrub(fraction)) = event
            && entries.iter().any(|entry| &entry.path == path && !entry.is_dir)
        {
            app.ui.media_browser.hover = Some((path.clone(), if hover_scrub { *fraction } else { RESTING_FRACTION }));
        }
        if let CollectionEvent::Activate(path) = event
            && let Some(entry) = entries.iter().find(|entry| &entry.path == path)
        {
            if entry.is_dir {
                super::exec(app, &ctx, "mediaBrowser.navigate", serde_json::json!({"path": path}));
                super::refresh(&ctx);
            } else if matches!(entry.kind, "project" | "caption") {
                super::exec(app, &ctx, "mediaBrowser.import", serde_json::json!({"paths": [path]}));
            } else {
                super::exec(app, &ctx, "mediaBrowser.openInSource", serde_json::json!({"path": path}));
            }
        }
    }
    if let Some(entry) = out.response.menu.as_ref().and_then(|request| entries.iter().find(|entry| entry.path == request.key)) {
        entry_menu(app, ui, &out.response.response, entry);
    }
}

/// The Name column's width before the user drags it: production's list default.
const NAME_WIDTH: f32 = 220.0;
/// Every other column's width before the user drags it: production's list default.
const COLUMN_WIDTH: f32 = 110.0;

/// The directory's list view.
fn list(app: &mut FilmcraftApp, ui: &mut egui::Ui, entries: &[Entry], columns: &[String]) {
    use crate::drag::DragPayload;
    use craft::behavior::IconId;
    use craft::behavior::{ColumnKey, ColumnWidth};
    use craft::keymap::CommandRef;
    use craft::ui::contract::{Bind, CollectionEvent, ColumnEvent, ColumnSpec, DragPayload as Carry, ListDrag, Props as _, ShowCollection as _};
    use craft::ui::list::{HueTarget, ListRow};
    use craft::ui::primitives::IconSpec;
    use craft::ui::style::DataColor;
    use craft::ui::table::Table;

    let ctx = ui.ctx().clone();
    let saved = &app.session.prefs.media_browser.column_widths;
    // A width the user dragged, as the engine keeps it; the others take production's default widths, the Name column
    // the widest, and the list scrolls sideways past the panel's edge as production's does.
    let specs: Vec<_> = columns
        .iter()
        .filter_map(|column| {
            let name = mb::ALL_COLUMNS.iter().copied().find(|name| *name == column.as_str())?;
            let default = if name == "Name" { NAME_WIDTH } else { COLUMN_WIDTH };
            let width = ColumnWidth::Fixed(saved.get(column).copied().unwrap_or(default));
            Some(ColumnSpec::new(ColumnKey::new(name), crate::i18n::t(name), width).resizable())
        })
        .collect();
    let mut selection = held_selection(app);
    let files = draggable(entries);
    let carried_files = files.clone();
    let carry = Carry::new(move |drag: &ListDrag<String>| {
        if !carried_files.contains(&drag.grabbed) {
            return None;
        }
        let paths = drag.keys.iter().filter(|path| carried_files.contains(*path)).map(std::path::PathBuf::from).collect();
        Some(DragPayload::Files(paths))
    });
    let needs_probe =
        columns.iter().any(|column| matches!(column.as_str(), "Frame Rate" | "Media Duration" | "Video Info" | "Audio Info" | "Video Codec" | "Audio Codec"));
    let rows = Rows(entries);
    let out = Table::<String>::new(tl!("Media Browser"), specs)
        .automation_key("mediaBrowser")
        .selection(Bind::bound(&mut selection))
        .allow_empty(true)
        .striped(true)
        .can_drag(|path| files.contains(path))
        .carry(carry)
        .header_commands(vec![CommandRef::new("mediaBrowser.menu.editColumns")])
        .show_items(ui, &rows, &mut |path, icx| {
            let Some(entry) = entries.iter().find(|entry| &entry.path == path) else { return ListRow::spacer() };
            let icon = match entry.kind {
                "folder" => "folder",
                "audio" => "audio",
                "image" => "image",
                "video" => "film",
                "caption" => "captions",
                _ => "file",
            };
            let mut row = ListRow::new(entry.name.clone())
                .cells(icx.cells())
                .striped(icx.row.striped)
                .icon(IconSpec::svg(IconId::new(icon)))
                .automation_key(format!("mediaBrowser.entry.{}", entry.name));
            // Folders take production's folder orange, as in the thumbnails and the Project panel's tiles.
            if entry.is_dir {
                row = row.hue(DataColor::new(egui::Color32::from(crate::panels::labels::FOLDER)), HueTarget::Icon);
            }
            let info = if needs_probe && !entry.is_dir {
                match mb::probe_background(&mut app.session, &entry.path) {
                    Some(info) => info,
                    None => {
                        // still probing (or deferred by the host): look again later, after its
                        // backoff when it has one, never on every repaint
                        ctx.request_repaint_after(mb::probe_retry_in(&app.session).unwrap_or(super::PROBE_POLL));
                        None
                    }
                }
            } else {
                None
            };
            for column in columns.iter().filter(|column| column.as_str() != "Name") {
                if let Some(name) = mb::ALL_COLUMNS.iter().copied().find(|name| *name == column.as_str()) {
                    row = row.cell(ColumnKey::new(name), mb::column_text(entry, column, info.as_ref())).cell_muted(ColumnKey::new(name));
                }
            }
            row
        });
    apply_selection(app, &ctx, selection);
    for event in &out.events {
        match event {
            CollectionEvent::Activate(path) => {
                if let Some(entry) = entries.iter().find(|entry| &entry.path == path) {
                    if entry.is_dir {
                        super::exec(app, &ctx, "mediaBrowser.navigate", serde_json::json!({"path": path}));
                        super::refresh(&ctx);
                    } else if matches!(entry.kind, "project" | "caption") {
                        super::exec(app, &ctx, "mediaBrowser.import", serde_json::json!({"paths": [path]}));
                    } else {
                        super::exec(app, &ctx, "mediaBrowser.openInSource", serde_json::json!({"path": path}));
                    }
                }
            }
            CollectionEvent::Column(ColumnEvent::Resized { key, width, settled: true }) => {
                if let Some(key) = key.as_str() {
                    super::exec(app, &ctx, "mediaBrowser.settings", serde_json::json!({"columnWidths": {(key): width}}));
                }
            }
            CollectionEvent::Column(ColumnEvent::Reset) => {
                super::exec(app, &ctx, "mediaBrowser.settings", serde_json::json!({"resetColumnWidths": true}));
            }
            _ => {}
        }
    }
    if let Some(entry) = out.menu.as_ref().and_then(|request| entries.iter().find(|entry| entry.path == request.key)) {
        entry_menu(app, ui, &out.response, entry);
    }
}

fn entry_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, response: &egui::Response, entry: &Entry) {
    use craft::ui::contract::Entry as MenuEntry;
    use craft::ui::menu::Menu;
    use craft::ui::runtime::open::{OpenRequest, request_open};
    let ctx = ui.ctx().clone();
    let mut choices = vec![MenuEntry::new("import", tl!("Import")).full_key("mediaBrowser.entryMenu.import")];
    if !entry.is_dir {
        choices.push(MenuEntry::new("open", tl!("Open In Source Monitor")).full_key("mediaBrowser.entryMenu.openInSource"));
    }
    if entry.numbered {
        choices.push(MenuEntry::new("sequence", tl!("Import as Image Sequence")).full_key("mediaBrowser.entryMenu.importSequence"));
    }
    let fav = app.session.prefs.media_browser.favorites.contains(&entry.path);
    if entry.is_dir {
        choices.push(MenuEntry::new("favorite", if fav { tl!("Remove from Favorites") } else { tl!("Add to Favorites") }));
    }
    choices.push(MenuEntry::new("reveal", tl!("Reveal in Finder")));
    let paths = if app.session.browser.selection.contains(&entry.path) { app.session.browser.selection.clone() } else { vec![entry.path.clone()] };
    match Menu::context(tl!("Entry"), response).pick(ui, &choices).picked {
        Some("import") => {
            super::exec(app, &ctx, "mediaBrowser.import", serde_json::json!({"paths": paths, "imageSequence": false}));
        }
        Some("open") => {
            super::exec(app, &ctx, "mediaBrowser.openInSource", serde_json::json!({"path": entry.path}));
        }
        Some("sequence") => {
            super::exec(app, &ctx, "mediaBrowser.import", serde_json::json!({"paths": [entry.path], "imageSequence": true}));
        }
        Some("favorite") => {
            super::exec(app, &ctx, "mediaBrowser.favorite", serde_json::json!({"path": entry.path, "remove": fav}));
        }
        Some("reveal") => request_open(&ctx, OpenRequest::Reveal(entry.path.clone().into())),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::{ItemKind, MediaRef};
    use filmcraft_time::Tick;
    use serde_json::json;
    use std::sync::Arc;

    /// Hover-scrubbing a Media Browser thumbnail to an uncached frame keeps drawing the cached
    /// frame instead of returning `false` (which paints the placeholder film icon).
    #[test]
    fn draw_preview_holds_cached_frame_while_scrubbing() {
        let mut session = filmcraft_engine::Session::default();
        let path = "/nonexistent/mb-hover-scrub-test.mp4".to_string();
        let item_id = ItemId(session.execute("file.newBarsAndTone", json!({"seconds": 10})).unwrap()["item"].as_u64().unwrap());
        let (dur, rate) = {
            let it = session.project.item(item_id).unwrap();
            (it.duration(), it.frame_rate())
        };
        if let Some(ItemKind::Media(m)) = Arc::make_mut(&mut session.project).item_mut(item_id).map(|i| &mut i.kind) {
            m.media = MediaRef::File { path: path.clone() };
        }

        let ctx = egui::Context::default();
        let frames = Arc::new(crate::frames::FrameServer::new(session.media.clone(), session.services.clone(), session.previews.clone(), 0));
        let mut app = FilmcraftApp::with_frames(session, frames, &ctx);
        let entry = Entry { path, name: "Clip.mp4".into(), is_dir: false, kind: "video", size: Some(0), modified: None, numbered: false };
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(160.0, 90.0));
        let width = craft::ui::primitives::textures::ThumbRequest::for_cell(rect.width(), ctx.pixels_per_point()).side;
        let rest_frame = rate.frame_at(crate::panels::project::quantize(Tick((dur.0 as f64 * RESTING_FRACTION as f64) as i64)));
        let rest_key = FrameKey { target: Target::Item(item_id), frame: rest_frame, size: width, revision: app.item_revision(item_id), draft: false };
        app.frames.seed_cached(rest_key, Arc::new(crate::frames::Rgba { w: 2, h: 2, px: [200, 10, 0, 255].repeat(4) }));

        let mut drew_rest = false;
        let mut drew_scrub = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            drew_rest = draw_preview(&mut app, painter, &ctx, &entry, rect, RESTING_FRACTION, false);
            drew_scrub = draw_preview(&mut app, painter, &ctx, &entry, rect, 0.8, true);
        });
        out.textures_delta.clear();
        assert!(drew_rest, "resting frame should draw");
        assert!(drew_scrub, "scrubbing to an uncached frame must still draw the held frame instead of the film icon");
        let tex_name = format!("mbthumb-{}-{}", item_id.0, width);
        assert_eq!(app.texture_key(&tex_name), Some(rest_key), "tile holds resting frame while scrub decodes");

        // Once the scrubbed frame lands in cache, draw_preview uploads it into the same tile texture.
        let scrub_frame = rate.frame_at(crate::panels::project::quantize(Tick((dur.0 as f64 * 0.8) as i64)));
        let scrub_key = FrameKey { frame: scrub_frame, ..rest_key };
        app.frames.seed_cached(scrub_key, Arc::new(crate::frames::Rgba { w: 2, h: 2, px: [10, 220, 0, 255].repeat(4) }));
        let mut out2 = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(draw_preview(&mut app, ui.painter(), &ctx, &entry, rect, 0.8, true));
        });
        out2.textures_delta.clear();
        assert_eq!(app.texture_key(&tex_name), Some(scrub_key));
    }
}
