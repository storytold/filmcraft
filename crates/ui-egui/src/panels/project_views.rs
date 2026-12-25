//! What the Project panel's `MediaBin` reads: the project as a [`BinModel`] ([`FilmBins`]), the
//! item thumbnails as a [`ThumbSource`] ([`FilmThumbs`]), and the context menus of items, bins,
//! Freeform cards and the empty view, as menu nodes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use craft::behavior::{ColumnKey, IconId};
use craft::browse::ui::bin::{BinEntry as ModelEntry, BinItem, BinModel, BinView, sorted_entries};
use craft::keymap::CommandRef;
use craft::menu::{Item, Node};
use craft::theme::{
    color::Srgba,
    variant::{Emphasis, Tone},
};
use craft::ui::display::BadgeShape;
use craft::ui::primitives::textures::{Revision, ThumbRender, ThumbRequest, ThumbSource};
use craft::ui::tile_grid::{BadgeKind, BadgeSlot, TileBadge, TileStatus};
use filmcraft_engine::project_panel as pp;
use filmcraft_project::{BinEntry, BinId, ItemId, ItemKind, SearchBin, marked_end};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::FilmcraftApp;
use crate::frames::{FrameKey, Target};
use crate::i18n::{I18N, lang};
use crate::panels::project::{Panel, ProjectKey, parent_bin, quantize};

/// The project as one bin panel reads it: `top` is the bin the panel opened on (the project's root
/// for the Project panel), so the panel's breadcrumb and Up stop there.
pub(crate) struct FilmBins<'a> {
    pub app: &'a FilmcraftApp,
    pub top: BinId,
    /// The search bins listed at the top of the Project panel's List view.
    pub search_bins: bool,
    /// The cards say their clips' durations (the Freeform view's Show Durations; the other views always do).
    pub durations: bool,
    /// Each search bin's matches, found once per pass: the view asks for a bin's children and its row's name
    /// (which counts them) many times a frame, and every find matches every project item.
    search_results: RefCell<HashMap<BinId, Rc<[ItemId]>>>,
}

impl<'a> FilmBins<'a> {
    pub(crate) fn new(app: &'a FilmcraftApp, top: BinId, search_bins: bool, durations: bool) -> Self {
        Self { app, top, search_bins, durations, search_results: RefCell::default() }
    }

    /// The items `search` matches, found on the first ask of this pass.
    fn search_matches(&self, search: &SearchBin) -> Rc<[ItemId]> {
        let mut results = self.search_results.borrow_mut();
        Rc::clone(results.entry(search.id).or_insert_with(|| search.query.find(&self.app.session.project).into()))
    }
}

