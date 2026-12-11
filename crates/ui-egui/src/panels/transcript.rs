//! The Text panel's Transcript tab.
//!
//! It shows one of two transcripts, chosen at the bottom left: the **sequence** transcript (the
//! words heard in the active sequence, in sequence time) or the **source** transcript (every word
//! of the clip in the Source monitor, in media time). Either reads as paragraphs: the speaker at
//! the left (a menu: give the paragraph to another speaker, rename, add or remove one), the
//! paragraph's timecodes, then its words, with pauses shown as `[···]`, filler words dimmed and
//! markers drawn in their colour before the word they sit on.
//!
//! - Click a word, Shift+click or drag to select: the selection marks In and Out (in the sequence,
//!   or in the Source monitor for the source view).
//! - Sequence view: Lift / Extract cut the selection out of the timeline, and Cut, Copy and Paste
//!   move it: the words' clips go to the clipboard and Paste inserts them before the word chosen.
//!   Source view: Insert / Overwrite put the selection into it.
//! - Double-click a paragraph (or the pen) to correct its text; Return applies, Escape cancels.
//! - The filter next to the search steps through search results, filler words, pauses or one
//!   speaker's paragraphs; results can be deleted one at a time or all at once, by extract or lift,
//!   and search results replaced.
//! - Moving: in the sequence view a grip beside the selected words drags them; a blue line shows
//!   the gap between words they will go to, and dropping moves them and their footage there.
//! - Sections: a marker with a duration tints the words it spans and writes its name where they
//!   begin, with a closing mark after the last one. Add Marker (M, or the word's menu) with words
//!   selected marks them as a section; clicking the name (or Option+click on a tinted word)
//!   selects the section's words, and the Sections filter steps from one section to the next.
//!
//! Every action is an engine command (`transcript.*`); every widget registers an automation id
//! (`text.transcript.*`).

use std::sync::Arc;

use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use filmcraft_edit::transcript::{Pause, SearchOptions, word_at};
use filmcraft_engine::transcript::sections::{self, Section};
use filmcraft_project::{ItemId, Marker};
use filmcraft_time::{FrameRate, Tick, TimeDisplay, format_time};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use craft::behavior::IconId;
use craft::host::PickRequest;
use craft::ui::contract::{Bind, Props as _, Show as _, Sizing};
use craft::ui::primitives::{IconSpec, paint_icon as paint_svg_icon};
use craft::ui::runtime::env::Env;
use craft::ui::style::StyleColor;
use craft::ui::text::TextField;

use super::marker_properties::Owner;
use super::text::speech_available;
use super::transcript_cache::{Content, Hits, View};
use crate::FilmcraftApp;
use crate::dock::PanelKind;

/// What the results bar steps through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Filter {
    #[default]
    Text,
    Fillers,
    Pauses,
    Speakers,
    Sections,
}

impl Filter {
    const ALL: [Filter; 5] = [Filter::Text, Filter::Fillers, Filter::Pauses, Filter::Speakers, Filter::Sections];
    fn id(self) -> &'static str {
        match self {
            Filter::Text => "text",
            Filter::Fillers => "fillers",
            Filter::Pauses => "pauses",
            Filter::Speakers => "speakers",
            Filter::Sections => "sections",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Filter::Text => tl!("Text"),
            Filter::Fillers => tl!("Filler words"),
            Filter::Pauses => tl!("Pauses"),
            Filter::Speakers => tl!("Speakers"),
            Filter::Sections => tl!("Sections"),
        }
    }
}

/// A paragraph being corrected: its words and the text typed so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Editing {
    pub from: usize,
    pub to: usize,
    pub text: String,
    /// What the words read when the correction began. Words that no longer read so were changed
    /// from somewhere else (an undo, a command), and the correction is dropped.
    pub original: String,
    /// The text field has yet to take the keyboard.
    pub focus: bool,
    /// The characters to select once the field has the keyboard: the words the correction was
    /// opened on, so typing replaces them.
    pub select: Option<(usize, usize)>,
}

/// The Transcript tab's own state (kept with the workspace, except what is being typed).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscriptUi {
    /// Show the Source monitor clip's transcript, not the sequence's.
    pub source: bool,
    /// Switch between the two with the monitor in use.
    pub follow_monitor: bool,
    pub filter: Filter,
    /// The speaker the Speakers filter lists.
    pub speaker: Option<String>,
    pub replace_open: bool,
    pub whole_word: bool,
    pub match_case: bool,
    pub show_pauses: bool,
    pub show_fillers: bool,
    pub show_low_confidence: bool,
    /// Draw the sequence's markers (the clip's, in the source view) at the words they sit on.
    pub show_markers: bool,
    pub auto_scroll: bool,
    /// The shortest silence shown and listed as a pause, in seconds.
    pub min_pause: f32,
    /// Deleting a result lifts it (leaves the gap) instead of extracting it.
    pub lift: bool,
    pub text_size: f32,
    /// Transcribe…: the language (empty: the setting) and whether speakers are told apart.
    pub language: String,
    pub separate_speakers: bool,
    #[serde(skip)]
    pub result: usize,
    #[serde(skip)]
    pub replace_with: String,
    #[serde(skip)]
    pub editing: Option<Editing>,
    #[serde(skip)]
    pub name_draft: String,
    /// A word to bring into view on the next frame.
    #[serde(skip)]
    pub scroll_to: Option<usize>,
    /// Bring the current result into view once the results are listed again: after choosing a
    /// filter, typing a search or deleting a result.
    #[serde(skip)]
    pub reveal: bool,
    #[serde(skip)]
    drag_anchor: Option<usize>,
    /// The selected words being dragged by their grip, to be moved where they are dropped.
    #[serde(skip)]
    moving: Option<(usize, usize)>,
    #[serde(skip)]
    last_current: Option<usize>,
    #[serde(skip)]
    shown: Option<(u64, bool, Option<u64>)>,
    #[serde(skip)]
    sizes: Sizes,
}

/// What a paragraph's drawn size depends on.
#[derive(Clone, Default)]
struct SizesFor {
    content: Arc<Content>,
    /// The pauses marked in the text (`None`: no marks).
    pauses: Option<Arc<Vec<Pause>>>,
    /// The words the markers are drawn before, and the word a section's closing mark follows.
    marks: Vec<(usize, Option<usize>)>,
    /// The list's width, the text size, pixels per point, and whether the speaker has a column.
    metrics: [f32; 3],
    wide: bool,
}

impl SizesFor {
    fn same(&self, o: &SizesFor) -> bool {
        Arc::ptr_eq(&self.content, &o.content)
            && self.pauses.as_ref().map(Arc::as_ptr) == o.pauses.as_ref().map(Arc::as_ptr)
            && self.marks == o.marks
            && self.metrics == o.metrics
            && self.wide == o.wide
    }
}

/// Each paragraph's size as last drawn. A paragraph out of view takes this much room and is not
/// laid out, so a long transcript costs what is on screen. Holding the content keeps its
/// allocation from being reused by another transcript while the sizes are kept.
#[derive(Clone, Default)]
struct Sizes {
    of: SizesFor,
    drawn: Vec<Option<egui::Vec2>>,
}

impl Sizes {
    /// Forget the sizes when they were measured for another transcript or layout.
    fn keep_for(&mut self, of: SizesFor) {
        if !self.of.same(&of) || self.drawn.len() != of.content.paragraphs.len() {
            self.drawn = vec![None; of.content.paragraphs.len()];
            self.of = of;
        }
    }
}

impl std::fmt::Debug for Sizes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sizes").field("paragraphs", &self.drawn.len()).finish()
    }
}

// Measurements, not state: two tabs set the same way are equal whatever they have drawn.
impl PartialEq for Sizes {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Default for TranscriptUi {
    fn default() -> Self {
        Self {
            source: false,
            follow_monitor: false,
            filter: Filter::Text,
            speaker: None,
            replace_open: false,
            whole_word: false,
            match_case: false,
            show_pauses: true,
            show_fillers: true,
            show_low_confidence: false,
            show_markers: true,
            auto_scroll: true,
            min_pause: 1.0,
            lift: false,
            text_size: 13.0,
            language: String::new(),
            separate_speakers: true,
            result: 0,
            replace_with: String::new(),
            editing: None,
            name_draft: String::new(),
            scroll_to: None,
            reveal: false,
            drag_anchor: None,
            moving: None,
            last_current: None,
            shown: None,
            sizes: Sizes::default(),
        }
    }
}

/// A recogniser confidence under this is a word worth a second look.
const LOW_CONFIDENCE: f32 = 0.6;

/// The theme colours this panel draws with, read from the active `craft::ui` environment.
#[derive(Clone, Copy)]
struct Tokens {
    app_bg: Color32,
    field_bg: Color32,
    field_border: Color32,
    separator: Color32,
    text: Color32,
    text_dim: Color32,
    text_faint: Color32,
    icon: Color32,
    accent: Color32,
    accent_hover: Color32,
    hot_text: Color32,
    hover: Color32,
    row_selected: Color32,
}

fn rgba(c: craft::theme::Rgba) -> Color32 {
    let [r, g, b, a] = c.0;
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

impl Tokens {
    fn from_colors(c: &craft::theme::ColorTokens) -> Self {
        Self {
            app_bg: rgba(c.surface.sunken),
            field_bg: rgba(c.surface.sunken),
            field_border: rgba(c.line.control_edge),
            separator: rgba(c.line.divider),
            text: rgba(c.text.normal),
            text_dim: rgba(c.text.muted),
            text_faint: rgba(c.text.faint),
            icon: rgba(c.text.normal),
            accent: rgba(c.accent.strong),
            accent_hover: rgba(c.accent.strong_hover),
            hot_text: rgba(c.accent.text),
            hover: rgba(c.state.hover),
            row_selected: rgba(c.state.selected),
        }
    }

    fn of(ui: &egui::Ui) -> Self {
        Self::from_colors(&Env::of(ui).tokens.color)
    }

    fn ui(size: f32) -> egui::FontId {
        egui::FontId::proportional(size)
    }

    fn semibold(size: f32) -> egui::FontId {
        egui::FontId::new(size, egui::FontFamily::Name(craft::ui::fonts::SEMIBOLD.into()))
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Captions,
    ChevronDown,
    Export,
    Extract,
    Film,
    Hamburger,
    Insert,
    Lift,
    Link,
    Overwrite,
    Pause,
    Pen,
    Razor,
    Sequence,
    StepBack,
    StepFwd,
}

impl Icon {
    fn id(self) -> &'static str {
        match self {
            Icon::Captions => "captions",
            Icon::ChevronDown => "chevron_down",
            Icon::Export => "export",
            Icon::Extract => "extract_clip",
            Icon::Film => "film",
            Icon::Hamburger => "menu",
            Icon::Insert => "insert_clip",
            Icon::Lift => "lift_clip",
            Icon::Link => "link",
            Icon::Overwrite => "overwrite_clip",
            Icon::Pause => "pause",
            Icon::Pen => "pen_tool",
            Icon::Razor => "razor",
            Icon::Sequence => "sequence",
            Icon::StepBack => "step_back",
            Icon::StepFwd => "step_forward",
        }
    }
}

fn paint_icon(ui: &egui::Ui, rect: Rect, icon: Icon, color: Color32) {
    let env = Env::of(ui);
    let spec = IconSpec::svg(IconId::new(icon.id())).color(StyleColor(color));
    paint_svg_icon(ui.painter(), &env.tokens, env.direction, rect, &spec);
}

fn set_bounds(node: &mut egui::accesskit::Node, rect: Rect) {
    node.set_bounds(egui::accesskit::Rect { x0: f64::from(rect.min.x), y0: f64::from(rect.min.y), x1: f64::from(rect.max.x), y1: f64::from(rect.max.y) });
}

fn tag(ui: &egui::Ui, resp: &egui::Response, key: &str, label: &str, enabled: bool) {
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.set_author_id(key);
        if node.label().is_none() && !label.is_empty() {
            node.set_label(label);
        }
        if node.bounds().is_none() {
            set_bounds(node, resp.rect);
        }
        if !enabled {
            node.set_disabled();
        }
    });
}

fn show_context_menu(ui: &egui::Ui, resp: &egui::Response, add_contents: impl FnOnce(&mut egui::Ui)) {
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.add_action(egui::accesskit::Action::ShowContextMenu);
    });
    let asked = ui.input(|i| {
        i.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::AccessKitActionRequest(req)
                    if req.action == egui::accesskit::Action::ShowContextMenu && req.target_node == egui::accesskit::NodeId(resp.id.value())
            )
        })
    });
    let mut popup = egui::Popup::context_menu(resp).anchor(egui::PopupAnchor::Position(resp.rect.left_bottom()));
    if asked {
        popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
    }
    popup.show(add_contents);
}

