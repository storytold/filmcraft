//! UI state that is not project data: tools, layout, zoom/scroll, monitor settings. Serde so the
//! control channel can read and set all of it.

use serde::{Deserialize, Serialize};

use crate::dock::PanelKind;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, craft_ui::contract::MemoProps, craft_ui::contract::PlainData)]
pub enum Tool {
    #[default]
    Selection,
    TrackSelectForward,
    TrackSelectBackward,
    Ripple,
    Rolling,
    RateStretch,
    Remix,
    Razor,
    Slip,
    Slide,
    Pen,
    Rectangle,
    Ellipse,
    Hand,
    Zoom,
    Type,
    VerticalType,
}

impl Tool {
    pub const ALL: [Tool; 17] = [
        Tool::Selection,
        Tool::TrackSelectForward,
        Tool::TrackSelectBackward,
        Tool::Ripple,
        Tool::Rolling,
        Tool::RateStretch,
        Tool::Remix,
        Tool::Razor,
        Tool::Slip,
        Tool::Slide,
        Tool::Pen,
        Tool::Rectangle,
        Tool::Ellipse,
        Tool::Hand,
        Tool::Zoom,
        Tool::Type,
        Tool::VerticalType,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Tool::Selection => "Selection Tool",
            Tool::TrackSelectForward => "Track Select Forward Tool",
            Tool::TrackSelectBackward => "Track Select Backward Tool",
            Tool::Ripple => "Ripple Edit Tool",
            Tool::Rolling => "Rolling Edit Tool",
            Tool::RateStretch => "Rate Stretch Tool",
            Tool::Remix => "Remix Tool",
            Tool::Razor => "Razor Tool",
            Tool::Slip => "Slip Tool",
            Tool::Slide => "Slide Tool",
            Tool::Pen => "Pen Tool",
            Tool::Rectangle => "Rectangle Tool",
            Tool::Ellipse => "Ellipse Tool",
            Tool::Hand => "Hand Tool",
            Tool::Zoom => "Zoom Tool",
            Tool::Type => "Type Tool",
            Tool::VerticalType => "Vertical Type Tool",
        }
    }
    /// The command that selects this tool: the id the rail, the keyboard editor and the shortcut
    /// hints use.
    // PLAN: `tool.rectangle` and `tool.ellipse` are new command ids (the base had none for them)
    pub fn command_id(self) -> &'static str {
        match self {
            Tool::Selection => "tool.selection",
            Tool::TrackSelectForward => "tool.trackSelectForward",
            Tool::TrackSelectBackward => "tool.trackSelectBackward",
            Tool::Ripple => "tool.ripple",
            Tool::Rolling => "tool.rolling",
            Tool::RateStretch => "tool.rateStretch",
            Tool::Remix => "tool.remix",
            Tool::Razor => "tool.razor",
            Tool::Slip => "tool.slip",
            Tool::Slide => "tool.slide",
            Tool::Pen => "tool.pen",
            Tool::Rectangle => "tool.rectangle",
            Tool::Ellipse => "tool.ellipse",
            Tool::Hand => "tool.hand",
            Tool::Zoom => "tool.zoom",
            Tool::Type => "tool.type",
            Tool::VerticalType => "tool.verticalType",
        }
    }
    /// The tool's glyph in the icon catalog.
    // PLAN: the catalog keys are widgets-w5's; assumed one `tool.<name>` glyph per tool
    pub fn icon(self) -> craft_behavior::cursor::IconId {
        use craft_behavior::cursor::IconId;
        match self {
            Tool::Selection => IconId::new("tool.selection"),
            Tool::TrackSelectForward => IconId::new("tool.trackSelectForward"),
            Tool::TrackSelectBackward => IconId::new("tool.trackSelectBackward"),
            Tool::Ripple => IconId::new("tool.ripple"),
            Tool::Rolling => IconId::new("tool.rolling"),
            Tool::RateStretch => IconId::new("tool.rateStretch"),
            Tool::Remix => IconId::new("tool.remix"),
            Tool::Razor => IconId::new("tool.razor"),
            Tool::Slip => IconId::new("tool.slip"),
            Tool::Slide => IconId::new("tool.slide"),
            Tool::Pen => IconId::new("tool.pen"),
            Tool::Rectangle => IconId::new("tool.rectangle"),
            Tool::Ellipse => IconId::new("tool.ellipse"),
            Tool::Hand => IconId::new("tool.hand"),
            Tool::Zoom => IconId::new("tool.zoom"),
            Tool::Type | Tool::VerticalType => IconId::new("tool.type"),
        }
    }
    pub fn from_name(s: &str) -> Option<Tool> {
        let n = s.to_ascii_lowercase().replace([' ', '_', '-'], "").replace("tool", "");
        Tool::ALL
            .iter()
            .copied()
            .find(|t| format!("{t:?}").to_ascii_lowercase() == n || t.label().to_ascii_lowercase().replace([' ', '-'], "").replace("tool", "") == n)
    }
    /// Tools-panel groups (Premiere groups related tools under one button with a flyout).
    pub fn groups() -> Vec<Vec<Tool>> {
        vec![
            vec![Tool::Selection],
            vec![Tool::TrackSelectForward, Tool::TrackSelectBackward],
            vec![Tool::Ripple, Tool::Rolling, Tool::RateStretch, Tool::Remix],
            vec![Tool::Razor],
            vec![Tool::Slip, Tool::Slide],
            vec![Tool::Pen, Tool::Rectangle, Tool::Ellipse],
            vec![Tool::Hand, Tool::Zoom],
            vec![Tool::Type, Tool::VerticalType],
        ]
    }
}