impl BinModel<ProjectKey> for FilmBins<'_> {
    fn children(&self, parent: Option<&ProjectKey>, out: &mut Vec<ModelEntry<ProjectKey>>) {
        let project = &self.app.session.project;
        let id = match parent {
            None => self.top,
            Some(ProjectKey::Bin(id)) => BinId(*id),
            Some(ProjectKey::Item(_)) => return,
        };
        if let Some(search) = project.search_bins.iter().find(|bin| bin.id == id) {
            out.extend(self.search_matches(search).iter().map(|item| ModelEntry::Item(ProjectKey::Item(item.0))));
            return;
        }
        let Some(bin) = project.root.find_bin(id) else { return };
        // The bin's own order (User Order): the view sorts it by its own column, the list's or Sort Icons'.
        let (bins, items) = pp::bin_children(project, bin, &pp::SortSpec::default());
        out.extend(bins.into_iter().map(|bin| ModelEntry::Bin(ProjectKey::Bin(bin.0))));
        if parent.is_none() && self.search_bins {
            out.extend(project.search_bins.iter().map(|bin| ModelEntry::Bin(ProjectKey::Bin(bin.id.0))));
        }
        out.extend(items.into_iter().filter(|item| listed(self.app, *item)).map(|item| ModelEntry::Item(ProjectKey::Item(item.0))));
    }

    fn item(&self, key: &ProjectKey, item: &mut BinItem) {
        let project = &self.app.session.project;
        match key {
            ProjectKey::Bin(id) => {
                if let Some(bin) = project.root.find_bin(BinId(*id)) {
                    item.name.clone_from(&bin.name);
                    item.hue = Some(super::labels::FOLDER);
                } else if let Some(bin) = project.search_bins.iter().find(|bin| bin.id.0 == *id) {
                    item.name = format!("{} ({})", bin.name, self.search_matches(bin).len());
                    item.icon = Some(IconId::new("search"));
                }
            }
            ProjectKey::Item(id) => {
                let Some(source) = project.item(ItemId(*id)) else { return };
                item.name.clone_from(&source.name);
                item.icon = Some(item_icon(&source.kind));
                let labels = &self.app.session.prefs.labels;
                item.label_color = Some(super::labels::rgba(labels, source.label, source.custom_label_color));
                item.label_name = Some(super::labels::name(labels, source.label, source.custom_label_color));
                let badge = media_badge(self.app, source);
                if badge.offline {
                    item.status = if badge.unreadable { TileStatus::Unreadable } else { TileStatus::Offline(badge.offline_text.map(Into::into)) };
                    item.status_tip = badge.offline_reason.map(Into::into);
                }
                if badge.proxy {
                    // Production's proxy chip: a small-cornered grey tag with light ink (a control tile's fill), the
                    // accent's solid fill while proxies are on. A stale proxy is not read: its chip reads the List
                    // view's words for it on the warning fill, whether proxies are on or off, since colour alone must
                    // not carry the state. The tip, which is the badge's accessible name, leads with the same translated
                    // words, so it starts with the visible label.
                    let (tone, emphasis) = match (badge.proxy_stale, badge.proxy_on) {
                        (true, _) => (Tone::Warn, Emphasis::Solid),
                        (false, true) => (Tone::Accent, Emphasis::Solid),
                        (false, false) => (Tone::Neutral, Emphasis::Filled),
                    };
                    let (kind, tip) = if badge.proxy_stale {
                        let [.., out_of_date] = pp::PROXY_WORDS;
                        let label = I18N.t(lang(), out_of_date);
                        let why = tlf!(
                            "{label}: the proxy was made from another file than the clip uses now, so the original plays. Create Proxies makes a new one.",
                            label
                        );
                        (BadgeKind::Text(label.into()), why)
                    } else {
                        (BadgeKind::Text("P".into()), tl!("Proxy").to_owned())
                    };
                    let proxy = TileBadge::new(BadgeSlot::EndTop, kind, tone, Some(tip.into()));
                    item.badges.push(proxy.shape(BadgeShape::Tag).emphasis(emphasis).keyed("proxy"));
                }
                let sequence = matches!(source.kind, ItemKind::Sequence(_));
                for (present, glyph, name) in [
                    (source.has_audio(), "audio", tl!("Audio")),
                    (source.has_video() && !sequence, "film", tl!("Video")),
                    (sequence, "sequence", tl!("Sequence")),
                ] {
                    // Production's media badges: the glyph in a light accent blue on the dark chip.
                    if present {
                        item.tile_badges.push(TileBadge::new(BadgeSlot::EndBottom, BadgeKind::Glyph(IconId::new(glyph)), Tone::Accent, Some(name.into())));
                    }
                }
                let duration = source.duration();
                item.duration = self.durations.then(|| duration_text(duration));
                if duration.0 > 0 {
                    let marks = match &source.kind {
                        ItemKind::Media(media) => (media.mark_in, media.mark_out),
                        ItemKind::Sequence(sequence) => (sequence.mark_in, sequence.mark_out),
                        _ => (None, None),
                    };
                    if marks.0.is_some() || marks.1.is_some() {
                        let fraction = |time: Tick| (time.0 as f64 / duration.0 as f64).clamp(0.0, 1.0) as f32;
                        // Out is inclusive: the bar ends one frame past it
                        let end = marked_end(marks.1, source.frame_rate()).unwrap_or(duration);
                        item.range = Some((fraction(marks.0.unwrap_or(Tick::ZERO)), fraction(end)));
                    }
                }
            }
        }
    }

    fn cell(&self, key: &ProjectKey, column: &ColumnKey) -> String {
        let ProjectKey::Item(id) = key else { return String::new() };
        let Some(item) = self.app.session.project.item(ItemId(*id)) else { return String::new() };
        let name = column.as_str().unwrap_or_default();
        if name == "Label" {
            return super::labels::name(&self.app.session.prefs.labels, item.label, item.custom_label_color).as_str().to_owned();
        }
        let value = pp::cell(&self.app.session.project, item, name).0;
        if matches!(name, "Media Type" | "Proxy") { I18N.t(lang(), &value).to_owned() } else { value }
    }

    /// The engine's numeric sort key (File Size in bytes, durations and times in ticks, the frame rate, usage counts),
    /// so those columns sort by value and not by their text (`900 bytes` before `12.0 KB` before `1.5 MB`).
    fn sort_value(&self, key: &ProjectKey, column: &ColumnKey) -> Option<f64> {
        let ProjectKey::Item(id) = key else { return None };
        let item = self.app.session.project.item(ItemId(*id))?;
        let name = column.as_str()?;
        if name == "Label" {
            return None;
        }
        match pp::cell(&self.app.session.project, item, name).1 {
            pp::SortKey::Num(value) => Some(value),
            pp::SortKey::Text(_) => None,
        }
    }

    fn cell_swatch(&self, key: &ProjectKey, column: &ColumnKey) -> Option<Srgba> {
        let ProjectKey::Item(id) = key else { return None };
        let item = self.app.session.project.item(ItemId(*id))?;
        (column.as_str() == Some("Label")).then(|| super::labels::rgba(&self.app.session.prefs.labels, item.label, item.custom_label_color))
    }

    fn is_bin(&self, key: &ProjectKey) -> bool {
        matches!(key, ProjectKey::Bin(_))
    }

    fn parent(&self, key: &ProjectKey) -> Option<ProjectKey> {
        let root = &self.app.session.project.root;
        let id = match key {
            ProjectKey::Bin(id) => parent_bin(root, BinId(*id)),
            ProjectKey::Item(id) => root.parent_of(ItemId(*id)),
        }?;
        (id != self.top).then_some(ProjectKey::Bin(id.0))
    }

    fn count(&self, key: &ProjectKey) -> usize {
        let ProjectKey::Bin(id) = key else { return 0 };
        let project = &self.app.session.project;
        // A search bin holds no items of its own: its matches live in their bins and count there, so the count line
        // counts each item once, as production's (its row names its matches, `item`).
        if project.search_bins.iter().any(|bin| bin.id.0 == *id) {
            return 0;
        }
        let mut items = Vec::new();
        if let Some(bin) = project.root.find_bin(BinId(*id)) {
            bin.all_items(&mut items);
        }
        items.into_iter().filter(|id| listed(self.app, *id)).count()
    }
}

/// Whether the panel lists `id` (the engine's rule: no internal items).
fn listed(app: &FilmcraftApp, id: ItemId) -> bool {
    app.session.project.item(id).is_some_and(|item| pp::listed(&app.session.project, item))
}