fn tag_rect(ui: &mut egui::Ui, rect: Rect, key: &str, label: &str) {
    let resp = ui.interact(rect, egui::Id::unique(("auto", key)), Sense::hover());
    tag(ui, &resp, key, label, true);
}

fn tool_button(ui: &mut egui::Ui, r: Rect, icon: Icon, id: &str, label: &str, enabled: bool) -> bool {
    let t = Tokens::of(ui);
    let resp = ui.interact(r, egui::Id::unique(("text-tool", id)), if enabled { Sense::click() } else { Sense::hover() });
    if enabled && resp.hovered() {
        ui.painter().rect_filled(r, 3.0, t.hover);
    }
    paint_icon(ui, r.shrink(5.0), icon, if enabled { t.icon } else { t.text_faint });
    tag(ui, &resp, id, label, enabled);
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.set_role(egui::accesskit::Role::Button);
    });
    resp.on_hover_text(label).clicked() && enabled
}

fn icon_toggle(ui: &mut egui::Ui, r: Rect, icon: Icon, on: bool, t: &Tokens, id: egui::Id) -> egui::Response {
    let resp = ui.interact(r, id, Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 3.0, t.hover);
    }
    paint_icon(ui, r.shrink(4.0), icon, if on { t.accent } else { t.icon });
    resp
}

fn dropdown_text(ui: &mut egui::Ui, r: Rect, text: &str, t: &Tokens, id: egui::Id) -> egui::Response {
    let resp = ui.interact(r, id, Sense::click());
    ui.painter().rect_filled(r, 3.0, if resp.hovered() { t.hover } else { t.field_bg });
    ui.painter().rect_stroke(r, 3.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    let clip = Rect::from_min_max(pos2(r.min.x + 6.0, r.min.y), pos2(r.max.x - 18.0, r.max.y));
    ui.painter().with_clip_rect(clip).text(pos2(r.min.x + 6.0, r.center().y), Align2::LEFT_CENTER, text, Tokens::ui(11.5), t.text);
    paint_icon(ui, Rect::from_center_size(pos2(r.max.x - 10.0, r.center().y), vec2(10.0, 10.0)), Icon::ChevronDown, t.text_dim);
    resp
}

fn marker_glyph(painter: &egui::Painter, r: Rect, tip: f32, color: Color32) {
    let tip = tip.min(r.height() * 0.5);
    let mid_y = r.max.y - tip;
    let pts = vec![r.left_top(), r.right_top(), pos2(r.max.x, mid_y), pos2(r.center().x, r.max.y), pos2(r.min.x, mid_y)];
    painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// The colour behind a result the filter lists, and behind the current one. Both come from the
/// theme, so they follow it.
fn hit_fill(t: &Tokens, current: bool) -> Color32 {
    if current { t.accent.gamma_multiply(0.4) } else { t.hover }
}

/// Relative luminance (WCAG 2) of an opaque colour.
fn luminance(c: Color32) -> f32 {
    let f = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
}

/// The contrast ratio of two opaque colours (WCAG 2: 1 to 21).
fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// A fill as it is seen: over the background it is painted on.
fn over(fill: Color32, back: Color32) -> Color32 {
    let keep = 1.0 - f32::from(fill.a()) / 255.0;
    let mix = |f: u8, b: u8| (f32::from(f) + f32::from(b) * keep).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(mix(fill.r(), back.r()), mix(fill.g(), back.g()), mix(fill.b(), back.b()))
}

/// The colour for the quiet labels (timecodes, pause marks) on `back`: the faintest of the
/// theme's text colours that still reads at 4.5 to 1 there (WCAG 1.4.3).
fn quiet_text(t: &Tokens, back: Color32) -> Color32 {
    [t.text_faint, t.text_dim].into_iter().find(|&c| contrast(c, back) >= 4.5).unwrap_or(t.text)
}

/// The tint behind a section's words: the marker's colour laid over the list's background, as
/// strong as it can be while the words on it, all in the text colour, read at 4.5 to 1 (WCAG
/// 1.4.3). Opaque, so it looks the same wherever it is drawn.
fn section_fill(t: &Tokens, color: Color32) -> Color32 {
    let mix = |alpha: f32| {
        let m = |c: u8, b: u8| (f32::from(c) * alpha + f32::from(b) * (1.0 - alpha)).round() as u8;
        Color32::from_rgb(m(color.r(), t.app_bg.r()), m(color.g(), t.app_bg.g()), m(color.b(), t.app_bg.b()))
    };
    let mut alpha = 0.45;
    loop {
        let fill = mix(alpha);
        if alpha <= 0.1 || contrast(t.text, fill) >= 4.5 {
            return fill;
        }
        alpha -= 0.025;
    }
}

/// The media item whose transcript the source view shows: the Source monitor's clip.
pub(crate) fn source_media(app: &FilmcraftApp) -> Option<ItemId> {
    let item = app.session.state.source_item?;
    app.session.project.resolve_media(item).map(|(root, _, _)| root)
}

/// The view the tab shows now (`None`: the source view with no clip in the Source monitor).
pub(crate) fn view(app: &FilmcraftApp) -> Option<View> {
    if app.ui.transcript.source { source_media(app).map(View::Source) } else { Some(View::Sequence) }
}

/// The command that marks the words `a..=b` of the shown transcript.
pub(crate) fn select_command(view: View, a: usize, b: usize) -> (String, Value) {
    match view {
        View::Sequence => ("transcript.select".into(), json!({"from": a.min(b), "to": a.max(b)})),
        View::Source(item) => ("transcript.selectSource".into(), json!({"item": item.0, "from": a.min(b), "to": a.max(b)})),
    }
}

/// A file chooser to open once the frame is drawn.
enum Later {
    Export(&'static str, Option<ItemId>),
    Import(ItemId),
    Merge(ItemId),
    /// Mark these words as an unnamed section, then open Edit Marker on it to name it.
    NameSection(Value),
}

pub(crate) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut st = std::mem::take(&mut app.ui.transcript);
    if st.follow_monitor {
        match app.ui.focused {
            PanelKind::Source => st.source = true,
            PanelKind::Program | PanelKind::Timeline => st.source = false,
            _ => {}
        }
    }
    let mut out = Asked::default();
    let bottom = Rect::from_min_max(pos2(rect.min.x, rect.max.y - 28.0), rect.max);
    let body_rect = Rect::from_min_max(rect.min, pos2(rect.max.x, bottom.min.y));
    body(app, ui, body_rect, &mut st, &mut out);
    bottom_bar(app, ui, bottom, &mut st, &mut out);
    app.ui.transcript = st;
    run(app, ui, out.actions);
    for l in out.later {
        match l {
            Later::NameSection(p) => name_new_section(app, ui.ctx(), p),
            l => choose_file(app, l),
        }
    }
}

/// Mark a section with no name and open Edit Marker on it, its name field ready to type in.
fn name_new_section(app: &mut FilmcraftApp, ctx: &egui::Context, p: Value) {
    let item = p.get("item").and_then(Value::as_u64).map(ItemId);
    match crate::menus::invoke(app, ctx, "transcript.markSection", p) {
        Ok(v) => {
            let id = v["marker"].as_u64();
            let owner = match item {
                Some(i) => Some(Owner::Source(i.0)),
                None => app.session.state.active_sequence.map(|q| Owner::Sequence(q.0)),
            };
            if let (Some(m), Some(owner)) = (markers_of(app, item).into_iter().find(|m| Some(m.id.0) == id), owner) {
                super::marker_properties::open_owned(app, ctx, &m, owner);
            }
        }
        Err(e) => app.ui.status = e,
    }
}

/// The selected words, unless the tab last showed them in a project since replaced: another project
/// may have the same ids, and the word numbers mean other words there. The tab forgets them when
/// it is next drawn; a shortcut or a menu command that comes first sees nothing selected.
pub(crate) fn selection(app: &FilmcraftApp) -> Option<(usize, usize)> {
    let replaced = app.ui.transcript.shown.is_some_and(|(document, ..)| document != app.session.document_epoch);
    app.ui.transcript_sel.filter(|_| !replaced)
}

/// Add Marker (M, a monitor's button, the Markers menu) while the Transcript tab has the keyboard
/// and two or more of its words are selected: the words become a section, named from what they
/// say. With one word selected, a text field in use, or from `engine.execute`, it is an ordinary
/// marker at the playhead.
pub(crate) fn section_from_selection(app: &FilmcraftApp, ctx: &egui::Context, id: &str, params: &Value) -> Option<(String, Value)> {
    if id != "markers.add"
        || app.engine_call
        || app.ui.focused != PanelKind::Text
        || app.ui.text_tab != "Transcript"
        || ctx.text_edit_focused()
        || !params.as_object().is_none_or(|m| m.is_empty())
    {
        return None;
    }
    let (a, b) = selection(app).filter(|(a, b)| a != b)?;
    let mut p = json!({"from": a.min(b), "to": a.max(b)});
    if app.ui.transcript.source {
        p["item"] = json!(source_media(app)?.0);
    }
    Some(("transcript.markSection".into(), p))
}

/// The actions of one gesture, in order: one that fails stops the rest (an Insert after the marks
/// for it failed would insert what was marked before) and its error goes on the status line.
fn run(app: &mut FilmcraftApp, ui: &egui::Ui, actions: Vec<(String, Value)>) {
    let ctx = ui.ctx().clone();
    for (cmd, p) in actions {
        if let Err(e) = crate::menus::invoke(app, &ctx, &cmd, p) {
            app.ui.status = e;
            break;
        }
    }
}

fn choose_file(app: &mut FilmcraftApp, l: Later) {
    let report = |app: &mut FilmcraftApp, r: Result<Value, filmcraft_engine::EngineError>, done: String| {
        app.ui.status = match r {
            Ok(_) => done,
            Err(e) => e.to_string(),
        }
    };
    // ids are only unique within a project: one opened while a dialog was open may reuse them
    let document = app.session.document_epoch;
    match l {
        Later::Export(ext, item) => {
            // named after the clip, or the sequence
            let name = match item.or(app.session.state.active_sequence).and_then(|i| app.session.project.item(i)) {
                Some(i) => i.name.clone(),
                None => tl!("Transcript").to_string(),
            };
            // the sequence's transcript is of the sequence it was asked for: not of another one
            // made active while the dialog was open
            let sequence = app.session.state.active_sequence;
            let request = PickRequest::save("transcript")
                .title(tl!("Transcript"))
                .file_name(format!("{name}.{ext}"))
                .suggested_extension(ext)
                .filter(tl!("Transcript"), &[ext]);
            app.pick_ui(request, move |app, picked| {
                let Some(path) = picked.first_path() else { return };
                if app.session.document_epoch != document {
                    app.ui.status = tl!("Not exported: another project is open now. Export its transcript again.").into();
                    return;
                }
                if item.is_none() && app.session.state.active_sequence != sequence {
                    app.ui.status = tl!("Not exported: another sequence is active now. Export its transcript again.").into();
                    return;
                }
                let mut p = json!({"path": path, "format": ext});
                if let Some(i) = item {
                    p["item"] = json!(i.0);
                }
                let r = app.session.execute("transcript.exportFile", p);
                report(app, r, tl!("Transcript exported").to_string());
            });
        }
        Later::Import(item) => {
            let request = PickRequest::open("transcript").title(tl!("Transcript")).filter(tl!("Transcript"), &["json"]);
            app.pick_ui(request, move |app, picked| {
                let Some(path) = picked.first_path() else { return };
                if app.session.document_epoch != document {
                    app.ui.status = tl!("Not imported: another project is open now. Import the transcript again.").into();
                    return;
                }
                let r = app.session.execute("transcript.import", json!({"item": item.0, "path": path}));
                report(app, r, tl!("Transcript imported").to_string());
            });
        }
        Later::Merge(item) => {
            let request = PickRequest::open("transcript").title(tl!("Corrected transcript text")).filter(tl!("Corrected transcript text"), &["txt"]);
            app.pick_ui(request, move |app, picked| {
                let Some(path) = picked.first_path() else { return };
                if app.session.document_epoch != document {
                    app.ui.status = tl!("Not merged: another project is open now. Merge the corrected text again.").into();
                    return;
                }
                let r = app.session.execute("transcript.mergeText", json!({"item": item.0, "path": path}));
                let done = match &r {
                    Ok(v) => tlf!("Merged the corrected text: {n} words changed", n = v["changed"].as_u64().unwrap_or(0)),
                    Err(_) => String::new(),
                };
                report(app, r, done);
            });
        }
        Later::NameSection(_) => {}
    }
}

/// A text button with a border (the results bar's Replace, Delete…).
fn text_button(ui: &mut egui::Ui, r: Rect, id: &str, label: &str, enabled: bool, on: bool) -> bool {
    let t = Tokens::of(ui);
    let resp = ui.interact(r, egui::Id::unique(("text-transcript-button", id)), if enabled { Sense::click() } else { Sense::hover() });
    let fill = if on {
        t.row_selected
    } else if enabled && resp.hovered() {
        t.hover
    } else {
        t.field_bg
    };
    ui.painter().rect_filled(r, 4.0, fill);
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, Tokens::ui(11.5), if enabled { t.text } else { t.text_faint });
    tag(ui, &resp, id, label, enabled);
    enabled && resp.clicked()
}

fn bottom_bar(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, st: &mut TranscriptUi, out: &mut Asked) {
    let t = Tokens::of(ui);
    let y = rect.center().y;
    let mut x = rect.min.x + 10.0;
    for (source, icon, id, label) in [
        (true, Icon::Film, "text.transcript.view.source", tl!("Source transcript: the clip in the Source monitor")),
        (false, Icon::Sequence, "text.transcript.view.sequence", tl!("Sequence transcript")),
    ] {
        let r = Rect::from_center_size(pos2(x + 11.0, y), vec2(22.0, 22.0));
        let on = st.source == source;
        if on {
            ui.painter().rect_filled(r, 3.0, t.row_selected);
        }
        let resp = icon_toggle(ui, r, icon, on, &t, egui::Id::unique(id));
        tag(ui, &resp, id, label, true);
        if resp.on_hover_text(label).clicked() {
            if source && !st.source && source_media(app).is_none() {
                out.actions.extend(open_word_in_source(app));
            }
            st.source = source;
            // a choice made by hand stands until the monitor in use changes again
            st.follow_monitor = false;
        }
        x += 26.0;
    }
    let mut child =
        ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(x + 6.0, rect.min.y + 3.0), pos2(rect.max.x - 8.0, rect.max.y - 3.0))));
    child.horizontal_centered(|ui| {
        let resp = ui.checkbox(&mut st.follow_monitor, egui::RichText::new(tl!("Follow active monitor")).size(11.5).color(t.text_dim));
        tag(ui, &resp, "text.transcript.followMonitor", "Follow active monitor", true);
        if ui.available_width() > 150.0 {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().slider_width = 90.0;
                let resp = ui.add(egui::Slider::new(&mut st.text_size, 11.0..=22.0).show_value(false)).on_hover_text(tl!("Text size"));
                tag(ui, &resp, "text.transcript.textSize", "Text size", true);
            });
        }
    });
}