/// Playback resolution (Premiere's Full / 1/2 / 1/4 / 1/8 / 1/16).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackRes {
    Full,
    #[default]
    Half,
    Quarter,
    Eighth,
    Sixteenth,
}

impl PlaybackRes {
    pub const ALL: [PlaybackRes; 5] = [PlaybackRes::Full, PlaybackRes::Half, PlaybackRes::Quarter, PlaybackRes::Eighth, PlaybackRes::Sixteenth];
    pub fn scale(self) -> f32 {
        match self {
            PlaybackRes::Full => 1.0,
            PlaybackRes::Half => 0.5,
            PlaybackRes::Quarter => 0.25,
            PlaybackRes::Eighth => 0.125,
            PlaybackRes::Sixteenth => 0.0625,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            PlaybackRes::Full => "Full",
            PlaybackRes::Half => "1/2",
            PlaybackRes::Quarter => "1/4",
            PlaybackRes::Eighth => "1/8",
            PlaybackRes::Sixteenth => "1/16",
        }
    }
}

/// Header mode (Import / Edit / Export).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Import,
    #[default]
    Edit,
    Export,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimelineView {
    /// The time at the left edge and the zoom, in the framework's form.
    #[serde(default = "time_default")]
    pub time: craft::timeline::TimeView,
    /// The next pass fits the sequence to the room.
    #[serde(skip, default = "yes")]
    pub fit_requested: bool,
    /// Vertical scroll of the video / audio halves.
    pub v_scroll: f32,
    pub a_scroll: f32,
    /// Fraction of the track area given to video tracks.
    pub split: f32,
    pub video_track_h: f32,
    pub audio_track_h: f32,
    pub header_w: f32,
    pub show_thumbnails: bool,
    /// Which frames a video clip shows while `show_thumbnails` is on (the wrench menu).
    #[serde(default = "thumbnail_mode_default")]
    pub thumbnail_mode: craft::timeline::ui::ThumbnailMode,
    pub show_waveforms: bool,
    /// The wrench menu's Show Video Names / Show Audio Names: the name strip of the clips on video
    /// and audio tracks (on by default; off leaves the clip picture or waveform uncovered).
    #[serde(default = "yes")]
    pub show_video_names: bool,
    #[serde(default = "yes")]
    pub show_audio_names: bool,
    /// Follow during playback (page scroll).
    pub follow: bool,
    /// Audio tracks showing track keyframes instead of clip keyframes: track id → lane
    /// (`volume`, `pan`, `mute`, `send.<i>.level`, `fx.<slot>.<param>`).
    #[serde(default)]
    pub track_lanes: std::collections::BTreeMap<u64, String>,
}

/// The view of a timeline nothing was saved for: the start, at 40 points a second.
fn time_default() -> craft::timeline::TimeView {
    craft::timeline::TimeView::new(filmcraft_time::Tick::ZERO, 40.0)
}

/// Production's thumbnail default, which is not the framework's.
fn thumbnail_mode_default() -> craft::timeline::ui::ThumbnailMode {
    craft::timeline::ui::ThumbnailMode::Head
}