fn duration_text(duration: Tick) -> String {
    let seconds = duration.seconds().max(0.0) as u64;
    if seconds >= 3600 { format!("{}:{:02}:{:02}", seconds / 3600, (seconds / 60) % 60, seconds % 60) } else { format!("{}:{:02}", seconds / 60, seconds % 60) }
}

/// The glyph of an item's kind.
pub fn item_icon(k: &ItemKind) -> IconId {
    IconId::new(match k {
        ItemKind::Media(m) => match m.info.kind {
            filmcraft_media::MediaKind::AudioOnly => "audio",
            filmcraft_media::MediaKind::Still | filmcraft_media::MediaKind::ImageSequence => "image",
            _ => "film",
        },
        ItemKind::Sequence(_) => "sequence",
        ItemKind::Subclip { .. } => "film",
        ItemKind::Script(_) => "captions",
        ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } => "adjustment_layer",
    })
}

/// Offline / proxy state of a project item for the badges.
pub struct Badge {
    pub offline: bool,
    pub unreadable: bool,
    /// What the offline mark says after the framework's own "Offline": `None` for media that is
    /// simply offline, so the mark does not say the word twice.
    pub offline_text: Option<&'static str>,
    /// Why an Unreadable item cannot be read: the error the media pool recorded, shown on hover.
    pub offline_reason: Option<String>,
    pub proxy: bool,
    /// Proxies are enabled (the badge is lit).
    pub proxy_on: bool,
    /// The proxy was made from another file than the item reads now, so it is not read.
    pub proxy_stale: bool,
}

/// An item's badges in the Project panel, read from its media (a subclip reads the media its chain
/// of subclips ends in, and the offline state recorded for that media item): offline, with the
/// word the badge shows and, for an Unreadable file, the error the media pool recorded; then
/// whether a proxy is attached, whether it is stale and whether proxies are on.
pub fn media_badge(app: &FilmcraftApp, it: &filmcraft_project::ProjectItem) -> Badge {
    let mut b = Badge { offline: false, unreadable: false, offline_text: None, offline_reason: None, proxy: false, proxy_on: false, proxy_stale: false };
    let Some((id, m, _)) = app.session.project.resolve_media(it.id) else { return b };
    if m.offline {
        b.offline = true;
    } else if app.session.offline.missing.contains(&id) {
        (b.offline, b.offline_text) = (true, Some(tl!("Media missing")));
    } else if let Some(st) = app.session.media.offline_status(id) {
        b.offline = true;
        if st.reason == filmcraft_render::offline::OfflineReason::Unreadable {
            b.unreadable = true;
            b.offline_text = Some(tl!("Unreadable"));
            b.offline_reason = Some(st.error).filter(|e| !e.is_empty());
        } else {
            b.offline_text = Some(tl!("Media missing"));
        }
    }
    b.proxy = m.proxy.is_some();
    b.proxy_stale = m.proxy_is_stale();
    b.proxy_on = app.session.media.use_proxies();
    b
}

fn matches_filter(app: &FilmcraftApp, id: ItemId, filter: &str) -> bool {
    app.session.project.item(id).is_some_and(|i| pp::listed(&app.session.project, i) && craft::browse::ui::bin::name_matches(&i.name, filter))
}

/// Items of a panel in display order (Select All while a search filters, keyboard stepping): the List view's rows
/// with open bins followed, or the Icon / Freeform cards; with a search, every match under the shown bin, ordered as
/// `MediaBin` draws them (the List view's matches under their bins with every bin open, the Icon and Freeform views'
/// flat). The List and Icon views order them as `MediaBin` draws them ([`sorted_entries`], numeric columns by
/// [`FilmBins`]' sort value), by the panel's own sort (a bin panel keeps its own), so a step lands on the row drawn next.
pub(crate) fn items_in_view(app: &FilmcraftApp, panel: Panel) -> Vec<ItemId> {
    let p = &app.session.project;
    let shown = crate::panels::project::shown_bin_of(app, panel);
    let Some(bin) = p.root.find_bin(shown) else { return Vec::new() };
    let Some((view, search, expanded)) = crate::panels::project::view_state(app, panel) else { return Vec::new() };
    let filter = search.trim().to_lowercase();
    let searching = !filter.is_empty();
    let settings = crate::panels::project::settings_of(app, panel);
    let model = FilmBins::new(app, shown, false, true);
    let collator = craft::i18n::Collator::new(&crate::i18n::bcp47(lang()));
    let item = |entry: &ModelEntry<ProjectKey>| match entry {
        ModelEntry::Item(ProjectKey::Item(id)) => Some(ItemId(*id)),
        _ => None,
    };
    /// How the List view's rows are walked: each bin level sorted by `sort`, a bin's items when `open` says it is, and
    /// only the items whose names match `filter` when one is given.
    struct Walk<'a> {
        model: &'a FilmBins<'a>,
        sort: Option<&'a craft::ui::contract::ColumnSort>,
        collator: &'a craft::i18n::Collator,
        open: &'a dyn Fn(&ProjectKey) -> bool,
        filter: Option<&'a str>,
    }
    impl Walk<'_> {
        fn items(&self, parent: Option<&ProjectKey>, out: &mut Vec<ItemId>, depth: usize) {
            // a project file can nest bins arbitrarily deep
            if depth > 256 {
                return;
            }
            let mut children = Vec::new();
            self.model.children(parent, &mut children);
            for entry in sorted_entries(self.model, self.sort, self.collator, children) {
                match entry {
                    ModelEntry::Bin(key) if (self.open)(&key) => self.items(Some(&key), out, depth + 1),
                    ModelEntry::Item(ProjectKey::Item(id)) if self.filter.is_none_or(|f| matches_filter(self.model.app, ItemId(id), f)) => out.push(ItemId(id)),
                    _ => {}
                }
            }
        }
    }
    match view {
        BinView::Icon | BinView::Freeform if searching => {
            let mut matches = Vec::new();
            Walk { model: &model, sort: None, collator: &collator, open: &|_| true, filter: Some(&filter) }.items(None, &mut matches, 0);
            let flat = matches.into_iter().map(|id| ModelEntry::Item(ProjectKey::Item(id.0))).collect();
            sorted_entries(&model, settings.icon_sort.as_ref(), &collator, flat).iter().filter_map(item).collect()
        }
        BinView::Icon => {
            let mut children = Vec::new();
            model.children(None, &mut children);
            sorted_entries(&model, settings.icon_sort.as_ref(), &collator, children).iter().filter_map(item).collect()
        }
        BinView::Freeform => bin.children.iter().filter_map(|e| if let BinEntry::Item(i) = e { Some(*i) } else { None }).filter(|i| listed(app, *i)).collect(),
        _ => {
            let mut out = Vec::new();
            let open = |key: &ProjectKey| searching || expanded.is_open(key);
            Walk { model: &model, sort: settings.sort.as_ref(), collator: &collator, open: &open, filter: searching.then_some(filter.as_str()) }
                .items(None, &mut out, 0);
            out
        }
    }
}