/// With no clip in the Source monitor, the source view opens the clip the editor was reading in
/// the sequence transcript: the selected word's, else the one at the playhead, at that word.
fn open_word_in_source(app: &FilmcraftApp) -> Vec<(String, Value)> {
    let words = filmcraft_engine::transcript::sequence_words(&app.session);
    let at = app.ui.transcript_sel.map(|(a, b)| a.min(b)).filter(|&i| i < words.len()).or_else(|| word_at(&words, app.session.playhead()));
    let Some(w) = at.and_then(|i| words.get(i)) else { return Vec::new() };
    let Some(time) = app.session.project.transcripts.get(&w.item).and_then(|t| t.words.get(w.index)).map(|x| x.start) else { return Vec::new() };
    vec![("source.open".into(), json!({"item": w.item.0})), ("source.setPlayhead".into(), json!({"time": time.0}))]
}

/// The Transcribe invitation, for a sequence or a clip without a transcript.
fn empty_state(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, item: Option<ItemId>, out: &mut Asked) {
    let t = Tokens::of(ui);
    let c = rect.center();
    paint_icon(ui, Rect::from_center_size(c - vec2(0.0, 70.0), vec2(40.0, 40.0)), Icon::Captions, t.text_dim);
    let title = if item.is_some() { tl!("Transcribe clip") } else { tl!("Transcribe sequence") };
    ui.painter().text(c - vec2(0.0, 30.0), Align2::CENTER_CENTER, title, Tokens::semibold(16.0), t.text);
    let available = speech_available(app);
    let note = if available {
        tl!("Speech-to-text turns the dialogue into editable text.")
    } else {
        tl!("This build has no speech-to-text; import a transcript with transcript.set.")
    };
    ui.painter().text(c - vec2(0.0, 8.0), Align2::CENTER_CENTER, note, Tokens::ui(12.0), t.text_dim);
    let r = Rect::from_center_size(c + vec2(0.0, 26.0), vec2(200.0, 26.0));
    // without speech-to-text the button is shown disabled: it looked ready and a click did
    // nothing visible (the refusal only flashed in the status bar, #2402)
    let resp = ui.interact(r, egui::Id::unique("text.transcript.generate"), if available { Sense::click() } else { Sense::hover() });
    let fill = match (available, resp.hovered()) {
        (false, _) => t.separator,
        (true, true) => t.accent_hover,
        (true, false) => t.accent,
    };
    ui.painter().rect_filled(r, 13.0, fill);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, tl!("Transcribe"), Tokens::semibold(12.0), if available { Color32::WHITE } else { t.text_dim });
    tag(ui, &resp, "text.transcript.generate", "Transcribe", available);
    if available && resp.clicked() {
        out.actions.push(("transcript.generate".into(), item.map_or(json!({}), |i| json!({"items": [i.0]}))));
    } else if !available {
        resp.on_hover_text(note);
    }
    // a transcript made elsewhere can come in for the clip
    if let Some(i) = item {
        let r = Rect::from_center_size(c + vec2(0.0, 60.0), vec2(200.0, 24.0));
        if text_button(ui, r, "text.transcript.importFile", tl!("Import transcript…"), true, false) {
            out.later.push(Later::Import(i));
        }
    }
}

/// The transcript on show this frame, and what is selected and found in it.
struct Shown {
    /// The clip, in the source view.
    item: Option<ItemId>,
    view: View,
    content: Arc<Content>,
    hits: Arc<Hits>,
    pauses: Arc<Vec<Pause>>,
    query: String,
    /// The selection as it was made (anchor first).
    sel: Option<(usize, usize)>,
    /// What the filter lists, as word ranges (a pause: the word it follows).
    results: Vec<(usize, usize)>,
    current: Option<(usize, usize)>,
    /// How a delete removes: `extract` or `lift`.
    mode: &'static str,
    /// The transcript one file command works on: the clip's, or the only clip of the sequence.
    one_item: Option<ItemId>,
    /// The speakers a paragraph can be given to.
    menu_speakers: Vec<String>,
    /// The sections: the markers with a duration over the words, in the order they start.
    sections: Vec<Section>,
}

impl Shown {
    fn with_item(&self, mut v: Value) -> Value {
        if let Some(i) = self.item {
            v["item"] = json!(i.0);
        }
        v
    }
    /// The words `from..=to` as one text, or `None` when there are no such words.
    fn text_of(&self, from: usize, to: usize) -> Option<String> {
        self.content.words.get(from..=to).map(|words| words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "))
    }
    /// Whether the correction `e` is still over the paragraph it was opened on, reading what it
    /// read then.
    fn still_reads(&self, e: &Editing) -> bool {
        self.content.paragraphs.get(self.para_of(e.from)).is_some_and(|p| p.start == e.from && p.end == e.to + 1)
            && self.text_of(e.from, e.to).is_some_and(|text| text == e.original)
    }
    fn para_of(&self, i: usize) -> usize {
        let paras = &self.content.paragraphs;
        paras.partition_point(|p| p.end <= i).min(paras.len().saturating_sub(1))
    }
    /// The selection, first word first.
    fn span(&self) -> Option<(usize, usize)> {
        self.sel.map(|(a, b)| (a.min(b), a.max(b)))
    }
    fn selected(&self, i: usize) -> bool {
        self.span().is_some_and(|(a, b)| i >= a && i <= b)
    }
    /// The command that moves the shown transcript's playhead.
    fn go(&self, time: Tick) -> (String, Value) {
        let cmd = if self.item.is_some() { "source.setPlayhead" } else { "playhead.set" };
        (cmd.into(), json!({"time": time.0}))
    }
}

/// What the frame's widgets asked for; applied once the list is drawn.
#[derive(Default)]
struct Asked {
    actions: Vec<(String, Value)>,
    later: Vec<Later>,
    start_edit: Option<usize>,
    clicked_pause: Option<usize>,
    new_sel: Option<(usize, usize)>,
    commit_sel: bool,
    commit_edit: Option<Editing>,
    cancel_edit: bool,
    /// The words drawn this frame and where (in the list's scrolled space).
    drawn: Vec<(usize, Rect)>,
}

/// What the tab reads this frame, or `None` when the transcript has no words.
fn shown(app: &mut FilmcraftApp, st: &mut TranscriptUi, item: Option<ItemId>) -> Option<Shown> {
    let view = item.map_or(View::Sequence, View::Source);
    let content = app.transcript_cache.view_content(&app.session, view);
    let words = &content.words;
    let first = words.first()?.item;
    let n = words.len();
    let one_item = item.or_else(|| words.iter().all(|w| w.item == first).then_some(first));
    let query = app.ui.transcript_search.clone();
    let hits = app.transcript_cache.hits(&query, SearchOptions { whole_word: st.whole_word, match_case: st.match_case });
    let pauses = app.transcript_cache.pauses(Tick::from_seconds_f64(f64::from(st.min_pause.clamp(0.05, 30.0))));
    if st.filter == Filter::Speakers && st.speaker.as_ref().is_none_or(|s| !content.speakers.contains(s)) {
        st.speaker = content.speakers.first().cloned();
    }
    let sections = sections::sections(words, &markers_of(app, item));
    let results: Vec<(usize, usize)> = match st.filter {
        Filter::Text => hits.ranges.iter().map(|r| (r.start, r.end - 1)).collect(),
        Filter::Fillers => content.fillers.iter().map(|r| (r.start, r.end - 1)).collect(),
        Filter::Pauses => pauses.iter().map(|p| (p.after, p.after)).collect(),
        Filter::Speakers => content.paragraphs.iter().filter(|p| words[p.start].speaker == st.speaker).map(|p| (p.start, p.end - 1)).collect(),
        Filter::Sections => sections.iter().map(|x| (x.from, x.to)).collect(),
    };
    st.result = st.result.min(results.len().saturating_sub(1));
    if std::mem::take(&mut st.reveal)
        && let Some(&(i, _)) = results.get(st.result)
    {
        st.scroll_to = Some(i);
    }
    let menu_speakers: Vec<String> = match item.and_then(|i| app.session.project.transcripts.get(&i)) {
        Some(tr) => tr.speakers.iter().map(|k| k.name.clone()).collect(),
        None => content.speakers.clone(),
    };
    Some(Shown {
        item,
        view,
        hits,
        pauses,
        query,
        sel: app.ui.transcript_sel.filter(|(a, b)| *a < n && *b < n),
        current: results.get(st.result).copied(),
        results,
        mode: if st.lift { "lift" } else { "extract" },
        one_item,
        menu_speakers,
        sections,
        content,
    })
}

fn body(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, st: &mut TranscriptUi, out: &mut Asked) {
    let item = if st.source { source_media(app) } else { None };
    if !st.source && app.session.active_sequence().is_none() {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("transcript-empty-seq"));
        crate::panels::empty_state(tl!("Open a sequence to see its transcript")).show(&mut child);
        return;
    }
    if st.source && item.is_none() {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("transcript-empty-src"));
        crate::panels::empty_state(tl!("Open a clip in the Source monitor to see its transcript")).show(&mut child);
        return;
    }
    // another transcript is on show: what was selected or typed belonged to the last one. Another
    // project may reuse the same ids, so it counts too
    let showing = (app.session.document_epoch, st.source, item.map(|i| i.0).or(app.session.state.active_sequence.map(|i| i.0)));
    if st.shown != Some(showing) {
        if st.shown.is_some() {
            app.ui.transcript_sel = None;
        }
        st.editing = None;
        st.result = 0;
        st.drag_anchor = None;
        st.moving = None;
        st.shown = Some(showing);
    }
    // Transcribe without the speech model asked to download it (G19): the notice stands above the
    // transcript, in place of the invitation to transcribe while there is none.
    let mut rect = rect;
    if app.ui.speech_download.is_some() {
        use craft::ui::contract::{Pad, ShowContainer as _};
        use craft::ui::layout_components::Stack;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("transcript-speech-download"));
        Stack::new().pad(Pad::Regular).fill_width().show(&mut child, |ui, _| crate::panels::speech_model::show(app, ui));
        rect.min.y = child.cursor().min.y.min(rect.max.y);
    }
    let Some(cx) = shown(app, st, item) else {
        st.editing = None;
        if app.ui.speech_download.is_none() {
            empty_state(app, ui, rect, item, out);
        }
        return;
    };
    // the words under the text field were changed from somewhere else: what was typed belonged
    // to the words as they were
    if st.editing.as_ref().is_some_and(|e| !cx.still_reads(e)) {
        st.editing = None;
    }
    let bar = Rect::from_min_size(rect.min + vec2(10.0, 2.0), vec2(rect.width() - 20.0, 26.0));
    let mut top = toolbar(app, ui, bar, st, &cx, out);
    export_menu(ui, bar, &cx, out);
    options_menu(app, ui, bar, st, &cx, out);
    if st.filter != Filter::Text || !cx.query.trim().is_empty() {
        top = results_bar(app, ui, Rect::from_min_size(pos2(bar.min.x, top), vec2(bar.width(), 24.0)), st, &cx, out);
    }
    let list = Rect::from_min_max(pos2(rect.min.x + 6.0, top + 2.0), pos2(rect.max.x - 6.0, rect.max.y - 2.0));
    paragraphs(app, ui, list, st, &cx, out);
    finish(app, ui, st, &cx, out);
}