impl Default for TimelineView {
    fn default() -> Self {
        Self {
            time: time_default(),
            fit_requested: true,
            v_scroll: 0.0,
            a_scroll: 0.0,
            split: 0.5,
            video_track_h: 60.0,
            audio_track_h: 56.0,
            header_w: 204.0,
            show_thumbnails: true,
            thumbnail_mode: thumbnail_mode_default(),
            show_waveforms: true,
            show_video_names: true,
            show_audio_names: true,
            follow: true,
            track_lanes: Default::default(),
        }
    }
}

/// Monitor display mode (View ▸ Display Mode / the monitor's wrench menu). Multi-Camera is the
/// separate `MonitorView::multicam` switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayMode {
    #[default]
    Composite,
    Alpha,
    Red,
    Green,
    Blue,
    /// Source Monitor: the clip's audio waveform.
    AudioWaveform,
    /// Program Monitor: a reference frame beside the current frame.
    Comparison,
    /// Source Monitor: the picture above the audio waveform.
    VideoAndWaveform,
}

impl DisplayMode {
    /// Shows a single colour channel (or alpha) as greyscale.
    pub fn is_channel(self) -> bool {
        matches!(self, DisplayMode::Alpha | DisplayMode::Red | DisplayMode::Green | DisplayMode::Blue)
    }
}

/// Monitor guide (frame pixels): `vertical` = a line at x = `position`.
pub type Guide = filmcraft_engine::autosave::Guide;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorView {
    /// Playback Resolution (used while playing).
    pub res: PlaybackRes,
    /// Paused Resolution (used while stopped).
    pub paused_res: PlaybackRes,
    /// High Quality Playback: play at the paused resolution when it is higher.
    pub high_quality: bool,
    /// Magnification: None = Fit, else the zoom factor (1.0 = 100%: one frame pixel per screen pixel).
    pub zoom: Option<f32>,
    /// Pan offset of a magnified picture from the centre (points).
    pub pan: [f32; 2],
    /// The part of the clip or sequence the time ruler under the picture shows, as fractions of its
    /// length (start, end), set with the zoom bar under the ruler; None = all of it.
    pub time_zoom: Option<[f64; 2]>,
    pub safe_margins: bool,
    /// Transparency Grid: a checkerboard behind the picture shows its transparent areas.
    pub transparency_grid: bool,
    pub show_transport: bool,
    /// Transport buttons hidden through the monitor's Button Editor. Stored per monitor.
    pub transport_hidden: Vec<String>,
    /// Program monitor display mode Multi-Camera (angle grid + program).
    pub multicam: bool,
    pub display: DisplayMode,
    /// Comparison View: the reference frame's time (ticks); None = set on entry from the playhead.
    pub compare_ref: Option<i64>,
    pub show_rulers: bool,
    pub show_guides: bool,
    pub lock_guides: bool,
    /// Snap in Program Monitor: graphic drags snap to guides, the frame edges and centre.
    pub snap: bool,
    pub guides: Vec<Guide>,
}

impl Default for MonitorView {
    fn default() -> Self {
        Self {
            res: PlaybackRes::Half,
            paused_res: PlaybackRes::Full,
            high_quality: false,
            zoom: None,
            pan: [0.0, 0.0],
            time_zoom: None,
            safe_margins: false,
            transparency_grid: false,
            show_transport: true,
            // Optional buttons (Loop, Go to Previous/Next Edit Point) are available from the editor
            // without altering default layouts, as in Premiere.
            transport_hidden: vec!["playback.loop".into(), "playhead.prevEdit".into(), "playhead.nextEdit".into()],
            multicam: false,
            display: DisplayMode::Composite,
            compare_ref: None,
            show_rulers: false,
            show_guides: true,
            lock_guides: false,
            snap: true,
            guides: Vec::new(),
        }
    }
}

impl MonitorView {
    /// The resolution frames are rendered at: Playback Resolution while playing (or the higher
    /// of it and Paused Resolution with High Quality Playback), Paused Resolution when stopped.
    pub fn effective_res(&self, playing: bool) -> PlaybackRes {
        if !playing || (self.high_quality && self.paused_res.scale() > self.res.scale()) { self.paused_res } else { self.res }
    }
    /// The display mode in effect (None = Multi-Camera).
    pub fn display_mode(&self) -> Option<DisplayMode> {
        (!self.multicam).then_some(self.display)
    }
}

/// A monitor's transient view state: the zoom and pan of its picture, the In/Out drag in
/// progress and the Source drag tool. Never saved (`MonitorView` keeps the saved fields).
#[derive(Clone, Debug, Default)]
pub struct MonitorRuntime {
    /// The picture's zoom and pan.
    pub view: craft_ui::dialog::FullWindowView,
    /// The In/Out range drag in progress.
    pub range: Option<RangeDraft>,
    /// The Source monitor's drag tool.
    pub drag_tool: crate::panels::source_drag::SourceDragTool,
}