// ------------------------------------------------------------------------------------ thumbnails

/// The items' pictures for the bin's thumbnails: the poster frame (or 30% in), or the hover-scrubbed
/// frame, decoded by the frame server. When the exact requested frame is not decoded yet, it queues
/// the decode and holds the nearest already-cached frame for the same item and revision (falling
/// back to the kind glyph only before any frame of the item has decoded), so hover-scrubbing never
/// blanks the footage behind the placeholder icon.
pub(crate) struct FilmThumbs<'a> {
    pub app: &'a FilmcraftApp,
}

impl FilmThumbs<'_> {
    /// The frame `key` wants at `side` pixels, its time, the decode scale, and whether it comes
    /// from an active hover scrub.
    fn frame(&self, key: &ProjectKey, side: u32) -> Option<(FrameKey, Tick, f32, bool)> {
        let ProjectKey::Item(id) = key else { return None };
        let item = self.app.session.project.item(ItemId(*id))?;
        let source_width = match &item.kind {
            ItemKind::Media(m) => m.info.video.as_ref()?.width,
            ItemKind::Sequence(s) => s.settings.width,
            _ => return None,
        };
        let hovered = self.app.ui.project_panel.hover.filter(|h| h.item == *id).map(|h| Tick(h.time));
        let time = hovered.or_else(|| filmcraft_engine::keyboard::poster_frame(item)).unwrap_or(Tick(item.duration().0 * 3 / 10));
        let rate = item.frame_rate();
        let frame = rate.frame_at(quantize(time));
        let key = FrameKey { target: Target::Item(item.id), frame, size: side, revision: self.app.item_revision(item.id), draft: false };
        Some((key, rate.tick_of(frame), side as f32 / source_width.max(1) as f32, hovered.is_some()))
    }

    /// The exact frame if cached (or a matching cached thumbnail already at least as wide),
    /// else queues its decode and returns the nearest cached frame for the same item and revision.
    fn resolve(&self, key: &ProjectKey, side: u32) -> Option<(FrameKey, std::sync::Arc<crate::frames::Rgba>)> {
        let (wanted, time, scale, scrubbing) = self.frame(key, side)?;
        self.app.thumb_warm.observe_side(side);
        if scrubbing {
            self.app.frames.focus_warm(wanted.target);
        }
        if let Some((matched, image)) = self.app.frames.get_thumb_match(wanted) {
            self.app.frames.drop_queued_scrub_thumbs(wanted.target, wanted.size, crate::frames::SCRUB_VIEW_PROJECT, Some(matched));
            return Some((matched, image));
        }
        if scrubbing {
            self.app.frames.request_scrub_thumb(wanted, time, scale, &self.app.session.project, crate::frames::SCRUB_VIEW_PROJECT);
        } else {
            // The pointer left: queued hover positions for this tile are stale now.
            self.app.frames.drop_queued_scrub_thumbs(wanted.target, wanted.size, crate::frames::SCRUB_VIEW_PROJECT, Some(wanted));
            self.app.frames.request(wanted, time, scale, &self.app.session.project, 50);
        }
        self.app.frames.nearest_cached(wanted)
    }
}

impl ThumbSource<ProjectKey> for FilmThumbs<'_> {
    fn revision(&self, key: &ProjectKey, request: &ThumbRequest) -> Revision {
        match self.resolve(key, request.side) {
            Some((shown, _)) => Revision::of(&shown),
            None => Revision::of(&()),
        }
    }

    fn render(&self, key: &ProjectKey, request: &ThumbRequest) -> ThumbRender {
        match self.resolve(key, request.side) {
            Some((shown, image)) => {
                let color = if shown.size != request.side {
                    image.downscaled_to(request.side).map_or_else(|| image.color_image(false), |small| small.color_image(false))
                } else {
                    image.color_image(false)
                };
                ThumbRender::Ready(color)
            }
            None => ThumbRender::Blank,
        }
    }
}