/// Search, the filter and the tools; returns where the row under them starts.
fn toolbar(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) -> f32 {
    let t = Tokens::of(ui);
    let sw = 170.0f32.min(bar.width() * 0.34);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(bar.min, vec2(sw, 24.0))));
    let before = app.ui.transcript_search.clone();
    let mut search = TextField::search(tl!("Search transcript"), Bind::bound(&mut app.ui.transcript_search))
        .placeholder(tl!("Search"))
        .sizing(Sizing::FillWidth)
        .automation_key("text.transcript.search");
    if let Some(key) = crate::panels::keyboard::find_key(PanelKind::Text) {
        search = search.doc_key(key);
    }
    search.show(&mut child);
    if app.ui.transcript_search != before {
        // typing searches (text typed over with as much text too): the results bar lists what was found
        st.result = 0;
        st.filter = Filter::Text;
        st.reveal = true;
    }
    let fr = Rect::from_min_size(pos2(bar.min.x + sw + 8.0, bar.min.y + 1.0), vec2(112.0f32.min((bar.width() - sw - 8.0).max(60.0)), 22.0));
    let fresp = dropdown_text(ui, fr, st.filter.label(), &t, egui::Id::unique("text-transcript-filter"));
    tag(ui, &fresp, "text.transcript.filter", "Filter", true);
    egui::Popup::menu(&fresp).show(|ui| {
        for f in Filter::ALL {
            let r = ui.selectable_label(st.filter == f, f.label());
            tag(ui, &r, &format!("text.transcript.filter.option.{}", f.id()), f.label(), true);
            if r.clicked() {
                st.filter = f;
                st.result = 0;
                st.reveal = true;
                ui.close();
            }
        }
    });
    tools(app, ui, bar, fr.max.x + 8.0, st, cx, out)
}

/// The tool buttons, from `x` on the toolbar's row, or on a row of their own when the panel is
/// narrow; returns where the row under them starts.
fn tools(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, x: f32, st: &TranscriptUi, cx: &Shown, out: &mut Asked) -> f32 {
    let span = cx.span();
    let any = span.is_some();
    let split_at = span.map(|s| s.0).filter(|a| !cx.content.paragraphs.iter().any(|p| p.start == *a));
    let joinable = span.is_some_and(|(a, b)| cx.para_of(a) != cx.para_of(b));
    let mut tools: Vec<(Icon, &str, &str, bool)> = vec![
        (Icon::Razor, "text.transcript.split", tl!("Split the paragraph at the selected word"), split_at.is_some()),
        (Icon::Link, "text.transcript.merge", tl!("Join the selected paragraphs"), joinable),
        (Icon::Pen, "text.transcript.edit", tl!("Correct text (double-click a paragraph)"), any),
    ];
    if cx.item.is_some() {
        tools.push((Icon::Insert, "text.transcript.insert", tl!("Insert the selected text into the sequence"), any));
        tools.push((Icon::Overwrite, "text.transcript.overwrite", tl!("Overwrite the sequence with the selected text"), any));
    } else {
        tools.push((Icon::Lift, "text.transcript.lift", tl!("Lift selected text"), any));
        tools.push((Icon::Extract, "text.transcript.extract", tl!("Extract selected text"), any));
        tools.push((Icon::Pause, "text.transcript.removePauses", tl!("Remove Pauses"), true));
        tools.push((Icon::Captions, "text.transcript.createCaptions", tl!("Create captions"), true));
    }
    let (mut x, mut y, mut end, mut bottom) = (x, bar.min.y, bar.max.x - 56.0, bar.max.y);
    if x + tools.len() as f32 * 28.0 > end {
        (x, y, end) = (bar.min.x, bar.max.y + 2.0, bar.max.x);
        bottom = y + 24.0;
    }
    for (icon, id, label, enabled) in tools {
        let r = Rect::from_min_size(pos2(x, y), vec2(24.0, 24.0));
        if r.max.x > end {
            break;
        }
        if tool_button(ui, r, icon, id, label, enabled) {
            if let Some(e) = &st.editing {
                out.commit_edit = Some(e.clone());
            } else {
                tool(app, id, st, cx, split_at, out);
            }
        }
        x += 28.0;
    }
    bottom + 4.0
}

/// A tool button was pressed.
fn tool(app: &mut FilmcraftApp, id: &str, st: &TranscriptUi, cx: &Shown, split_at: Option<usize>, out: &mut Asked) {
    let range = cx.span().map(|(a, b)| json!({"from": a, "to": b})).unwrap_or_default();
    match id {
        "text.transcript.split" => out.actions.push(("transcript.splitParagraph".into(), cx.with_item(json!({"at": split_at})))),
        "text.transcript.merge" => out.actions.push(("transcript.mergeParagraphs".into(), cx.with_item(range))),
        "text.transcript.edit" => out.start_edit = cx.span().map(|s| s.0),
        "text.transcript.insert" | "text.transcript.overwrite" => {
            // the keys move the selection, not the Source marks: the selected words are marked
            // first, and the edit runs only when that worked (see `run`)
            if let Some((a, b)) = cx.span() {
                out.actions.push(select_command(cx.view, a, b));
            }
            out.actions.push((id.replacen("text.transcript.", "source.", 1), json!({})));
        }
        "text.transcript.lift" | "text.transcript.extract" => {
            app.ui.transcript_sel = None;
            out.actions.push((id.replacen("text.", "", 1), range));
        }
        "text.transcript.removePauses" => {
            out.actions.push(("transcript.removePauses".into(), json!({"minSeconds": st.min_pause, "mode": cx.mode})));
        }
        _ => out.actions.push(("transcript.createCaptions".into(), json!({}))),
    }
}

/// Export, at the right of the toolbar.
fn export_menu(ui: &mut egui::Ui, bar: Rect, cx: &Shown, out: &mut Asked) {
    let t = Tokens::of(ui);
    let er = Rect::from_min_size(pos2(bar.max.x - 52.0, bar.min.y), vec2(24.0, 24.0));
    let eresp = ui.interact(er, egui::Id::unique("text-transcript-export"), Sense::click());
    if eresp.hovered() {
        ui.painter().rect_filled(er, 3.0, t.hover);
    }
    paint_icon(ui, er.shrink(5.0), Icon::Export, t.icon);
    tag(ui, &eresp, "text.transcript.exportFile", "Export transcript", true);
    egui::Popup::menu(&eresp.on_hover_text(tl!("Export transcript"))).show(|ui| {
        for (ext, label) in [("json", tl!("Export transcript (JSON)…")), ("txt", tl!("Export to text file…")), ("csv", tl!("Export to CSV file…"))] {
            let r = ui.button(label);
            tag(ui, &r, &format!("text.transcript.exportFile.{ext}"), label, true);
            if r.clicked() {
                out.later.push(Later::Export(ext, cx.item));
                ui.close();
            }
        }
    });
}

/// The "…" menu: transcribe again, files, what to show, search settings, remove all.
fn options_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) {
    let t = Tokens::of(ui);
    let mr = Rect::from_min_size(pos2(bar.max.x - 24.0, bar.min.y), vec2(24.0, 24.0));
    let mresp = ui.interact(mr, egui::Id::unique("text-transcript-menu"), Sense::click());
    if mresp.hovered() {
        ui.painter().rect_filled(mr, 3.0, t.hover);
    }
    paint_icon(ui, mr.shrink(5.0), Icon::Hamburger, t.icon);
    tag(ui, &mresp, "text.transcript.menu", "Transcript options", true);
    egui::Popup::menu(&mresp.on_hover_text(tl!("Transcript options"))).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_min_width(230.0);
        menu_transcribe(app, ui, st, cx, out);
        ui.separator();
        menu_files(ui, cx, out);
        ui.separator();
        menu_show(ui, st);
        if cx.item.is_none() {
            ui.separator();
            menu_remove_all(ui, st, cx, out);
        }
    });
}

fn menu_transcribe(app: &mut FilmcraftApp, ui: &mut egui::Ui, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) {
    let t = Tokens::of(ui);
    ui.label(egui::RichText::new(tl!("Re-transcribe")).size(11.0).color(t.text_dim));
    ui.horizontal(|ui| {
        ui.label(tl!("Language"));
        ui.add(egui::TextEdit::singleline(&mut st.language).hint_text(tl!("from Settings")).desired_width(90.0));
    });
    ui.checkbox(&mut st.separate_speakers, tl!("Separate speakers"));
    let label = if cx.item.is_some() { tl!("Re-transcribe clip") } else { tl!("Re-transcribe sequence") };
    let available = speech_available(app);
    let r = ui.add_enabled(available, egui::Button::new(label));
    tag(ui, &r, "text.transcript.menu.transcribe", label, available);
    if r.clicked() {
        let mut p = json!({"diarize": st.separate_speakers});
        if let Some(i) = cx.item {
            p["items"] = json!([i.0]);
        }
        if !st.language.trim().is_empty() {
            p["language"] = json!(st.language.trim());
        }
        out.actions.push(("transcript.generate".into(), p));
        ui.close();
    }
}

fn menu_files(ui: &mut egui::Ui, cx: &Shown, out: &mut Asked) {
    for (id, label, make) in [
        ("text.transcript.menu.import", tl!("Import transcript…"), Later::Import as fn(ItemId) -> Later),
        ("text.transcript.menu.merge", tl!("Merge with corrected transcript (txt)…"), Later::Merge as fn(ItemId) -> Later),
    ] {
        let enabled = cx.one_item.is_some();
        let r =
            ui.add_enabled(enabled, egui::Button::new(label)).on_disabled_hover_text(tl!("Open the clip in the Source monitor and use the source transcript"));
        tag(ui, &r, id, label, enabled);
        if let (true, Some(i)) = (r.clicked(), cx.one_item) {
            out.later.push(make(i));
            ui.close();
        }
    }
}

fn menu_show(ui: &mut egui::Ui, st: &mut TranscriptUi) {
    let t = Tokens::of(ui);
    ui.label(egui::RichText::new(tl!("Show")).size(11.0).color(t.text_dim));
    for (id, label, value) in [
        ("pauses", tl!("Pauses"), &mut st.show_pauses),
        ("fillers", tl!("Filler words"), &mut st.show_fillers),
        ("lowConfidence", tl!("Low-confidence words"), &mut st.show_low_confidence),
        ("markers", tl!("Markers"), &mut st.show_markers),
        ("autoScroll", tl!("Follow the playhead"), &mut st.auto_scroll),
    ] {
        let r = ui.checkbox(value, label);
        tag(ui, &r, &format!("text.transcript.menu.{id}"), label, true);
    }
    ui.horizontal(|ui| {
        ui.label(tl!("Minimum pause"));
        ui.add(egui::DragValue::new(&mut st.min_pause).range(0.1..=10.0).speed(0.05).suffix(" s"));
    });
    ui.separator();
    ui.label(egui::RichText::new(tl!("Search")).size(11.0).color(t.text_dim));
    ui.checkbox(&mut st.whole_word, tl!("Whole words only"));
    ui.checkbox(&mut st.match_case, tl!("Match capitals"));
}

fn menu_remove_all(ui: &mut egui::Ui, st: &TranscriptUi, cx: &Shown, out: &mut Asked) {
    for (id, label, cmd, p) in [
        ("removePauses", tl!("Remove all pauses"), "transcript.removePauses", json!({"minSeconds": st.min_pause, "mode": cx.mode})),
        ("removeFillers", tl!("Remove all filler words"), "transcript.removeFillers", json!({"mode": cx.mode})),
    ] {
        let r = ui.button(label);
        tag(ui, &r, &format!("text.transcript.menu.{id}"), label, true);
        if r.clicked() {
            out.actions.push((cmd.into(), p));
            ui.close();
        }
    }
}