/// An In/Out range drag in progress on a monitor's ruler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RangeDraft {
    /// The item whose range is dragged.
    pub item: u64,
    /// What the drag grabbed.
    pub grab: craft::timeline::ui::RangeGrab,
    /// The range when the drag began.
    pub original: filmcraft_time::TimeRange,
    /// The range the drag previews now.
    pub preview: filmcraft_time::TimeRange,
    /// Bumped on each change of `preview`.
    pub revision: u64,
}

/// The colour parameter an armed eyedropper fills (`effects.setParam` arguments).
#[derive(Clone, Debug, PartialEq)]
pub struct Eyedropper {
    pub clip: u64,
    pub effect: usize,
    pub param: String,
    pub mask: Option<usize>,
}

/// A keyframe selected in the Effect Controls keyframe lane: clip, effect index, parameter (of an
/// effect mask when `mask` is set) and the keyframe's media time. The panel drops references that
/// no longer match a keyframe (deleted, moved, another clip selected).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyframeRef {
    pub clip: u64,
    pub effect: usize,
    pub param: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<usize>,
    pub time: filmcraft_time::Tick,
}

/// The Color Grading panel's session state, never saved.
#[derive(Clone, Debug)]
pub struct LumetriView {
    /// The curve channel shown: an index into the curve channels, 0..=3.
    pub curve_channel: usize,
    /// The reference the match compares against.
    pub match_reference: filmcraft_time::Tick,
    /// Whether face detection is on.
    pub face_detection: bool,
}