/// Hover scrub: the media time at `fraction` across `item`'s picture, on a frame and before its
/// last frame's end. A subclip's frames are those of the media its chain of subclips ends in.
pub fn hover_time(project: &filmcraft_project::Project, item: ItemId, fraction: f32) -> Option<Tick> {
    let duration = project.item(item)?.duration();
    if duration.0 <= 0 {
        return None;
    }
    let rate = project.item_rate(item);
    let at = Tick((duration.0 as f64 * f64::from(fraction.clamp(0.0, 1.0))) as i64);
    Some(rate.snap(at).min(Tick((duration.0 - rate.frame_duration().0).max(0))))
}

// ------------------------------------------------------------------------------------ commands

/// Parameters for `project.delete`: the selected items, else the selected bin by id (the engine
/// deletes a named bin with everything in it). `None` when nothing is selected.
pub fn clear_params(selection: &[filmcraft_project::ItemId], selected_bin: Option<u64>) -> Option<serde_json::Value> {
    if !selection.is_empty() {
        return Some(json!({}));
    }
    selected_bin.map(|b| json!({"items": [b]}))
}

/// The commands that open an item (Enter, a double click): a Color Matte opens its colour picker,
/// a script its panel, a sequence the Timeline, anything else the Source monitor.
pub(super) fn activate_commands(id: ItemId, kind: &ItemKind) -> Vec<(String, Value)> {
    let matte =
        matches!(kind, ItemKind::Media(m) if matches!(m.media, filmcraft_engine::project::MediaRef::Generator(filmcraft_media::Generator::ColorMatte { .. })));
    if matte {
        vec![("project.select".into(), json!({"items": [id.0]})), ("project.matteColor".into(), json!({}))]
    } else if matches!(kind, ItemKind::Script(_)) {
        vec![("script.openPanel".into(), json!({"item": id.0}))]
    } else {
        let command = if matches!(kind, ItemKind::Sequence(_)) { "sequence.open" } else { "source.open" };
        vec![(command.into(), json!({"item": id.0}))]
    }
}

// ------------------------------------------------------------------------------------ menus

/// A row running `command` with `params`, keyed `key`.
pub(super) fn row(command: &str, params: Value, label: &str, key: String) -> Node {
    Node::from(Item::new(CommandRef::with_params(command, params), I18N.t(lang(), label).to_string()).key(key))
}

/// A row that selects `items` and then runs `command` with `params`, as the item menus' commands
/// act on what they were opened on.
fn on_items(items: &[u64], command: &str, params: Value, label: &str, key: String) -> Node {
    row("projectPanel.forItems", json!({"items": items, "command": command, "params": params}), label, key)
}

/// The rows of an item's context menu; `targets` are what it acts on (the selection when the item
/// is in it, else the item).
pub(crate) fn item_nodes(app: &FilmcraftApp, id: ItemId, targets: &[u64]) -> Vec<Node> {
    let Some(kind) = app.session.project.item(id).map(|item| item.kind.clone()) else { return Vec::new() };
    let k = |part: &str| format!("project.itemMenu.{part}");
    let one = [id.0];
    let script = matches!(kind, ItemKind::Script(_));
    let sequence = matches!(kind, ItemKind::Sequence(_));
    let mut nodes = vec![row("projectPanel.rename", json!({"item": id.0}), "Rename", k("rename"))];
    if script {
        nodes.push(row("script.openPanel", json!({"item": id.0}), "Open in Lined Script", k("openScript")));
    } else {
        nodes.push(row("source.open", json!({"item": id.0}), "Open in Source Monitor", k("openInSource")));
        nodes.push(row("script.findInScript", json!({"item": id.0}), "Find in Lined Script", k("findInScript")));
    }
    if sequence {
        nodes.push(row("sequence.open", json!({"item": id.0}), "Open in Timeline", k("openInTimeline")));
        // the dialog edits the active sequence: the clicked one opens first, as in Premiere
        nodes.push(row("projectPanel.sequenceSettings", json!({"item": id.0}), "Sequence Settings…", k("sequenceSettings")));
    }
    if !script {
        nodes.push(row("file.newSequence", json!({"fromItem": id.0}), "New Sequence From Clip", k("newSequenceFromClip")));
    }
    if matches!(kind, ItemKind::Media(_) | ItemKind::Subclip { .. }) {
        nodes.push(on_items(targets, "clip.editMetadata", json!({}), "Edit Metadata…", k("editMetadata")));
    }
    nodes.push(on_items(&one, "edit.duplicate", json!({}), "Duplicate", k("duplicate")));
    if !script {
        // the hover-scrubbed time when there is one
        let hovered = app.ui.project_panel.hover.filter(|h| h.item == id.0);
        let params = hovered.map_or_else(|| json!({}), |h| json!({"item": id.0, "time": h.time}));
        nodes.push(on_items(&one, "clip.setPosterFrame", params, "Set Poster Frame", k("setPosterFrame")));
        // The menu acts on what it was opened on, selected or not (a subclip stands for its master clip).
        nodes.push(on_items(targets, "clip.interpretFootage", json!({"items": targets}), "Interpret Footage…", k("interpretFootage")));
    }
    match kind {
        ItemKind::Media(_) => nodes.push(on_items(&one, "clip.makeSubclip", json!({}), "Make Subclip…", k("makeSubclip"))),
        ItemKind::Subclip { .. } => {
            nodes.push(on_items(&one, "clip.editSubclip", json!({}), "Edit Subclip…", k("editSubclip")));
            nodes.push(on_items(&one, "clip.editSubclip", json!({"item": id.0, "convertToMaster": true}), "Convert to Master Clip", k("convertToMaster")));
        }
        _ => {}
    }
    nodes.push(label_node(app, id));
    let file = |m: &filmcraft_project::MediaRef| matches!(m, filmcraft_project::MediaRef::File { .. });
    let can_reveal = app.session.project.resolve_media(id).is_some_and(|(_, m, _)| file(&m.media));
    nodes.push(row("file.reveal", json!({"items": [id.0]}), "Reveal in Finder", k("file.reveal")).enabled(can_reveal));
    if matches!(&kind, ItemKind::Media(m) if file(&m.media)) {
        nodes.push(Node::Separator);
        nodes.push(on_items(&one, "media.linkMedia", json!({}), "Link Media…", k("linkMedia")));
        nodes.push(on_items(&one, "media.makeOffline", json!({}), "Make Offline…", k("makeOffline")));
        // Create, Attach and Detach act on every target (#1885, #2280): Attach picks one file per clip and
        // pairs them by name, so it takes only the file clips (a sequence selected with one clip would be
        // the one a single pick attaches to). Reconnect picks a file for one clip
        let file_targets: Vec<u64> =
            targets.iter().copied().filter(|t| app.session.project.item(ItemId(*t)).and_then(|i| i.as_media()).is_some_and(|m| file(&m.media))).collect();
        let proxy = vec![
            on_items(targets, "media.createProxies", json!({}), "Create Proxies…", k("proxy.create")),
            on_items(&file_targets, "media.attachProxies", json!({}), "Attach Proxies…", k("proxy.attach")),
            on_items(&one, "media.reconnectFullRes", json!({}), "Reconnect Full Resolution Media…", k("proxy.reconnect")),
            on_items(targets, "media.detachProxies", json!({}), "Detach Proxies", k("proxy.detach")),
        ];
        nodes.push(Node::submenu(I18N.t(lang(), "Proxy").to_string(), proxy).keyed(k("proxy")));
    }
    nodes.push(Node::Separator);
    nodes.push(on_items(targets, "project.delete", json!({"items": targets}), "Clear", k("clear")));
    nodes
}