/// The buttons of the results bar, laid out from the left; one that would run into the result
/// count is left out.
struct Row {
    rb: Rect,
    x: f32,
}

impl Row {
    fn next(&mut self, w: f32) -> Option<Rect> {
        let r = Rect::from_min_size(pos2(self.x, self.rb.min.y), vec2(w, 22.0));
        self.x += w + 6.0;
        (r.max.x <= self.rb.max.x - 110.0).then_some(r)
    }
}

/// What the filter found and what to do with it; returns where the row under it starts.
fn results_bar(app: &mut FilmcraftApp, ui: &mut egui::Ui, rb: Rect, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) -> f32 {
    let mut row = Row { rb, x: rb.min.x };
    match st.filter {
        Filter::Text => {
            if let Some(r) = row.next(70.0)
                && text_button(ui, r, "text.transcript.replaceToggle", tl!("Replace"), true, st.replace_open)
            {
                st.replace_open = !st.replace_open;
            }
        }
        Filter::Speakers => speaker_filter(ui, rb, st, cx),
        _ => {}
    }
    if !matches!(st.filter, Filter::Speakers | Filter::Sections) && cx.item.is_none() {
        delete_buttons(app, ui, &mut row, st, cx, out);
    }
    result_steps(ui, rb, st, cx, out);
    let mut top = rb.max.y + 4.0;
    if st.filter == Filter::Text && st.replace_open {
        replace_row(ui, Rect::from_min_size(pos2(rb.min.x, top), vec2(rb.width(), 24.0)), st, cx, out);
        top += 28.0;
    }
    top
}

/// The Speakers filter's choice of speaker.
fn speaker_filter(ui: &mut egui::Ui, rb: Rect, st: &mut TranscriptUi, cx: &Shown) {
    let t = Tokens::of(ui);
    let r = Rect::from_min_size(rb.min, vec2(150.0f32.min(rb.width() - 120.0), 22.0));
    let name = st.speaker.clone().unwrap_or_else(|| tl!("Select a speaker").to_string());
    let resp = dropdown_text(ui, r, &name, &t, egui::Id::unique("text-transcript-speaker-filter"));
    tag(ui, &resp, "text.transcript.speakerFilter", "Speaker", true);
    egui::Popup::menu(&resp).show(|ui| {
        for s in &cx.content.speakers {
            let r = ui.selectable_label(st.speaker.as_ref() == Some(s), s);
            tag(ui, &r, &format!("text.transcript.speakerFilter.option.{s}"), s, true);
            if r.clicked() {
                st.speaker = Some(s.clone());
                st.result = 0;
                ui.close();
            }
        }
    });
}

/// Delete the current result, delete them all, and whether a delete extracts or lifts.
fn delete_buttons(app: &mut FilmcraftApp, ui: &mut egui::Ui, row: &mut Row, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) {
    let has = cx.current.is_some();
    if let Some(r) = row.next(62.0)
        && text_button(ui, r, "text.transcript.delete", tl!("Delete"), has, false)
        && let Some((a, b)) = cx.current
    {
        out.actions.push(match st.filter {
            Filter::Pauses => ("transcript.removePauses".into(), json!({"minSeconds": st.min_pause, "after": [a], "mode": cx.mode})),
            Filter::Fillers => ("transcript.removeFillers".into(), json!({"at": [a], "mode": cx.mode})),
            _ => (format!("transcript.{}", cx.mode), json!({"from": a, "to": b})),
        });
        app.ui.transcript_sel = None;
        st.reveal = true;
    }
    if let Some(r) = row.next(78.0)
        && text_button(ui, r, "text.transcript.deleteAll", tl!("Delete all"), has, false)
    {
        out.actions.push(match st.filter {
            Filter::Pauses => ("transcript.removePauses".into(), json!({"minSeconds": st.min_pause, "mode": cx.mode})),
            Filter::Text => {
                ("transcript.removeMatches".into(), json!({"query": cx.query, "wholeWord": st.whole_word, "matchCase": st.match_case, "mode": cx.mode}))
            }
            _ => ("transcript.removeFillers".into(), json!({"mode": cx.mode})),
        });
        app.ui.transcript_sel = None;
        st.reveal = true;
    }
    if let Some(r) = row.next(64.0)
        && text_button(ui, r, "text.transcript.deleteMode", if st.lift { tl!("Lift") } else { tl!("Extract") }, true, false)
    {
        st.lift = !st.lift;
    }
}

/// The result count and the arrows, at the right of the results bar.
fn result_steps(ui: &mut egui::Ui, rb: Rect, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) {
    let t = Tokens::of(ui);
    let count = match (cx.results.is_empty(), st.filter) {
        (true, Filter::Sections) => tl!("No sections").to_string(),
        (true, _) => tl!("No results").to_string(),
        (false, Filter::Sections) => tlf!("Section {i} of {n}", i = st.result + 1, n = cx.results.len()),
        (false, _) => tlf!("{i}/{n} results", i = st.result + 1, n = cx.results.len()),
    };
    ui.painter().text(pos2(rb.max.x - 56.0, rb.center().y), Align2::RIGHT_CENTER, &count, Tokens::ui(11.5), t.text_dim);
    tag_rect(ui, Rect::from_min_max(pos2(rb.max.x - 150.0, rb.min.y), pos2(rb.max.x - 56.0, rb.max.y)), "text.transcript.results", &count);
    for (dx, icon, id, label, step) in [
        (
            -50.0,
            Icon::StepBack,
            "text.transcript.prevResult",
            if st.filter == Filter::Sections { tl!("Previous section") } else { tl!("Previous result") },
            -1i64,
        ),
        (-24.0, Icon::StepFwd, "text.transcript.nextResult", if st.filter == Filter::Sections { tl!("Next section") } else { tl!("Next result") }, 1i64),
    ] {
        let r = Rect::from_min_size(pos2(rb.max.x + dx, rb.min.y - 1.0), vec2(24.0, 24.0));
        if !tool_button(ui, r, icon, id, label, !cx.results.is_empty()) {
            continue;
        }
        st.result = (st.result as i64 + step).rem_euclid(cx.results.len() as i64) as usize;
        // the result comes into view and the playhead goes to it
        if let Some(&(i, _)) = cx.results.get(st.result) {
            st.scroll_to = Some(i);
            let w = &cx.content.words[i];
            out.actions.push(cx.go(if st.filter == Filter::Pauses { w.end } else { w.start }));
            // a section is a piece of the cut: its words are selected, ready to move or delete
            if let Some(x) = cx.sections.get(st.result).filter(|_| st.filter == Filter::Sections) {
                select_section(cx, x, out);
            }
        }
    }
}

/// "Replace with", Replace all and Replace, under the results bar.
fn replace_row(ui: &mut egui::Ui, rr: Rect, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) {
    let t = Tokens::of(ui);
    let has = cx.current.is_some();
    ui.painter().text(pos2(rr.min.x, rr.center().y), Align2::LEFT_CENTER, tl!("Replace with:"), Tokens::ui(11.5), t.text_dim);
    let field = Rect::from_min_max(pos2(rr.min.x + 84.0, rr.min.y + 1.0), pos2((rr.max.x - 180.0).max(rr.min.x + 120.0), rr.max.y - 1.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field));
    let resp = child.add(egui::TextEdit::singleline(&mut st.replace_with).desired_width(field.width()).font(Tokens::ui(12.0)));
    tag(&child, &resp, "text.transcript.replaceWith", "Replace with", true);
    let params = |extra: Value| {
        let mut p = cx.with_item(json!({"query": cx.query, "with": st.replace_with, "wholeWord": st.whole_word, "matchCase": st.match_case}));
        if let (Some(p), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            p.extend(e.clone());
        }
        p
    };
    let all = Rect::from_min_size(pos2(rr.max.x - 170.0, rr.min.y + 1.0), vec2(88.0, 22.0));
    if text_button(ui, all, "text.transcript.replaceAll", tl!("Replace all"), has, false) {
        out.actions.push(("transcript.replace".into(), params(json!({"all": true}))));
    }
    let one = Rect::from_min_size(pos2(rr.max.x - 76.0, rr.min.y + 1.0), vec2(76.0, 22.0));
    if text_button(ui, one, "text.transcript.replace", tl!("Replace"), has, false) {
        out.actions.push(("transcript.replace".into(), params(json!({"index": st.result}))));
    }
}

/// How the paragraph list is laid out and what it follows this frame.
struct Lay {
    /// The list's width, and where the words begin: after the speaker column, or (narrow, the
    /// speaker over the words) after a gutter for the selection's grip.
    full: f32,
    column: f32,
    wide: bool,
    size: f32,
    /// How the paragraphs' timecodes are written.
    rate: FrameRate,
    drop_frame: bool,
    /// The word at the playhead, and whether the list scrolls to it.
    current: Option<usize>,
    follow: bool,
    scroll_to: Option<usize>,
    /// Whether a pause is shown after word `i`.
    pause_after: Vec<bool>,
    /// The markers drawn in the text, in word order, and whose they are.
    marks: Vec<Mark>,
    owner: Option<Owner>,
    /// The section (an index into `marks`) whose tint is behind word `i`.
    tint: Vec<Option<usize>>,
    /// The sections' closing marks: the word each follows, and the section, in word order.
    ends: Vec<(usize, usize)>,
    dragging: bool,
    pointer: Option<egui::Pos2>,
}

impl Lay {
    /// A paragraph's "start - end" timecodes.
    fn times(&self, from: Tick, to: Tick) -> String {
        let tc = |x: Tick| format_time(x, self.rate, self.drop_frame, TimeDisplay::Timecode, 48_000);
        format!("{} - {}", tc(from), tc(to))
    }
    fn timecode(&self, x: Tick) -> String {
        format_time(x, self.rate, self.drop_frame, TimeDisplay::Timecode, 48_000)
    }
    /// The markers drawn before word `i` (`i` the word count: after the last word).
    fn marks_at(&self, i: usize) -> std::ops::Range<usize> {
        self.marks.partition_point(|m| m.word < i)..self.marks.partition_point(|m| m.word <= i)
    }
    /// The sections whose closing mark follows word `i`.
    fn ends_at(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let from = self.ends.partition_point(|e| e.0 < i);
        self.ends[from..].iter().take_while(move |e| e.0 == i).map(|e| e.1)
    }
    /// The word the list scrolls to this frame.
    fn target(&self) -> Option<usize> {
        self.scroll_to.or(self.current.filter(|_| self.follow))
    }
}

/// A marker in the text: drawn before word `word`, the word it sits on or the next one spoken
/// (the word count: after the last word). A section's (`span`: its words) is drawn before its
/// first word, as its name on its tint.
struct Mark {
    word: usize,
    color: Color32,
    marker: Marker,
    span: Option<(usize, usize)>,
    fill: Color32,
}

/// The markers of the sequence, or of the clip (`item`) in the source view.
fn markers_of(app: &FilmcraftApp, item: Option<ItemId>) -> Vec<Marker> {
    match item {
        Some(i) => filmcraft_engine::clip_ops::source_view(&app.session, i).map(|v| v.markers).unwrap_or_default(),
        None => app.session.active_sequence().map(|q| q.markers.clone()).unwrap_or_default(),
    }
}

/// The markers of what is shown, sections included.
fn marks(app: &FilmcraftApp, cx: &Shown, t: &Tokens) -> Vec<Mark> {
    let words = &cx.content.words;
    let mut out: Vec<Mark> = markers_of(app, cx.item)
        .into_iter()
        .map(|m| {
            let c = m.custom_color.map_or_else(|| app.session.prefs.labels.rgb(m.color), |c| c.0);
            let color = Color32::from_rgb(c[0], c[1], c[2]);
            let span = cx.sections.iter().find(|x| x.marker.id == m.id).map(|x| (x.from, x.to));
            let word = span.map_or_else(|| words.partition_point(|w| w.end <= m.start), |s| s.0);
            Mark { word, color, fill: section_fill(t, color), marker: m, span }
        })
        .collect();
    out.sort_by_key(|m| (m.word, m.marker.start));
    out
}

/// Select a section's words, as one piece (In and Out on them).
fn select_section(cx: &Shown, x: &Section, out: &mut Asked) {
    out.new_sel = Some((x.from, x.to));
    out.actions.push(("transcript.selectSection".into(), cx.with_item(json!({"marker": x.marker.id.0}))));
}

/// How far past the list's edges a paragraph is still drawn.
const DRAW_MARGIN: f32 = 240.0;