impl Default for LumetriView {
    fn default() -> Self {
        Self { curve_channel: 0, match_reference: filmcraft_time::Tick::ZERO, face_detection: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UiState {
    #[serde(skip)]
    pub markers_panel: crate::panels::markers_panel::State,
    /// The Marker Properties dialog's glue, held while it is open.
    // PLAN: assumed `marker_properties::Held` (timeline-w17, tl.A10)
    #[serde(skip)]
    pub marker_properties: Option<crate::panels::marker_properties::Held>,
    #[serde(default)]
    pub language: crate::i18n::Language,
    pub tool: Tool,
    /// The Tools rail's remembered state.
    // PLAN: assumed `panels::tools::ToolRailState` (timeline-w16)
    #[serde(skip)]
    pub tool_rail: crate::panels::tools::ToolRailState,
    pub mode: Mode,
    pub workspace: String,
    /// The panel arrangement in use: craft-ui's frame tree and floating windows.
    pub dock: crate::dock::Layout,
    /// Where each panel closed while floating was ([x, y, width, height]): opening it again
    /// brings it back there, floating, instead of docked (#1985).
    #[serde(default)]
    pub closed_floating: Vec<(PanelKind, [f32; 4])>,
    /// Focused panel (blue outline, receives shortcuts).
    pub focused: PanelKind,
    pub timeline: TimelineView,
    pub program: MonitorView,
    pub source: MonitorView,
    pub effects_search: String,
    /// Expanded folders in the Effects panel.
    pub expanded_fx: Vec<String>,
    /// Effects panel: the Color Grading Presets folder shown as a thumbnail grid (wide panel).
    #[serde(default)]
    pub lumetri_grid_folder: Option<String>,
    /// Collapsed effect sections in Effect Controls ("clip:index").
    pub collapsed_fx: Vec<String>,
    /// Width of Effect Controls' effect list, left of the keyframe area (points; 0 = the default
    /// share of the panel). Dragging the divider sets it (#643).
    #[serde(default)]
    pub effect_controls_split: f32,
    pub show_menu_bar: bool,
    /// The header bar (Home, Import, Edit, Export, workspaces). An app that embeds FilmCraft can hide it.
    #[serde(default = "shown")]
    pub show_header: bool,
    /// The status bar (hints, messages, job progress). An app that embeds FilmCraft can hide it.
    #[serde(default = "shown")]
    pub show_status_bar: bool,
    pub dark: bool,
    /// Cinema mode: the Program monitor fills the whole window and the cursor is hidden. Only
    /// `view.fullScreenProgram` turns it on, so it is not part of the saved state.
    #[serde(skip)]
    pub fullscreen_program: bool,
    /// The window was already fullscreen before cinema mode started.
    #[serde(skip)]
    pub cinema_was_fullscreen: bool,
    /// The panel that had focus before cinema mode started.
    #[serde(skip)]
    pub cinema_prev_focus: Option<PanelKind>,
    /// Transient status line shown in the footer.
    pub status: String,
    /// A link the web browser couldn't open, shown with its address until closed
    /// ([`crate::links::show_failed`]).
    #[serde(default)]
    pub failed_link: Option<crate::links::FailedLink>,
    /// The colour parameter an armed eyedropper will fill with the next pixel clicked in the Program
    /// monitor (Esc or a click elsewhere disarms it). Never saved.
    #[serde(skip)]
    pub eyedropper: Option<Eyedropper>,
    /// Effect Controls: the selected keyframes, highlighted in the keyframe lane (a click selects one).
    #[serde(default)]
    pub keyframe_selection: Vec<KeyframeRef>,
    /// Essential Sound sub-tab: "Edit" or "Browse".
    #[serde(default)]
    pub essential_sound_tab: String,
    /// Text to Speech panel: the script and voice settings being written or edited.
    #[serde(default)]
    pub tts: crate::panels::tts::TtsDraft,
    /// Export mode: settings, preset, destination, range, the Preset Manager and Quick Export.
    #[serde(default)]
    pub export: crate::panels::export_mode::ExportUi,
    /// Text panel: active tab ("Transcript" / "Captions" / "Graphics").
    #[serde(default = "captions_tab")]
    pub text_tab: String,
    /// Text panel: caption search filter.
    #[serde(default)]
    pub caption_search: String,
    /// Text panel ▸ Transcript: selected words of the sequence transcript (anchor, end; indices as
    /// `transcript.inspect` lists them).
    #[serde(default)]
    pub transcript_sel: Option<(usize, usize)>,
    /// Effect Controls: the keyframe drag in progress, as a time offset.
    #[serde(skip)]
    pub key_drag: filmcraft_time::Tick,
    /// Effect Controls: the graph editor's value range per panel (ef.A3).
    #[serde(skip)]
    pub graph_ranges: std::collections::HashMap<String, craft::timeline::ui::GraphRange>,
    /// Effect Controls: the mask path's selected vertices (ef.A3).
    #[serde(skip)]
    pub mask_vertices: craft::draw::ui::pen::PathSelection,
    /// Color Grading: the curve channel, the reference to match and the face detection toggle.
    #[serde(skip)]
    pub lumetri: LumetriView,
    /// Text panel ▸ Captions: the caption track the panel follows.
    #[serde(skip)]
    pub caption_track: Option<filmcraft_project::TrackId>,
    /// Text panel ▸ Captions: the caption clip the panel last followed.
    #[serde(skip)]
    pub caption_followed: Option<filmcraft_project::ClipId>,
    /// Essential Graphics ▸ Browse: the search text.
    #[serde(skip)]
    pub graphics_search: String,
    /// Text panel ▸ Transcript: search text.
    #[serde(default)]
    pub transcript_search: String,
    /// Preferences ▸ Playback: play the rendered range when a preview render finishes.
    #[serde(default = "yes")]
    pub play_after_render: bool,
    /// Settings dialog (open when Some): page and the values being edited.
    #[serde(default)]
    pub settings: Option<crate::panels::settings::SettingsDraft>,
    /// Audio Track Mixer: effects and sends section expanded.
    #[serde(default)]
    pub mixer_fx_open: bool,
    /// Audio Track Mixer ▸ Show/Hide Tracks: strip ids (audio tracks, submixes) not shown.
    #[serde(default)]
    pub mixer_hidden: Vec<u64>,
    /// Audio Track Mixer ▸ Meter Input(s) Only: record-armed track meters show the recording input.
    #[serde(default)]
    pub mixer_meter_input_only: bool,
    /// Audio Clip Mixer: the keyframe times (ticks) shown for the selected clip.
    #[serde(skip)]
    pub clip_mixer_keyframes: Vec<u64>,
    /// File ▸ Export ▸ Captions…: the file format chosen last (its extension, e.g. `vtt`), offered
    /// first the next time.
    #[serde(default)]
    pub caption_export_format: Option<String>,
    /// On-monitor text editing (Type tool / double-click on a text layer).
    #[serde(default)]
    pub gfx_edit: Option<GfxEdit>,
    /// Multi-Camera Record On/Off (key 0): playing in the Multi-Camera view records cuts.
    #[serde(default = "yes")]
    pub multicam_record: bool,
    /// The monitors' transient view state, Source then Program (mn.A5).
    #[serde(skip)]
    pub monitors: [MonitorRuntime; 2],
    /// Which monitor the open New Guide or Manage Guides dialog acts on (mn.A5).
    #[serde(skip)]
    pub guide_dialog: Option<crate::panels::monitor::Which>,
    /// M3.11 menu items: their dialog, Dynamic Audio Waveforms, the Media Browser selection. See
    /// `panels::menu_commands`.
    #[serde(skip)]
    pub extras: crate::panels::menu_commands::Extras,
    /// Essential Graphics ▸ Browse and the graphics template / Replace Fonts dialogs. See
    /// `panels::graphics_templates`.
    #[serde(default)]
    pub gfx_templates: crate::panels::graphics_templates::GfxTemplatesState,
    /// Video Scopes, Timecode, Events, Progress and Reference Monitor settings. See
    /// `panels::panel_state`.
    #[serde(default)]
    pub panels: crate::panels::panel_state::PanelsState,
    /// Keyboard-only view state (maximized frame, Project panel hover scrub). See
    /// `panels::keyboard`.
    #[serde(default)]
    pub keys: crate::panels::keyboard::KeysState,
    /// Project panel: the bin shown, its open bins, search, inline rename and hover scrub (view
    /// settings and columns are engine preferences). Never saved. See `panels::project`.
    #[serde(skip)]
    pub project_panel: crate::panels::project::ProjectPanelUi,
    /// Media Browser view state (tree, path field, Edit Columns…). See `panels::media_browser`.
    #[serde(default)]
    pub media_browser: crate::panels::media_browser::MediaBrowserUi,
}

/// The text layer being edited on the Program monitor: caret and selection anchor are char
/// offsets into the layer's text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GfxEdit {
    pub clip: u64,
    pub layer: usize,
    pub caret: usize,
    pub anchor: usize,
    /// Stable layer uid (`0` = the project layer has none).
    #[serde(default)]
    pub uid: u64,
    /// Compact identity of a uid-less layer, so the edit target follows its layer through a
    /// reorder, a deletion below it, or undo/redo instead of editing whatever moves into the
    /// numeric index.
    #[serde(default)]
    pub fingerprint: u64,
    /// The panel last accepted while the session runs (gr.A15).
    #[serde(skip)]
    pub panel: Option<crate::dock::PanelKind>,
}

fn shown() -> bool {
    true
}

fn captions_tab() -> String {
    "Captions".into()
}

fn yes() -> bool {
    true
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            marker_properties: None,
            markers_panel: Default::default(),
            language: crate::i18n::Language::default(),
            tool: Tool::Selection,
            tool_rail: Default::default(),
            mode: Mode::Edit,
            workspace: "Editing".into(),
            closed_floating: vec![],
            dock: crate::dock::workspace("Editing"),
            focused: PanelKind::Timeline,
            timeline: TimelineView::default(),
            program: MonitorView::default(),
            source: MonitorView::default(),
            effects_search: String::new(),
            expanded_fx: vec!["Video Transitions".into(), "Video Transitions/Dissolve".into()],
            lumetri_grid_folder: None,
            collapsed_fx: vec![],
            effect_controls_split: 0.0,
            show_menu_bar: true,
            show_header: true,
            show_status_bar: true,
            dark: true,
            status: String::new(),
            failed_link: None,
            eyedropper: None,
            keyframe_selection: Vec::new(),
            essential_sound_tab: "Edit".into(),
            tts: Default::default(),
            export: Default::default(),
            text_tab: captions_tab(),
            caption_search: String::new(),
            transcript_sel: None,
            key_drag: filmcraft_time::Tick::ZERO,
            graph_ranges: Default::default(),
            mask_vertices: Default::default(),
            lumetri: LumetriView::default(),
            caption_track: None,
            caption_followed: None,
            graphics_search: String::new(),
            transcript_search: String::new(),
            play_after_render: true,
            mixer_fx_open: false,
            mixer_hidden: Vec::new(),
            mixer_meter_input_only: false,
            clip_mixer_keyframes: Vec::new(),
            settings: None,
            caption_export_format: None,
            gfx_edit: None,
            multicam_record: true,
            monitors: Default::default(),
            guide_dialog: None,
            extras: Default::default(),
            gfx_templates: Default::default(),
            panels: Default::default(),
            keys: Default::default(),
            project_panel: Default::default(),
            media_browser: Default::default(),
            fullscreen_program: false,
            cinema_was_fullscreen: false,
            cinema_prev_focus: None,
        }
    }
}