/// The Label submenu: the user's label names and colours, then the custom colours.
fn label_node(app: &FilmcraftApp, id: ItemId) -> Node {
    let prefs = &app.session.prefs.labels;
    let prefix = "project.itemMenu.label";
    let mut children: Vec<Node> = filmcraft_project::Label::ALL
        .into_iter()
        .map(|l| {
            Node::from(
                Item::new(
                    CommandRef::with_params("projectPanel.forItems", json!({"items": [id.0], "command": "edit.label", "params": {"label": l.name()}})),
                    super::labels::menu_name(prefs, l),
                )
                .swatch(super::labels::rgba(prefs, l, None))
                .key(format!("{prefix}.{}", l.name())),
            )
        })
        .collect();
    children.extend(super::custom_colors::items(app, &json!({"items": [id.0]}), prefix));
    Node::submenu(I18N.t(lang(), "Label").to_string(), children).keyed(prefix)
}

/// The rows of a bin's context menu in the panel keyed `prefix`.
pub(crate) fn bin_nodes(prefix: &str, bin: u64) -> Vec<Node> {
    let k = |part: &str| format!("{prefix}.binMenu.{part}");
    vec![
        row("projectPanel.queueBin", json!({"bin": bin}), "Send to Export Queue", k("queue")),
        Node::Separator,
        row("projectPanel.openBin", json!({"bin": bin, "how": "inPlace"}), "Open in Place", k("inPlace")),
        row("projectPanel.openBin", json!({"bin": bin, "how": "newTab"}), "Open in New Tab", k("newTab")),
        row("projectPanel.openBin", json!({"bin": bin, "how": "newWindow"}), "Open in New Window", k("newWindow")),
        Node::Separator,
        row("projectPanel.rename", json!({"bin": bin}), "Rename", k("rename")),
        row("file.newBin", json!({"parent": bin}), "New Bin", k("newBin")),
        Node::Separator,
        row("project.delete", json!({"items": [bin]}), "Clear", k("clear")),
    ]
}

/// The rows of a search bin's context menu in the panel keyed `prefix`: a search bin lists its matches under its
/// disclosure and opens nowhere else, and it is deleted as a search bin, not cleared as a bin of the project.
pub(crate) fn search_bin_nodes(prefix: &str, bin: u64) -> Vec<Node> {
    vec![row("project.deleteSearchBin", json!({"bin": bin}), "Delete Search Bin", format!("{prefix}.binMenu.deleteSearchBin"))]
}

/// The New Item rows, making their item in `bin` (`None`: the root).
pub(crate) fn new_item_nodes(prefix: &str, bin: Option<u64>) -> Vec<Node> {
    crate::panels::project::NEW_ITEMS
        .iter()
        .map(|(label, command)| {
            // Demo Footage has no bin
            let params = if *command == "file.importDemoFootage" { json!({}) } else { json!({"bin": bin, "newItem": true}) };
            row(command, params, label, format!("{prefix}.newItem.{command}"))
        })
        .collect()
}

/// The rows of the empty view's context menu; `bin` is the bin shown (`None`: the root).
pub(crate) fn background_nodes(prefix: &str, bin: Option<u64>) -> Vec<Node> {
    let k = |part: &str| format!("{prefix}.backgroundMenu.{part}");
    vec![
        row("file.newBin", json!({"parent": bin}), "New Bin", k("newBin")),
        row("file.newSearchBin", json!({}), "New Search Bin", k("newSearchBin")),
        row("edit.find", json!({}), "Find…", k("find")),
        row("clip.automateToSequence", json!({}), "Automate to Sequence…", k("automateToSequence")),
        // a floating bin's own Import goes to that bin; the root's to the default
        row("file.import", bin.map_or_else(|| json!({}), |bin| json!({"bin": bin})), "Import…", k("import")),
        row("file.importImageSequence", json!({"bin": bin}), "Import Image Sequence…", k("importImageSequence")),
        Node::submenu(I18N.t(lang(), "New Item").to_string(), new_item_nodes(prefix, bin)).keyed(k("newItem")),
    ]
}