fn lay(app: &FilmcraftApp, ui: &egui::Ui, list: Rect, st: &mut TranscriptUi, cx: &Shown) -> Lay {
    let words = &cx.content.words;
    let (ph, rate, df) = match cx.item.and_then(|i| filmcraft_engine::clip_ops::source_view(&app.session, i)) {
        Some(v) => (app.session.state.source_playhead, v.rate, false),
        None => (app.session.playhead(), app.session.sequence_rate(), app.session.active_sequence().is_some_and(|q| q.settings.drop_frame)),
    };
    let current = word_at(words, ph);
    let follow = st.auto_scroll && current != st.last_current && st.editing.is_none() && st.drag_anchor.is_none() && st.moving.is_none();
    st.last_current = current;
    let mut pause_after = vec![false; words.len()];
    if st.show_pauses || st.filter == Filter::Pauses {
        for p in cx.pauses.iter() {
            pause_after[p.after] = true;
        }
    }
    let wide = list.width() >= 430.0;
    let marks = if st.show_markers { marks(app, cx, &Tokens::of(ui)) } else { Vec::new() };
    let mut tint = vec![None; words.len()];
    let mut ends = Vec::new();
    for (k, m) in marks.iter().enumerate() {
        if let Some((a, b)) = m.span {
            // where sections overlap, the one that starts later is on top
            tint[a..=b].fill(Some(k));
            ends.push((b, k));
        }
    }
    ends.sort_unstable();
    Lay {
        full: list.width() - 16.0,
        column: if wide { 118.0 } else { 12.0 },
        wide,
        size: st.text_size.clamp(9.0, 28.0),
        rate,
        drop_frame: df,
        current,
        follow,
        scroll_to: st.scroll_to.take(),
        pause_after,
        marks,
        owner: match cx.item {
            Some(i) => Some(Owner::Source(i.0)),
            None => app.session.state.active_sequence.map(|q| Owner::Sequence(q.0)),
        },
        tint,
        ends,
        dragging: st.drag_anchor.is_some() && ui.input(|i| i.pointer.primary_down()),
        pointer: ui.input(|i| i.pointer.latest_pos()),
    }
}

/// The paragraphs: speaker, timecodes, words.
fn paragraphs(app: &mut FilmcraftApp, ui: &mut egui::Ui, list: Rect, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) {
    ui.painter().rect_filled(list, 3.0, Tokens::of(ui).app_bg);
    let lay = lay(app, ui, list, st, cx);
    let marks = st.show_pauses || st.filter == Filter::Pauses;
    st.sizes.keep_for(SizesFor {
        content: cx.content.clone(),
        pauses: marks.then(|| cx.pauses.clone()),
        marks: lay.marks.iter().map(|m| (m.word, m.span.map(|s| s.1))).collect(),
        metrics: [lay.full, lay.size, ui.ctx().pixels_per_point()],
        wide: lay.wide,
    });
    let target = lay.target();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list.shrink(6.0)).id_salt("transcript-list"));
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("transcript-scroll")
        .scroll_source(egui::scroll_area::ScrollSource { drag: egui::scroll_area::DragScroll::Never, ..egui::scroll_area::ScrollSource::ALL })
        .show(&mut child, |ui| {
            ui.set_width(lay.full);
            let view = ui.clip_rect().expand(DRAW_MARGIN);
            for (pi, pr) in cx.content.paragraphs.iter().enumerate() {
                if st.filter == Filter::Speakers && cx.content.words[pr.start].speaker != st.speaker {
                    continue;
                }
                // the paragraph being corrected keeps its text field, and the one the list
                // scrolls to is drawn so its word can ask for the scroll
                let editing = st.editing.as_ref().is_some_and(|e| e.from == pr.start);
                let wanted = editing || target.is_some_and(|i| pr.contains(&i));
                let top = ui.cursor().min.y;
                match st.sizes.drawn[pi].filter(|size| !wanted && (top + size.y < view.min.y || top > view.max.y)) {
                    Some(size) => {
                        ui.allocate_space(size);
                    }
                    None => {
                        let size = paragraph(app, ui, st, cx, &lay, out, pi);
                        if !editing {
                            st.sizes.drawn[pi] = Some(size);
                        }
                    }
                }
                ui.add_space(10.0);
            }
            if cx.item.is_none() && st.editing.is_none() {
                mover(ui, st, cx, &lay, out);
            }
        });
}

/// How far into the list's edge a dragged bite scrolls it.
const EDGE_SCROLL: f32 = 28.0;

/// The grip beside the selected words, and where they go while it is dragged: a blue line at
/// the gap between words nearest the pointer (every gap is a cut point), and on release the move
/// (`transcript.move`: one undo step). A drop on the words themselves or next to them leaves them
/// where they are. The keyboard does the same with Cut and Paste.
fn mover(ui: &mut egui::Ui, st: &mut TranscriptUi, cx: &Shown, lay: &Lay, out: &mut Asked) {
    let t = Tokens::of(ui);
    let Some((a, b)) = st.moving.or(cx.span()) else { return };
    let mine: Vec<Rect> = out.drawn.iter().filter(|(i, _)| (a..=b).contains(i)).map(|(_, r)| *r).collect();
    let (Some(first), Some(last)) = (mine.first(), mine.last()) else {
        st.moving = None;
        return;
    };
    // the grip: a bar in the gutter left of the words, as tall as the lines they are on
    let words_left = out.drawn.iter().map(|(_, r)| r.min.x).fold(f32::INFINITY, f32::min);
    let grip = Rect::from_min_max(pos2(words_left - 8.0, first.min.y), pos2(words_left - 2.0, last.max.y));
    let resp = ui.interact(grip.expand2(vec2(3.0, 0.0)), egui::Id::unique("text-transcript-move"), Sense::drag());
    let active = resp.hovered() || resp.dragged();
    ui.painter().rect_filled(grip, 2.0, if active { t.accent_hover } else { t.accent });
    for k in 0..((grip.height() / 6.0) as usize).clamp(1, 6) {
        let y = grip.min.y + 4.0 + k as f32 * 5.0;
        if y + 1.0 < grip.max.y {
            ui.painter().line_segment([pos2(grip.min.x + 1.5, y), pos2(grip.max.x - 1.5, y)], Stroke::new(1.0, t.app_bg));
        }
    }
    tag(ui, &resp, "text.transcript.move", tl!("Drag to move the selected words"), true);
    ui.ctx().accesskit_node_builder(resp.id, |node| set_bounds(node, grip));
    let resp = resp.on_hover_cursor(egui::CursorIcon::Grab).on_hover_text(tl!("Drag to move the selected words"));
    if resp.drag_started() {
        st.moving = Some((a, b));
    }
    let Some((a, b)) = st.moving else { return };
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    let gap = lay.pointer.and_then(|p| drop_gap(&out.drawn, p, cx.content.words.len()));
    let at = gap.map(|(at, _, _)| at).filter(|at| !(a..=b + 1).contains(at));
    if let (Some(at), Some((_, x, y))) = (at, gap) {
        // the cut point: a thin blue line between the words
        let line = Rect::from_min_max(pos2(x - 1.0, y.min), pos2(x + 1.0, y.max));
        ui.painter().rect_filled(line, 1.0, t.hot_text);
        tag_rect(ui, line, &format!("text.transcript.drop.{at}"), tl!("Drop here"));
    }
    // near the list's top or bottom edge the list scrolls on
    if let Some(p) = lay.pointer {
        let clip = ui.clip_rect();
        if p.y < clip.min.y + EDGE_SCROLL {
            ui.scroll_with_delta(vec2(0.0, 8.0));
        } else if p.y > clip.max.y - EDGE_SCROLL {
            ui.scroll_with_delta(vec2(0.0, -8.0));
        }
    }
    if !resp.dragged() || resp.drag_stopped() {
        st.moving = None;
        if let Some(at) = at.filter(|_| resp.drag_stopped()) {
            let n = b - a;
            out.actions.push(("transcript.move".into(), json!({"from": a, "to": b, "at": at})));
            out.new_sel = Some(if at > b { (at - n - 1, at - 1) } else { (at, at + n) });
        }
    }
}

/// The gap between words nearest `p`: the word it goes before (`n`, the word count: after the
/// last), and where its line is drawn (x, and the line's top and bottom).
fn drop_gap(drawn: &[(usize, Rect)], p: egui::Pos2, n: usize) -> Option<(usize, f32, egui::Rangef)> {
    // the word nearest the pointer, on its line first
    let dist = |r: &Rect| {
        let dy = if p.y < r.min.y { r.min.y - p.y } else { (p.y - r.max.y).max(0.0) };
        let dx = if p.x < r.min.x { r.min.x - p.x } else { (p.x - r.max.x).max(0.0) };
        dy * 4.0 + dx
    };
    let &(i, r) = drawn.iter().min_by(|x, y| dist(&x.1).total_cmp(&dist(&y.1)))?;
    Some(if p.x < r.center().x { (i, r.min.x - 2.0, r.y_range()) } else { ((i + 1).min(n), r.max.x + 2.0, r.y_range()) })
}

/// Draw paragraph `pi`; returns the room it took.
fn paragraph(app: &mut FilmcraftApp, ui: &mut egui::Ui, st: &mut TranscriptUi, cx: &Shown, lay: &Lay, out: &mut Asked, pi: usize) -> egui::Vec2 {
    let t = Tokens::of(ui);
    let pr = cx.content.paragraphs[pi].clone();
    let words = &cx.content.words;
    let times = lay.times(words[pr.start].start, words[pr.end - 1].end);
    ui.horizontal_top(|ui| {
        if lay.wide {
            ui.allocate_ui_with_layout(vec2(lay.column - 8.0, 18.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(lay.column - 8.0);
                speaker_label(ui, st, cx, out, pi);
            });
        } else {
            ui.add_space((lay.column - ui.spacing().item_spacing.x).max(0.0));
        }
        ui.vertical(|ui| {
            ui.set_width(lay.full - lay.column);
            let hr = ui
                .horizontal(|ui| {
                    if !lay.wide {
                        speaker_label(ui, st, cx, out, pi);
                    }
                    ui.label(egui::RichText::new(&times).size(11.0).color(quiet_text(&t, t.app_bg)))
                })
                .inner;
            tag(ui, &hr, &format!("text.transcript.paragraph.{pi}.heading"), "Paragraph", true);
            if let Some(e) = st.editing.as_mut().filter(|e| e.from == pr.start) {
                editor(ui, e, lay, out);
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 3.0);
                for i in pr.clone() {
                    for k in lay.marks_at(i) {
                        marker_mark(app, ui, cx, lay, out, k);
                    }
                    word(app, ui, st, cx, lay, out, i);
                    for k in lay.ends_at(i) {
                        section_end(ui, lay, k);
                    }
                    if lay.pause_after[i] {
                        pause_mark(ui, st, cx, lay, out, i);
                    }
                }
                // markers after the last word spoken
                if pr.end == words.len() {
                    for k in lay.marks_at(words.len()) {
                        marker_mark(app, ui, cx, lay, out, k);
                    }
                }
            });
        });
    })
    .response
    .rect
    .size()
}

/// A paragraph's speaker: a menu that gives the paragraph to another speaker, adds a name,
/// renames the speaker everywhere or removes it.
fn speaker_label(ui: &mut egui::Ui, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked, pi: usize) {
    let t = Tokens::of(ui);
    let name = cx.content.words[cx.content.paragraphs[pi].start].speaker.clone();
    let label = name.as_deref().unwrap_or(tl!("Speaker"));
    let resp = ui.add(egui::Label::new(egui::RichText::new(label).size(11.5).color(t.text_dim).strong()).truncate().sense(Sense::click()));
    tag(ui, &resp, &format!("text.transcript.speaker.{pi}"), label, true);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        ui.set_min_width(170.0);
        speaker_menu(ui, st, cx, out, pi);
    });
}

fn speaker_menu(ui: &mut egui::Ui, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked, pi: usize) {
    let pr = &cx.content.paragraphs[pi];
    let name = cx.content.words[pr.start].speaker.clone();
    let give = |speaker: &str| ("transcript.setSpeaker".to_string(), cx.with_item(json!({"from": pr.start, "to": pr.end - 1, "speaker": speaker})));
    for s in &cx.menu_speakers {
        let r = ui.selectable_label(name.as_ref() == Some(s), s);
        tag(ui, &r, &format!("text.transcript.speaker.option.{s}"), s, true);
        if r.clicked() {
            out.actions.push(give(s));
            ui.close();
        }
    }
    ui.separator();
    let r = ui.add(egui::TextEdit::singleline(&mut st.name_draft).hint_text(tl!("Speaker name")).desired_width(150.0));
    tag(ui, &r, "text.transcript.speaker.name", "Speaker name", true);
    let typed = st.name_draft.trim().to_string();
    ui.horizontal(|ui| {
        let can_rename = !typed.is_empty() && name.is_some();
        let r = ui.add_enabled(can_rename, egui::Button::new(tl!("Rename")));
        tag(ui, &r, "text.transcript.speaker.rename", "Rename", can_rename);
        if let (true, Some(old)) = (r.clicked(), &name) {
            out.actions.push(("transcript.renameSpeaker".into(), cx.with_item(json!({"speaker": old, "name": typed}))));
            st.name_draft.clear();
            ui.close();
        }
        let can_add = !typed.is_empty();
        let r = ui.add_enabled(can_add, egui::Button::new(tl!("Add")));
        tag(ui, &r, "text.transcript.speaker.add", "Add", can_add);
        if r.clicked() {
            out.actions.push(give(&typed));
            st.name_draft.clear();
            ui.close();
        }
    });
    if let Some(old) = &name {
        let r = ui.button(tl!("Remove speaker"));
        tag(ui, &r, "text.transcript.speaker.remove", "Remove speaker", true);
        if r.clicked() {
            out.actions.push(("transcript.removeSpeaker".into(), cx.with_item(json!({"speaker": old}))));
            ui.close();
        }
    }
}

/// The paragraph being corrected, as a text field: Enter applies, Shift+Enter is a new line,
/// Escape leaves the text as it was, and clicking away applies.
fn editor(ui: &mut egui::Ui, e: &mut Editing, lay: &Lay, out: &mut Asked) {
    let resp = ui.add(
        egui::TextEdit::multiline(&mut e.text)
            .id(egui::Id::unique("text-transcript-editor"))
            .desired_width(lay.full - lay.column - 8.0)
            .desired_rows(1)
            .font(egui::FontId::proportional(lay.size))
            .return_key(Some(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter))),
    );
    tag(ui, &resp, "text.transcript.editor", "Correct text", true);
    // the words it was opened on are selected once the field has the keyboard (egui collapses a
    // selection to a caret in a field that does not have it yet)
    if resp.has_focus()
        && let Some((a, b)) = e.select.take()
    {
        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), resp.id).unwrap_or_default();
        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(a), egui::text::CCursor::new(b))));
        state.store(ui.ctx(), resp.id);
        ui.ctx().request_repaint();
    }
    if e.focus {
        resp.request_focus();
        e.focus = false;
    } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        out.cancel_edit = true;
    } else if resp.lost_focus() || (resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift)) {
        out.commit_edit = Some(e.clone());
    }
}

/// The colour behind a word the filter lists: the current result, or another one.
fn result_fill(t: &Tokens, filter: Filter, cx: &Shown, i: usize) -> Option<Color32> {
    let listed = match filter {
        Filter::Text => cx.hits.flags.get(i).copied().unwrap_or(false),
        Filter::Fillers => cx.content.filler[i],
        Filter::Pauses | Filter::Speakers => return None,
        // a section has its own tint: only the current one is marked
        Filter::Sections => false,
    };
    if cx.current.is_some_and(|(a, b)| i >= a && i <= b) { Some(hit_fill(t, true)) } else { listed.then(|| hit_fill(t, false)) }
}

fn word(app: &mut FilmcraftApp, ui: &mut egui::Ui, st: &mut TranscriptUi, cx: &Shown, lay: &Lay, out: &mut Asked, i: usize) {
    let t = Tokens::of(ui);
    let w = &cx.content.words[i];
    let filler = st.show_fillers && cx.content.filler[i];
    let section = lay.tint.get(i).copied().flatten();
    let tint = section.map(|k| lay.marks[k].fill);
    let fill = if cx.selected(i) { Some(t.row_selected) } else { result_fill(&t, st.filter, cx, i).or(tint) };
    // on the current result's tint every word is in the plain text colour: the dimmer colours
    // of a filler word and of the word at the playhead do not read against it. On a section's
    // tint too: a filler word keeps its italics, and the word at the playhead is underlined.
    let on_tint = tint.is_some() && fill == tint;
    let color = if fill == Some(hit_fill(&t, true)) || on_tint {
        t.text
    } else if Some(i) == lay.current {
        t.hot_text
    } else if filler {
        t.text_dim
    } else {
        t.text
    };
    let mut text = egui::RichText::new(&w.text).size(lay.size).color(color);
    if filler {
        text = text.italics();
    }
    if (st.show_low_confidence && w.confidence < LOW_CONFIDENCE) || (on_tint && Some(i) == lay.current) {
        text = text.underline();
    }
    if let Some(fill) = fill {
        text = text.background_color(fill);
    }
    // the tab draws its own selection; the label does not also select its text. A word is never
    // broken over two lines: one that does not fit starts the next line whole, so its rectangle
    // (what a click, a drag and the element list test) covers that word and no other
    let resp = ui.add(egui::Label::new(text).selectable(false).wrap_mode(egui::TextWrapMode::Extend).sense(Sense::click_and_drag()));
    tag(ui, &resp, &format!("text.transcript.word.{i}"), &w.text, true);
    // assistive technology reads each word as an option of the list, with whether it is selected
    let selected = cx.selected(i);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, &w.text));
    ui.ctx().accesskit_node_builder(resp.id, |node| {
        node.set_role(egui::accesskit::Role::ListBoxOption);
        node.set_selected(selected);
    });
    out.drawn.push((i, resp.rect));
    if Some(i) == lay.scroll_to || (lay.follow && Some(i) == lay.current && lay.scroll_to.is_none()) {
        resp.scroll_to_me(Some(egui::Align::Center));
    }
    if resp.double_clicked() {
        app.ui.focused = PanelKind::Text;
        out.start_edit = Some(i);
    } else if resp.clicked()
        && ui.input(|inp| inp.modifiers.alt)
        && let Some(x) = section.and_then(|k| cx.sections.iter().find(|x| x.marker.id == lay.marks[k].marker.id))
    {
        app.ui.focused = PanelKind::Text;
        // Option+click on a section's words selects the whole section
        select_section(cx, x, out);
    } else if resp.clicked() {
        app.ui.focused = PanelKind::Text;
        let shift = ui.input(|inp| inp.modifiers.shift);
        out.new_sel = Some(match (shift, cx.sel) {
            (true, Some((a, _))) => (a, i),
            _ => (i, i),
        });
        out.commit_sel = true;
    } else if resp.drag_started() {
        app.ui.focused = PanelKind::Text;
        st.drag_anchor = Some(i);
        out.new_sel = Some((i, i));
    } else if let (true, Some(a), Some(p)) = (lay.dragging, st.drag_anchor, lay.pointer)
        && resp.rect.expand2(vec2(2.0, 1.5)).contains(p)
    {
        out.new_sel = Some((a, i));
    }
    show_context_menu(ui, &resp, |ui| word_menu(app, ui, cx, lay, out, i));
}

/// One entry of the word's right-click menu; true when it was chosen.
fn menu_entry(ui: &mut egui::Ui, id: &str, label: &str) -> bool {
    let r = ui.button(label);
    tag(ui, &r, &format!("text.transcript.context.{id}"), label, true);
    if r.clicked() {
        ui.close();
    }
    r.clicked()
}

/// The word's right-click menu. It acts on the selection when the word is in it, else on the word.
fn word_menu(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &Shown, lay: &Lay, out: &mut Asked, i: usize) {
    let (a, b) = cx.span().filter(|_| cx.selected(i)).unwrap_or((i, i));
    let words = &cx.content.words;
    if menu_entry(ui, "edit", tl!("Correct text")) {
        out.start_edit = Some(i);
    }
    if i != cx.content.paragraphs[cx.para_of(i)].start && menu_entry(ui, "split", tl!("Split paragraph here")) {
        out.actions.push(("transcript.splitParagraph".into(), cx.with_item(json!({"at": i}))));
    }
    if cx.para_of(a) != cx.para_of(b) && menu_entry(ui, "merge", tl!("Join paragraphs")) {
        out.actions.push(("transcript.mergeParagraphs".into(), cx.with_item(json!({"from": a, "to": b}))));
    }
    ui.separator();
    if cx.item.is_some() {
        for (id, label, cmd) in [("insert", tl!("Insert"), "source.insert"), ("overwrite", tl!("Overwrite"), "source.overwrite")] {
            if menu_entry(ui, id, label) {
                out.actions.push(select_command(cx.view, a, b));
                out.actions.push((cmd.into(), json!({})));
            }
        }
        if a == b && menu_entry(ui, "marker", tl!("Add marker")) {
            out.actions.push(cx.go(words[a].start));
            out.actions.push(("markers.add".into(), json!({"target": "source"})));
        }
        section_entries(ui, cx, lay, out, i, (a, b));
        return;
    }
    // Cut and Copy are the Text panel's own, on these words: the clips go on the clipboard for
    // Paste (Cut is Extract by another name) and their text on the system clipboard
    for (id, label) in [("cut", tl!("Cut")), ("copy", tl!("Copy"))] {
        if menu_entry(ui, id, label) {
            out.new_sel = Some((a, b));
            app.ui.transcript_sel = Some((a, b));
            out.actions.push((format!("textPanel.{id}"), json!({})));
        }
    }
    // Paste puts the clipboard before this word, or before the selection when the word is in it
    for (id, label, cmd) in [("extract", tl!("Extract"), "transcript.extract"), ("lift", tl!("Lift"), "transcript.lift")] {
        if menu_entry(ui, id, label) {
            out.actions.push((cmd.into(), json!({"from": a, "to": b})));
            out.new_sel = None;
            app.ui.transcript_sel = None;
        }
    }
    if !app.session.state.clipboard.is_empty() && menu_entry(ui, "paste", tl!("Paste before")) {
        out.actions.push(("transcript.paste".into(), json!({"at": a})));
        out.new_sel = None;
        app.ui.transcript_sel = None;
    }
    // after the word (the selection's last word): the only way to the end of a paragraph or of
    // the sequence from the text
    if !app.session.state.clipboard.is_empty() && menu_entry(ui, "pasteAfter", tl!("Paste after")) {
        out.actions.push(("transcript.paste".into(), json!({"at": b + 1})));
        out.new_sel = None;
        app.ui.transcript_sel = None;
    }
    ui.separator();
    if a == b && menu_entry(ui, "marker", tl!("Add marker")) {
        out.actions.push(("markers.add".into(), json!({"time": words[a].start.0})));
    }
    section_entries(ui, cx, lay, out, i, (a, b));
}

/// The word menu's section entries: with words selected, Add marker marks them as a section
/// (named from them, or with Edit Marker opened to name it); on a section's words, Select section.
fn section_entries(ui: &mut egui::Ui, cx: &Shown, lay: &Lay, out: &mut Asked, i: usize, (a, b): (usize, usize)) {
    if a != b {
        if menu_entry(ui, "marker", tl!("Add marker")) {
            out.actions.push(("transcript.markSection".into(), cx.with_item(json!({"from": a, "to": b}))));
        }
        if menu_entry(ui, "sectionNamed", tl!("Add marker and name it…")) {
            out.later.push(Later::NameSection(cx.with_item(json!({"from": a, "to": b, "name": ""}))));
        }
    }
    if let Some(x) = lay.tint.get(i).copied().flatten().and_then(|k| cx.sections.iter().find(|x| x.marker.id == lay.marks[k].marker.id))
        && menu_entry(ui, "selectSection", tl!("Select section"))
    {
        select_section(cx, x, out);
    }
}

/// The `[···]` after word `i`: a pause. A click puts the playhead at its start.
fn pause_mark(ui: &mut egui::Ui, st: &mut TranscriptUi, cx: &Shown, lay: &Lay, out: &mut Asked, i: usize) {
    let t = Tokens::of(ui);
    let k = cx.pauses.partition_point(|p| p.after < i);
    let listed = st.filter == Filter::Pauses;
    let fill = listed.then(|| hit_fill(&t, cx.current.is_some_and(|(a, _)| a == i)));
    let mut mark = egui::RichText::new("[···]").size(lay.size).color(quiet_text(&t, fill.map_or(t.app_bg, |f| over(f, t.app_bg))));
    if let Some(fill) = fill {
        mark = mark.background_color(fill);
    }
    let resp = ui.add(egui::Label::new(mark).selectable(false).sense(Sense::click()));
    tag(ui, &resp, &format!("text.transcript.pause.{i}"), "Pause", true);
    let length = cx.pauses.get(k).map_or(0.0, |p| (p.end - p.start).0 as f64 / filmcraft_time::TICKS_PER_SECOND as f64);
    if resp.on_hover_text(tlf!("Pause: {seconds} s", seconds = format!("{length:.2}"))).clicked() {
        if listed {
            st.result = k;
        }
        out.clicked_pause = Some(i);
    }
}