/// The rows of a Freeform card's menu: stacking and card size for `targets` in `bin`, whose canvas
/// is `width` wide (unscaled), then the item's own rows.
pub(crate) fn card_nodes(app: &FilmcraftApp, prefix: &str, id: ItemId, targets: &[u64], bin: BinId, width: f32) -> Vec<Node> {
    let k = |part: &str| format!("{prefix}.cardMenu.{part}");
    // the targets' cards in this bin: its width lays them out, not another bin's cards
    let here: Vec<u64> = targets.iter().copied().filter(|i| app.session.project.root.parent_of(ItemId(*i)) == Some(bin)).collect();
    let stacked = app.session.project.item(id).is_some_and(|i| i.metadata.contains_key(pp::FREEFORM_STACK));
    let card_size = app.session.prefs.project_panel.freeform.card_size;
    let size = vec![
        row("project.freeform.resize", json!({"items": here, "step": 1, "width": width}), "Larger", k("size.larger")),
        row("project.freeform.resize", json!({"items": here, "step": -1, "width": width}), "Smaller", k("size.smaller")),
        row("project.freeform.resize", json!({"items": here, "size": card_size, "width": width}), "Default", k("size.default")),
    ];
    let mut nodes = vec![
        row("project.freeform.stack", json!({"items": here, "width": width}), "Stack", k("stack")).enabled(here.len() > 1),
        row("project.freeform.unstack", json!({"items": here, "width": width}), "Unstack", k("unstack")).enabled(stacked),
        Node::submenu(I18N.t(lang(), "Clip Size").to_string(), size).keyed(k("size")),
        Node::Separator,
    ];
    nodes.extend(item_nodes(app, id, targets));
    nodes
}

/// The rows of the empty Freeform canvas's menu for `bin`, whose canvas is `width` wide (unscaled).
pub(crate) fn canvas_nodes(app: &FilmcraftApp, prefix: &str, bin: BinId, width: f32) -> Vec<Node> {
    let k = |part: &str| format!("{prefix}.canvasMenu.{part}");
    let root = app.session.project.root.id;
    let names = pp::arrangement_names(&app.session.project, Some(bin));
    let named = |command: &str, part: &str| -> Vec<Node> {
        names.iter().map(|n| row(command, json!({"name": n, "bin": bin.0}), n, format!("{}.{n}", k(part)))).collect()
    };
    let mut nodes = vec![
        row("project.freeform.alignToGrid", json!({"bin": bin.0, "width": width}), "Align to Grid", k("alignToGrid")),
        row("project.freeform.reset", json!({"bin": bin.0}), "Reset to Grid", k("resetToGrid")),
        Node::Separator,
        row("projectPanel.saveArrangement", json!({"bin": bin.0, "width": width}), "Save Arrangement…", k("saveArrangement")),
        Node::submenu(I18N.t(lang(), "Restore Arrangement").to_string(), named("project.freeform.restoreArrangement", "restore"))
            .keyed(k("restoreArrangement"))
            .enabled(!names.is_empty()),
        Node::submenu(I18N.t(lang(), "Delete Arrangement").to_string(), named("project.freeform.deleteArrangement", "delete"))
            .keyed(k("deleteArrangement"))
            .enabled(!names.is_empty()),
        Node::Separator,
        row("projectPanel.freeformOptions", json!({}), "Freeform View Options…", k("options")),
        Node::Separator,
    ];
    nodes.extend(background_nodes(prefix, (bin != root).then_some(bin.0)));
    nodes
}

#[cfg(test)]
mod clear_tests {
    use super::clear_params;
    use filmcraft_project::ItemId;
    use serde_json::json;

    #[test]
    fn clear_falls_back_to_the_selected_bin() {
        assert_eq!(clear_params(&[], Some(7)), Some(json!({"items": [7]})));
        assert_eq!(clear_params(&[ItemId(3)], Some(7)), Some(json!({})));
        assert_eq!(clear_params(&[], None), None);
    }
}

#[cfg(test)]
mod search_bin_tests {
    use super::*;
    use filmcraft_project::{FindOp, FindQuery, SearchBin, SequenceSettings};

    /// A search bin is queried once per pass however often the view asks for its row and its children, and lists
    /// what the query finds.
    #[test]
    fn search_bin_matches_are_found_once_per_pass() {
        let mut session = filmcraft_engine::Session::default();
        let project = std::sync::Arc::make_mut(&mut session.project);
        let a = project.new_sequence("Beach A", SequenceSettings::default(), 1, 1, None);
        project.new_sequence("Interview", SequenceSettings::default(), 1, 1, None);
        let b = project.new_sequence("Beach B", SequenceSettings::default(), 1, 1, None);
        let id = BinId(project.alloc_id());
        let query = FindQuery::simple("Name", FindOp::Contains, "beach");
        project.search_bins.push(SearchBin { id, name: "Beach".into(), query: query.clone() });
        let app = FilmcraftApp::new(session, &egui::Context::default());
        let top = app.session.project.root.id;
        let model = FilmBins::new(&app, top, true, true);
        let key = ProjectKey::Bin(id.0);
        let mut row = BinItem::default();
        for _ in 0..3 {
            model.item(&key, &mut row);
            let mut children = Vec::new();
            model.children(Some(&key), &mut children);
            let items: Vec<ItemId> =
                children.iter().filter_map(|c| if let ModelEntry::Item(ProjectKey::Item(i)) = c { Some(ItemId(*i)) } else { None }).collect();
            assert_eq!(items, vec![a, b]);
        }
        assert_eq!(row.name, "Beach (2)");
        let results = model.search_results.borrow();
        assert_eq!(results.len(), 1);
        assert_eq!(results.get(&id).map(|r| r.len()), Some(2));
        assert_eq!(query.find(&app.session.project), vec![a, b]);
    }
}