/// A marker in the text, in its colour. Hovering shows its name, time and comment; a click puts
/// the playhead on it, a double-click opens Edit Marker, and the menu edits or deletes it.
fn marker_mark(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &Shown, lay: &Lay, out: &mut Asked, k: usize) {
    if lay.marks[k].span.is_some() {
        return section_name(app, ui, cx, lay, out, k);
    }
    let Mark { color, marker: m, .. } = &lay.marks[k];
    let (rect, resp) = ui.allocate_exact_size(vec2((lay.size * 0.62).round(), lay.size), Sense::click());
    marker_glyph(ui.painter(), rect.shrink2(vec2(0.0, 1.0)), rect.height() * 0.3, *color);
    let name = if m.name.is_empty() { tl!("Marker") } else { m.name.as_str() };
    tag(ui, &resp, &format!("text.transcript.marker.{}", m.id.0), name, true);
    let time = if m.duration > Tick::ZERO { lay.times(m.start, m.start + m.duration) } else { lay.timecode(m.start) };
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_ui(|ui| {
        ui.label(egui::RichText::new(name).strong());
        ui.label(&time);
        if !m.comment.is_empty() {
            ui.label(&m.comment);
        }
    });
    if resp.double_clicked() {
        if let Some(owner) = lay.owner {
            super::marker_properties::open_owned(app, ui.ctx(), m, owner);
        }
    } else if resp.clicked() {
        out.actions.push(cx.go(m.start));
    }
    show_context_menu(ui, &resp, |ui| {
        let Some(owner) = lay.owner else { return };
        if menu_entry(ui, "marker.edit", tl!("Edit Marker…")) {
            super::marker_properties::open_owned(app, ui.ctx(), m, owner);
        }
        if menu_entry(ui, "marker.delete", tl!("Delete marker")) {
            let mut p = owner.params();
            p["marker"] = json!(m.id.0);
            out.actions.push(("markers.delete".into(), p));
        }
    });
}

/// A section's name where its words begin: the marker's glyph and name on the section's tint, in
/// a frame of the marker's colour. Hovering shows its times, words and comment; a click selects
/// its words, a double-click opens Edit Marker, and the menu selects, edits or deletes it.
fn section_name(app: &mut FilmcraftApp, ui: &mut egui::Ui, cx: &Shown, lay: &Lay, out: &mut Asked, k: usize) {
    let t = Tokens::of(ui);
    let Mark { color, fill, marker: m, span, .. } = &lay.marks[k];
    let Some(x) = cx.sections.iter().find(|x| x.marker.id == m.id) else { return };
    let name = if m.name.is_empty() { tl!("Section") } else { m.name.as_str() };
    // a long name is cut short here; it is whole in the tooltip and in Edit Marker
    let shown: String = if name.chars().count() > 40 { format!("{}…", name.chars().take(39).collect::<String>()) } else { name.to_string() };
    let galley = ui.painter().layout_no_wrap(shown, Tokens::semibold((lay.size * 0.85).max(9.0)), t.text);
    let glyph = (lay.size * 0.55).round();
    let (rect, resp) = ui.allocate_exact_size(vec2(6.0 + glyph + 5.0 + galley.size().x + 7.0, lay.size + 4.0), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, *fill);
    painter.rect_stroke(rect, 3.0, Stroke::new(1.0, *color), StrokeKind::Inside);
    let g = Rect::from_min_size(pos2(rect.min.x + 6.0, rect.center().y - lay.size * 0.4), vec2(glyph, lay.size * 0.8));
    marker_glyph(painter, g, g.height() * 0.3, *color);
    painter.galley(pos2(g.max.x + 5.0, rect.center().y - galley.size().y / 2.0), galley, t.text);
    tag(ui, &resp, &format!("text.transcript.section.{}", m.id.0), name, true);
    let (a, b) = span.unwrap_or((x.from, x.to));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_ui(|ui| {
        ui.label(egui::RichText::new(name).strong());
        ui.label(lay.times(m.start, m.start + m.duration));
        ui.label(tlf!("{n} words", n = b + 1 - a));
        if !m.comment.is_empty() {
            ui.label(&m.comment);
        }
        ui.label(egui::RichText::new(tl!("Click to select the section's words")).color(t.text_dim));
    });
    if resp.double_clicked() {
        if let Some(owner) = lay.owner {
            super::marker_properties::open_owned(app, ui.ctx(), m, owner);
        }
    } else if resp.clicked() {
        select_section(cx, x, out);
    }
    show_context_menu(ui, &resp, |ui| {
        if menu_entry(ui, "section.select", tl!("Select section")) {
            select_section(cx, x, out);
        }
        let Some(owner) = lay.owner else { return };
        if menu_entry(ui, "marker.edit", tl!("Edit Marker…")) {
            super::marker_properties::open_owned(app, ui.ctx(), m, owner);
        }
        if menu_entry(ui, "marker.delete", tl!("Delete marker")) {
            let mut p = owner.params();
            p["marker"] = json!(m.id.0);
            out.actions.push(("markers.delete".into(), p));
        }
    });
}

/// The mark after a section's last word: a bracket closing it, so where a section ends shows
/// without its colour.
fn section_end(ui: &mut egui::Ui, lay: &Lay, k: usize) {
    let t = Tokens::of(ui);
    let m = &lay.marks[k].marker;
    let (rect, resp) = ui.allocate_exact_size(vec2(6.0, lay.size + 2.0), Sense::hover());
    let x = rect.max.x - 1.5;
    let stroke = Stroke::new(2.0, t.text_dim);
    ui.painter().line_segment([pos2(x, rect.min.y + 1.0), pos2(x, rect.max.y - 1.0)], stroke);
    ui.painter().line_segment([pos2(rect.min.x, rect.max.y - 1.0), pos2(x, rect.max.y - 1.0)], stroke);
    let name = if m.name.is_empty() { tl!("Section") } else { m.name.as_str() };
    tag(ui, &resp, &format!("text.transcript.sectionEnd.{}", m.id.0), name, true);
    resp.on_hover_text(tlf!("End of {name}", name = name));
}

/// Apply what the frame's widgets asked for.
fn finish(app: &mut FilmcraftApp, ui: &egui::Ui, st: &mut TranscriptUi, cx: &Shown, out: &mut Asked) {
    let words = &cx.content.words;
    if let Some(i) = out.clicked_pause {
        out.actions.push(cx.go(words[i].end));
    }
    if let Some(s) = out.new_sel {
        app.ui.transcript_sel = Some(s);
    }
    if st.drag_anchor.is_some() && !ui.input(|i| i.pointer.primary_down()) {
        st.drag_anchor = None;
        out.commit_sel = app.ui.transcript_sel.is_some();
    }
    if out.commit_sel
        && let Some((a, b)) = app.ui.transcript_sel
    {
        out.actions.push(select_command(cx.view, a, b));
    }
    // Escape lets go of the selected words and the In and Out they marked (an export after an
    // edit is then of the whole sequence); in the correction field it only closes the field
    if app.ui.focused == PanelKind::Text
        && app.ui.transcript_sel.is_some()
        && st.editing.is_none()
        && !out.cancel_edit
        && !ui.ctx().text_edit_focused()
        && crate::framework::escape_pressed(ui.ctx())
    {
        app.ui.transcript_sel = None;
        out.actions.push(("markers.clearInOut".into(), if cx.item.is_some() { json!({"target": "source"}) } else { json!({}) }));
    }
    if let Some(i) = out.start_edit
        && let Some(p) = cx.content.paragraphs.get(cx.para_of(i))
        && let Some(text) = cx.text_of(p.start, p.end.saturating_sub(1))
    {
        // the selected words when the word is among them, else the word itself, inside the paragraph
        let (a, b) = cx.span().filter(|&(a, b)| a <= i && i <= b).unwrap_or((i, i));
        let (a, b) = (a.max(p.start), b.min(p.end.saturating_sub(1)));
        let chars = |from: usize, to: usize| cx.text_of(from, to).map_or(0, |t| t.chars().count());
        let start = if a > p.start { chars(p.start, a - 1) + 1 } else { 0 };
        let select = Some((start, start + chars(a, b)));
        st.editing = Some(Editing { from: p.start, to: p.end.saturating_sub(1), original: text.clone(), text, focus: true, select });
    }
    if out.cancel_edit {
        st.editing = None;
    } else if let Some(e) = out.commit_edit.take() {
        let typed: Vec<&str> = e.text.split_whitespace().collect();
        // nothing typed: nothing to undo
        if typed.join(" ") != e.original {
            // The correction is applied alone. Whatever else this frame asked for (the click
            // that took the keyboard from the field) names words by their place, and the
            // correction may move them.
            out.actions.clear();
            if typed.len() != e.to + 1 - e.from {
                app.ui.transcript_sel = None;
            }
            out.actions.push(("transcript.editText".into(), cx.with_item(json!({"from": e.from, "to": e.to, "text": e.text}))));
        }
        st.editing = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme_tokens(saved: &str) -> Tokens {
        use craft::theme::{AppId, Appearance, Contrast, Size, TextSize, builtins, resolve};
        let (theme_id, mode) = crate::appearance::theme_for(saved);
        let app = AppId::parse(crate::appearance::APP_ID).expect("FilmCraft's app id");
        let themes = builtins();
        let def = themes.iter().find(|def| def.id == theme_id).expect("built-in theme");
        let appearance = Appearance { mode, contrast: Contrast::Standard, size: Size::Compact, text_size: TextSize::default(), reduced_motion: false };
        Tokens::from_colors(&resolve(def, appearance, Some(&app)).tokens.color)
    }

    /// Timecodes and pause marks read on the list, and a pause mark on both result fills, in every
    /// theme (WCAG 1.4.3: 4.5 to 1).
    #[test]
    fn timecodes_and_pause_marks_read_in_every_theme() {
        for (_, saved, name) in crate::appearance::COLOR_THEMES {
            let t = theme_tokens(saved);
            for (what, back) in
                [("on the list", t.app_bg), ("on a result", over(hit_fill(&t, false), t.app_bg)), ("on the current result", over(hit_fill(&t, true), t.app_bg))]
            {
                let ratio = contrast(quiet_text(&t, back), back);
                assert!(ratio >= 4.5, "a quiet label {what} in the {name} theme: {ratio:.2} to 1");
            }
        }
    }

    /// Words read against both result fills in every theme (WCAG 1.4.3 asks for 4.5 to 1). A
    /// listed result keeps the word's own colour, plain or the dimmer one of a filler word; the
    /// current result is drawn in the plain text colour.
    #[test]
    fn words_read_against_the_result_fills_in_every_theme() {
        for (_, saved, name) in crate::appearance::COLOR_THEMES {
            let t = theme_tokens(saved);
            let listed = over(hit_fill(&t, false), t.app_bg);
            let current = over(hit_fill(&t, true), t.app_bg);
            for (what, text, fill) in [("a result", t.text, listed), ("a filler word in a result", t.text_dim, listed), ("the current result", t.text, current)]
            {
                let ratio = contrast(text, fill);
                assert!(ratio >= 4.5, "{what} in the {name} theme: {ratio:.2} to 1");
            }
            assert_ne!(listed, current, "the current result is told from the others in the {name} theme");
        }
    }

    /// A section's words read on its tint in every theme, whatever the marker's colour: the 16
    /// label colours, white and black (WCAG 1.4.3: 4.5 to 1). A
    /// label colour's tint still shows against the list's background, so the section is seen (a
    /// custom colour can be the background's own; the name and closing mark still show it).
    #[test]
    fn words_read_on_every_section_tint_in_every_theme() {
        let mut colors: Vec<Color32> = filmcraft_project::Label::ALL
            .iter()
            .map(|l| {
                let c = l.rgb();
                Color32::from_rgb(c[0], c[1], c[2])
            })
            .collect();
        colors.extend([Color32::WHITE, Color32::BLACK]);
        for (_, saved, name) in crate::appearance::COLOR_THEMES {
            let t = theme_tokens(saved);
            for &c in &colors {
                let fill = section_fill(&t, c);
                let ratio = contrast(t.text, fill);
                assert!(ratio >= 4.5, "a word on a {c:?} section in the {name} theme: {ratio:.2} to 1");
                if c == Color32::WHITE || c == Color32::BLACK {
                    continue;
                }
                let apart = [fill.r().abs_diff(t.app_bg.r()), fill.g().abs_diff(t.app_bg.g()), fill.b().abs_diff(t.app_bg.b())];
                assert!(apart.iter().any(|&d| d >= 12), "a {c:?} section shows on the {name} theme's background ({fill:?})");
            }
        }
    }
}