#[cfg(test)]
mod badge_tests {
    use super::*;
    use filmcraft_project::Label;
    use filmcraft_time::TimeRange;

    /// Every subclip in a chain over missing media shows the badge its media shows: the badge reads
    /// the media the chain ends in, and the missing state recorded for that media item.
    #[test]
    fn a_subclip_of_a_subclip_of_missing_media_shows_its_media_badge() {
        let mut session = filmcraft_engine::Session::default();
        let media = ItemId(session.execute("file.newBarsAndTone", json!({"seconds": 4})).unwrap()["item"].as_u64().unwrap());
        let project = std::sync::Arc::make_mut(&mut session.project);
        let range = TimeRange::new(Tick::ZERO, project.item(media).unwrap().duration());
        let subclip = project.add_item("Sub", Label::Iris, ItemKind::Subclip { parent: media, range, restrict_trims: true }, None);
        let nested = project.add_item("Sub of Sub", Label::Iris, ItemKind::Subclip { parent: subclip, range, restrict_trims: true }, None);
        session.offline.missing.push(media);
        let app = FilmcraftApp::new(session, &egui::Context::default());
        let model = FilmBins::new(&app, app.session.project.root.id, true, true);
        let status = |id: ItemId| {
            let mut row = BinItem::default();
            model.item(&ProjectKey::Item(id.0), &mut row);
            row.status
        };
        assert!(matches!(status(media), TileStatus::Offline(Some(_))), "the missing media shows its badge: {:?}", status(media));
        for id in [subclip, nested] {
            assert_eq!(format!("{:?}", status(id)), format!("{:?}", status(media)), "subclip {id:?}");
        }
    }
}

#[cfg(test)]
mod thumb_tests {
    use super::*;
    use crate::panels::project::Hover;
    use filmcraft_time::TICKS_PER_SECOND;
    use std::sync::Arc;

    /// Hover-scrubbing an item whose poster frame has decoded must keep returning a picture
    /// (never `ThumbRender::Blank`) while the newly scrubbed frame is still decoding, and switch
    /// to the scrubbed frame once it lands.
    #[test]
    fn hover_scrub_holds_cached_picture_while_new_frame_decodes() {
        let mut session = filmcraft_engine::Session::default();
        let item_id = ItemId(session.execute("file.newBarsAndTone", json!({"seconds": 10})).unwrap()["item"].as_u64().unwrap());
        let ctx = egui::Context::default();
        let frames = Arc::new(crate::frames::FrameServer::new(session.media.clone(), session.services.clone(), session.previews.clone(), 0));
        let mut app = FilmcraftApp::with_frames(session, frames, &ctx);
        let key = ProjectKey::Item(item_id.0);
        let req = ThumbRequest::for_cell(160.0, 1.0);
        let solid = |r: u8, g: u8| Arc::new(crate::frames::Rgba { w: 2, h: 2, px: [r, g, 0, 255].repeat(4) });

        // Before any frame decodes, the tile falls back to the placeholder glyph.
        assert!(matches!(FilmThumbs { app: &app }.render(&key, &req), ThumbRender::Blank));

        // Seed the resting poster frame (30% of 10s = 3.0s).
        let (poster_key, ..) = FilmThumbs { app: &app }.frame(&key, req.side).unwrap();
        app.frames.seed_cached(poster_key, solid(200, 10));
        let rev_poster = FilmThumbs { app: &app }.revision(&key, &req);
        match (FilmThumbs { app: &app }).render(&key, &req) {
            ThumbRender::Ready(img) => assert_eq!(img.pixels[0].r(), 200),
            _ => panic!("expected cached poster frame"),
        }

        // Scrub to an uncached position (8.0s): must keep showing the poster frame instead of Blank.
        let scrub_t = Tick(8 * TICKS_PER_SECOND);
        app.ui.project_panel.hover = Some(Hover { item: item_id.0, time: scrub_t.0, frame: 1 });
        let (scrub_key, ..) = FilmThumbs { app: &app }.frame(&key, req.side).unwrap();
        assert_ne!(scrub_key.frame, poster_key.frame);
        assert_eq!(FilmThumbs { app: &app }.revision(&key, &req), rev_poster);
        match (FilmThumbs { app: &app }).render(&key, &req) {
            ThumbRender::Ready(img) => assert_eq!(img.pixels[0].r(), 200, "must hold poster frame while scrubbing"),
            _ => panic!("hover-scrubbing over an uncached frame must not return ThumbRender::Blank"),
        }

        // Once the scrubbed frame finishes decoding, revision changes and render returns it.
        app.frames.seed_cached(scrub_key, solid(10, 220));
        assert_ne!(FilmThumbs { app: &app }.revision(&key, &req), rev_poster);
        match (FilmThumbs { app: &app }).render(&key, &req) {
            ThumbRender::Ready(img) => assert_eq!(img.pixels[0].g(), 220),
            _ => panic!("expected decoded scrub frame"),
        }
    }
}
