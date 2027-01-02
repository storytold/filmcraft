//! UI state that is not project data: tools, layout, zoom/scroll, monitor settings. Serde so the
//! control channel can read and set all of it.

use serde::{Deserialize, Serialize};

use crate::dock::PanelKind;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, craft::ui::contract::MemoProps, craft::ui::contract::PlainData)]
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
    // `tool.rectangle` and `tool.ellipse` are newer command ids than the rest.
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
    /// The tool's glyph in the framework's icon set: its command's icon, which the Tools panel's
    /// buttons, their flyout rows and the History panel's rows show.
    pub fn icon(self) -> craft::behavior::cursor::IconId {
        use craft::behavior::cursor::IconId;
        IconId::new(match self {
            Tool::Selection => "selection_arrow",
            Tool::TrackSelectForward => "track_select_forward",
            Tool::TrackSelectBackward => "track_select_backward",
            Tool::Ripple => "ripple_edit",
            Tool::Rolling => "rolling_edit",
            Tool::RateStretch => "rate_stretch",
            Tool::Remix => "remix",
            Tool::Razor => "razor",
            Tool::Slip => "slip",
            Tool::Slide => "slide",
            Tool::Pen => "pen_tool",
            Tool::Rectangle => "rectangle",
            Tool::Ellipse => "circle",
            Tool::Hand => "hand",
            Tool::Zoom => "zoom_in",
            Tool::Type | Tool::VerticalType => "text",
        })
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
            vec![Tool::Pen],
            vec![Tool::Rectangle, Tool::Ellipse],
            vec![Tool::Hand, Tool::Zoom],
            vec![Tool::Type, Tool::VerticalType],
        ]
    }
}

/// Playback resolution (Premiere's Full / 1/2 / 1/4 / 1/8 / 1/16).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackRes {
    Auto,
    Full,
    #[default]
    Half,
    Quarter,
    Eighth,
    Sixteenth,
}

impl PlaybackRes {
    pub const ALL: [PlaybackRes; 6] =
        [PlaybackRes::Auto, PlaybackRes::Full, PlaybackRes::Half, PlaybackRes::Quarter, PlaybackRes::Eighth, PlaybackRes::Sixteenth];
    pub fn scale(self) -> f32 {
        match self {
            PlaybackRes::Auto | PlaybackRes::Full => 1.0,
            PlaybackRes::Half => 0.5,
            PlaybackRes::Quarter => 0.25,
            PlaybackRes::Eighth => 0.125,
            PlaybackRes::Sixteenth => 0.0625,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            PlaybackRes::Auto => "Auto",
            PlaybackRes::Full => "Full",
            PlaybackRes::Half => "1/2",
            PlaybackRes::Quarter => "1/4",
            PlaybackRes::Eighth => "1/8",
            PlaybackRes::Sixteenth => "1/16",
        }
    }
}

/// Header mode: the Home page behind the house, or the Import / Edit / Export tabs of an open project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// The start page: New Project, the demo, the recent projects. The launch screen while no project is open.
    Home,
    /// The open project's media sources.
    Import,
    #[default]
    Edit,
    Export,
}

/// Which on-clip keyframe line a video clip shows in the Timeline (off by default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoClipLane {
    #[default]
    None,
    Opacity,
}

/// Which on-clip keyframe line an audio clip shows in the Timeline when its track is not showing
/// track automation (Volume by default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioClipLane {
    #[default]
    Volume,
    Panner,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimelineView {
    /// The time at the left edge and the zoom, in the framework's form.
    #[serde(default = "time_default")]
    pub time: craft::timeline::TimeView,
    /// The next pass fits the sequence to the room.
    #[serde(skip, default = "yes")]
    pub fit_requested: bool,
    /// The zoom a fit gave an empty sequence (which fits its 1 s minimum): the first clip to arrive
    /// fits again, unless the zoom was changed in between.
    #[serde(skip)]
    pub fit_empty: Option<f64>,
    /// Vertical scroll of the video / audio halves.
    pub v_scroll: f32,
    pub a_scroll: f32,
    /// Fraction of the track area given to video tracks.
    pub split: f32,
    pub video_track_h: f32,
    pub audio_track_h: f32,
    /// The track headers' whole width, the strip and the switches included.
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
    /// Per-video-clip active on-timeline keyframe lane (clip id → lane). Scoped to
    /// `clip_lanes_epoch` so clip IDs from one project never leak into another.
    #[serde(skip)]
    pub video_clip_lanes: std::collections::BTreeMap<u64, VideoClipLane>,
    /// Per-audio-clip active on-timeline keyframe lane (clip id → lane). Scoped to
    /// `clip_lanes_epoch` so clip IDs from one project never leak into another.
    #[serde(skip)]
    pub audio_clip_lanes: std::collections::BTreeMap<u64, AudioClipLane>,
    /// `Session::document_epoch` that owns `video_clip_lanes` and `audio_clip_lanes`.
    #[serde(skip)]
    pub clip_lanes_epoch: Option<u64>,
}

impl TimelineView {
    /// Ensure per-clip lane choices belong to `epoch`; clears stale clip IDs when a different
    /// project opens or replaces the session document.
    pub fn sync_clip_lanes_epoch(&mut self, epoch: u64) {
        if self.clip_lanes_epoch != Some(epoch) {
            self.video_clip_lanes.clear();
            self.audio_clip_lanes.clear();
            self.clip_lanes_epoch = Some(epoch);
        }
    }

    pub fn video_clip_lane(&self, clip: filmcraft_project::ClipId) -> VideoClipLane {
        self.video_clip_lanes.get(&clip.0).copied().unwrap_or_default()
    }

    pub fn audio_clip_lane(&self, clip: filmcraft_project::ClipId) -> AudioClipLane {
        self.audio_clip_lanes.get(&clip.0).copied().unwrap_or_default()
    }
}

/// How the user set the Timeline up, whatever the project: kept in [`TimelineSetup::FILE`] beside the preferences, so it
/// comes back at the next start. A sequence's own zoom, scroll and track heights are saved with its project; the heights
/// here are the last used, which a sequence without its own opens with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TimelineSetup {
    pub split: f32,
    pub header_width: f32,
    pub video_track_height: f32,
    pub audio_track_height: f32,
    pub show_thumbnails: bool,
    pub thumbnail_mode: craft::timeline::ui::ThumbnailMode,
    pub show_waveforms: bool,
    pub show_video_names: bool,
    pub show_audio_names: bool,
    pub dynamic_waveforms: bool,
}

impl Default for TimelineSetup {
    fn default() -> Self {
        Self::of(&TimelineView::default(), &Default::default())
    }
}

impl TimelineSetup {
    pub const FILE: &str = "timeline.json";

    pub fn of(v: &TimelineView, extras: &crate::panels::menu_commands::Extras) -> Self {
        Self {
            split: v.split,
            header_width: v.header_w,
            video_track_height: v.video_track_h,
            audio_track_height: v.audio_track_h,
            show_thumbnails: v.show_thumbnails,
            thumbnail_mode: v.thumbnail_mode,
            show_waveforms: v.show_waveforms,
            show_video_names: v.show_video_names,
            show_audio_names: v.show_audio_names,
            dynamic_waveforms: extras.dynamic_waveforms,
        }
    }

    pub fn show(&self, v: &mut TimelineView, extras: &mut crate::panels::menu_commands::Extras) {
        (v.split, v.header_w) = (self.split, self.header_width);
        (v.video_track_h, v.audio_track_h) = (self.video_track_height, self.audio_track_height);
        (v.show_thumbnails, v.thumbnail_mode, v.show_waveforms) = (self.show_thumbnails, self.thumbnail_mode, self.show_waveforms);
        (v.show_video_names, v.show_audio_names) = (self.show_video_names, self.show_audio_names);
        extras.dynamic_waveforms = self.dynamic_waveforms;
    }

    /// The setup in `path`, the default when there is none. The file is not trusted: a number out of range is brought
    /// into it, and a file that does not read gives the default.
    pub fn load(path: &std::path::Path) -> Self {
        // the heights the track height commands keep to
        use crate::panels::keyboard::{MAX_TRACK_H, MIN_TRACK_H};
        let read: Self = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let d = Self::default();
        let within = |x: f32, or: f32, lo: f32, hi: f32| if x.is_finite() { x.clamp(lo, hi) } else { or };
        Self {
            split: within(read.split, d.split, 0.05, 0.95),
            header_width: within(read.header_width, d.header_width, 120.0, 800.0),
            video_track_height: within(read.video_track_height, d.video_track_height, MIN_TRACK_H, MAX_TRACK_H),
            audio_track_height: within(read.audio_track_height, d.audio_track_height, MIN_TRACK_H, MAX_TRACK_H),
            ..read
        }
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, path)
    }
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
            fit_empty: None,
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
            video_clip_lanes: Default::default(),
            audio_clip_lanes: Default::default(),
            clip_lanes_epoch: None,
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

/// Centering Grid pattern: the lines drawn over the picture to help place a subject.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CenterGridPattern {
    /// Rule of thirds plus the centre cross.
    #[default]
    Thirds,
    /// Only the centre cross.
    Cross,
    /// Golden-ratio lines plus the centre cross.
    GoldenRatio,
    /// Both corner-to-corner diagonals plus the centre cross.
    Diagonals,
}

impl CenterGridPattern {
    pub const ALL: [CenterGridPattern; 4] = [CenterGridPattern::Thirds, CenterGridPattern::Cross, CenterGridPattern::GoldenRatio, CenterGridPattern::Diagonals];
    pub fn label(self) -> &'static str {
        match self {
            CenterGridPattern::Thirds => "Rule of Thirds",
            CenterGridPattern::Cross => "Centre Cross",
            CenterGridPattern::GoldenRatio => "Golden Ratio",
            CenterGridPattern::Diagonals => "Diagonals",
        }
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
    pub cpu_preview: craft_preview_policy::Mode,
    /// Magnification: None = Fit, else the zoom factor (1.0 = 100%: one frame pixel per screen pixel).
    pub zoom: Option<f32>,
    /// Pan offset of a magnified picture from the centre (points).
    pub pan: [f32; 2],
    /// The part of the clip or sequence the time ruler under the picture shows, as fractions of its
    /// length (start, end), set with the zoom bar under the ruler; None = all of it.
    pub time_zoom: Option<[f64; 2]>,
    pub safe_margins: bool,
    /// Centering Grid: rule-of-thirds lines and a centre cross over the picture help place a
    /// subject in the middle (or on a third) of the frame.
    pub center_grid: bool,
    /// Centering Grid pattern (rule of thirds, centre cross, golden ratio or diagonals).
    pub center_grid_pattern: CenterGridPattern,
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
            cpu_preview: Default::default(),
            zoom: None,
            pan: [0.0, 0.0],
            time_zoom: None,
            safe_margins: false,
            center_grid: false,
            center_grid_pattern: CenterGridPattern::Thirds,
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
    pub(crate) last_picture: Option<(i64, u64)>,
    pub(crate) editing_picture: bool,
    /// The picture's zoom and pan.
    pub view: craft::ui::dialog::FullWindowView,
    /// The In/Out range drag in progress.
    pub range: Option<RangeDraft>,
    /// The Source monitor's drag tool.
    pub drag_tool: crate::panels::source_drag::SourceDragTool,
    /// The Hand tool while the Hand tool is the active tool.
    pub hand_tool: Option<craft::ui::canvas::HandTool>,
    /// The marker whose menu is open on the ruler, and where the menu hangs: the strip reports the request in one
    /// pass only, and the menu shows each pass until it closes.
    pub marker_menu: Option<(u64, craft::ui::contract::overlay::Anchor)>,
}

/// One connected display offered by Full Screen on Monitor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MonitorChoice {
    /// The display's index in the connected-monitors order (`ViewportCommand::SetMonitor`).
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub primary: bool,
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

/// The Color Matte form an armed eyedropper fills: the form's command, the document it was armed in (a pick of a
/// replaced project does not sample) and whether Pick center color asked for the middle of the picture.
#[derive(Clone, Debug, PartialEq)]
pub struct MatteEyedropper {
    pub command: String,
    pub document_epoch: u64,
    pub center: bool,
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
    #[serde(skip)]
    pub marker_properties: Option<crate::panels::marker_properties::Held>,
    /// The saved code of the interface language (`i18n::LANGUAGES`).
    #[serde(default)]
    pub language: String,
    /// Add Tracks dialog draft.
    // Kept for readers not yet migrated: UiState::add_tracks; remove when they migrate
    #[serde(default)]
    pub add_tracks: AddTracksDraft,
    /// Audio Gain dialog draft (mode, dB values).
    // Kept for readers not yet migrated: UiState::audio_gain; remove when they migrate
    #[serde(default)]
    pub audio_gain: AudioGainDraft,
    /// Edit / Clip / File menu dialog (Paste Attributes, Make Subclip, Frame Hold Options, …;
    /// open when Some). See `panels::clip_dialogs`.
    // Kept for readers not yet migrated: UiState::clip_dialog; remove when they migrate
    #[serde(default)]
    pub clip_dialog: Option<ClipDialogDraft>,
    /// Create Proxies dialog (open when Some).
    // Kept for readers not yet migrated: UiState::create_proxies; remove when they migrate
    #[serde(default)]
    pub create_proxies: Option<ProxyDraft>,
    /// Delete Tracks dialog draft.
    // Kept for readers not yet migrated: UiState::delete_tracks; remove when they migrate
    #[serde(default)]
    pub delete_tracks: DeleteTracksDraft,
    /// Edit Cameras dialog (open when Some).
    // Kept for readers not yet migrated: UiState::edit_cameras; remove when they migrate
    #[serde(default)]
    pub edit_cameras: Option<EditCamerasDraft>,
    /// Expanded bins in the project list view.
    // Kept for readers not yet migrated: UiState::expanded_bins; remove when they migrate
    pub expanded_bins: Vec<u64>,
    /// Link Media dialog (open when Some).
    // Kept for readers not yet migrated: UiState::link_media; remove when they migrate
    #[serde(default)]
    pub link_media: Option<LinkMediaDraft>,
    /// Make Offline dialog: Some(delete files?) while open.
    // Kept for readers not yet migrated: UiState::make_offline; remove when they migrate
    #[serde(default)]
    pub make_offline: Option<bool>,
    /// Free-draw (pen) mask being placed on the Program monitor (Effect Controls ▸ pen icon).
    // Kept for readers not yet migrated: UiState::mask_pen; remove when they migrate
    #[serde(default)]
    pub mask_pen: Option<MaskPenDraft>,
    /// Project Manager dialog (open when Some).
    // Kept for readers not yet migrated: UiState::project_manager; remove when they migrate
    #[serde(default)]
    pub project_manager: Option<ProjectManagerDraft>,
    // Kept for readers not yet migrated: UiState::project_search; remove when they migrate
    pub project_search: String,
    /// Effect presets: the preset being renamed / the Save Preset dialog (open when Some).
    // Kept for readers not yet migrated: UiState::save_preset; remove when they migrate
    #[serde(default)]
    pub save_preset: Option<SavePresetDraft>,
    /// Sequence Settings dialog draft.
    // Kept for readers not yet migrated: UiState::sequence_settings; remove when they migrate
    #[serde(default)]
    pub sequence_settings: SequenceSettingsDraft,
    /// Color Grading scopes visible in the Program monitor area.
    // Kept for readers not yet migrated: UiState::show_scopes; remove when they migrate
    pub show_scopes: bool,
    /// Synchronize / Merge Clips / Create Multi-Camera Source Sequence dialog (open when Some).
    // Kept for readers not yet migrated: UiState::sync_dialog; remove when they migrate
    #[serde(default)]
    pub sync_dialog: Option<SyncDraft>,
    /// The speech model download asked for by Transcribe without the model (G19), shown in the Text panel's Transcript
    /// tab. Its job id is not serialized: it lives only in this run.
    #[serde(default)]
    pub speech_download: Option<SpeechDownload>,
    /// Open Text Properties dialog (the wrench in the Properties panel's Text section).
    // Kept for readers not yet migrated: UiState::text_props_dialog; remove when they migrate
    #[serde(default)]
    pub text_props_dialog: Option<TextPropsDialog>,
    /// Set Transition Duration dialog draft (double-click a transition).
    // Kept for readers not yet migrated: UiState::transition_duration; remove when they migrate
    #[serde(default)]
    pub transition_duration: TransitionDurationDraft,
    pub tool: Tool,
    /// The Tools rail's remembered state.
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
    /// Essential Sound's preset picker (view, zoom, toggled groups, filter); session state, not saved.
    // Session state like the other preset pickers, so no saved key is added.
    #[serde(skip)]
    pub essential_sound_presets: craft::ui::patterns::presets::PresetState<String>,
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
    /// What the last caption import skipped or changed (`captions.import`'s `warnings`; with an
    /// empty `path`, several files' warnings, each naming its file), shown
    /// until closed ([`crate::panels::caption_import::show_warnings`]). Not restored.
    #[serde(skip_deserializing)]
    pub caption_import_warnings: Option<crate::panels::caption_import::ImportWarnings>,
    /// What the last caption export could not write as it is (`captions.export`'s `warnings`),
    /// shown until closed ([`crate::panels::caption_export::show_warnings`]). Not restored.
    #[serde(skip_deserializing)]
    pub caption_export_warnings: Option<crate::panels::caption_export::ExportWarnings>,
    /// The colour parameter an armed eyedropper will fill with the next pixel clicked in the Program
    /// monitor (Esc or a click elsewhere disarms it). Never saved.
    #[serde(skip)]
    pub eyedropper: Option<Eyedropper>,
    /// The Color Matte form an armed eyedropper will fill; never set together with `eyedropper`. Never saved.
    #[serde(skip)]
    pub matte_eyedropper: Option<MatteEyedropper>,
    /// What the last Color Matte pick ended with, until its dialog takes it. Never saved.
    #[serde(skip)]
    pub matte_outcome: Option<crate::panels::eyedropper::MatteOutcome>,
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
    /// Text panel: active tab ("Transcript" / "Captions" / "Graphics" / "Search").
    #[serde(default = "captions_tab")]
    pub text_tab: String,
    /// Script panel: selected document, lined rows, take and in-progress text edits.
    #[serde(default)]
    pub script: crate::panels::script::ScriptUi,
    /// Text panel: caption search filter.
    #[serde(default)]
    pub caption_search: String,
    /// Text panel ▸ Transcript: selected words of the sequence transcript (anchor, end; indices as
    /// `transcript.inspect` lists them).
    #[serde(default)]
    pub transcript_sel: Option<(usize, usize)>,
    /// The document (`Session::document_epoch`) and sequence `transcript_sel` indexes words of: another sequence
    /// shown drops it (`text::transcript::selection`).
    #[serde(skip)]
    pub transcript_sel_of: Option<(u64, Option<filmcraft_project::ItemId>)>,
    /// Effect Controls: the keyframe drag in progress, as a time offset.
    #[serde(skip)]
    pub key_drag: filmcraft_time::Tick,
    /// Effect Controls: the graph editor's value range per panel.
    #[serde(skip)]
    pub graph_ranges: std::collections::HashMap<String, craft::timeline::ui::GraphRange>,
    /// Effect Controls: the keyframe area's zoom; `None` shows the whole clip.
    #[serde(skip)]
    pub keyframe_zoom: Option<crate::panels::effect_controls::zoom::KeyframeZoom>,
    /// Effect Controls: the mask path's selected vertices.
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
    /// Text panel ▸ Search: the project-wide source transcript query.
    #[serde(default)]
    pub project_transcript_query: String,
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
    /// Audio Track Mixer ▸ Show/Hide Tracks: the popover is open.
    #[serde(skip)]
    pub mixer_show_hide_open: bool,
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
    /// Transcript export dialog's remembered choices.
    #[serde(default)]
    pub transcript_export: TranscriptExportChoice,
    /// On-monitor text editing (Type tool / double-click on a text layer).
    #[serde(default)]
    pub gfx_edit: Option<GfxEdit>,
    /// Multi-Camera Record On/Off (key 0): playing in the Multi-Camera view records cuts.
    #[serde(default = "yes")]
    pub multicam_record: bool,
    /// The monitors' transient view state, Source then Program.
    #[serde(skip)]
    pub monitors: [MonitorRuntime; 2],
    /// Which monitor the open New Guide or Manage Guides dialog acts on.
    #[serde(skip)]
    pub guide_dialog: Option<crate::panels::monitor::Which>,
    /// M3.11 menu items: their dialog, Dynamic Audio Waveforms, the Media Browser selection. See
    /// `panels::menu_commands`.
    #[serde(default)]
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
    /// The caret stands at the end of the line before a soft wrap (upstream), not at the start of the next.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upstream: bool,
    /// Stable layer uid (`0` = the project layer has none).
    #[serde(default)]
    pub uid: u64,
    /// Compact identity of a uid-less layer, so the edit target follows its layer through a
    /// reorder, a deletion below it, or undo/redo instead of editing whatever moves into the
    /// numeric index.
    #[serde(default)]
    pub fingerprint: u64,
    /// The panel last accepted while the session runs.
    #[serde(skip)]
    pub panel: Option<crate::dock::PanelKind>,
    /// The editor takes the keyboard focus in its next pass, once: set when a session starts.
    #[serde(skip)]
    pub focus: bool,
    /// How many passes have asked for that focus.
    #[serde(skip)]
    pub focus_passes: u8,
    /// The document (`Session::document_epoch`) the session edits: another project opened ends it, even one with the
    /// same clip and layer ids.
    #[serde(skip)]
    pub epoch: Option<u64>,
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
            language: "en".to_owned(),
            // Kept for the readers listed at these fields; remove when they migrate
            add_tracks: AddTracksDraft::default(),
            audio_gain: AudioGainDraft::default(),
            clip_dialog: None,
            create_proxies: None,
            delete_tracks: DeleteTracksDraft::default(),
            edit_cameras: None,
            expanded_bins: vec![],
            link_media: None,
            make_offline: None,
            mask_pen: None,
            project_manager: None,
            project_search: String::new(),
            save_preset: None,
            sequence_settings: SequenceSettingsDraft::default(),
            show_scopes: false,
            sync_dialog: None,
            speech_download: None,
            text_props_dialog: None,
            transition_duration: TransitionDurationDraft::default(),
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
            essential_sound_presets: Default::default(),
            effect_controls_split: 0.0,
            show_menu_bar: true,
            show_header: true,
            show_status_bar: true,
            dark: true,
            status: String::new(),
            failed_link: None,
            caption_import_warnings: None,
            caption_export_warnings: None,
            eyedropper: None,
            matte_eyedropper: None,
            matte_outcome: None,
            keyframe_selection: Vec::new(),
            essential_sound_tab: "Edit".into(),
            tts: Default::default(),
            export: Default::default(),
            text_tab: captions_tab(),
            script: Default::default(),
            caption_search: String::new(),
            transcript_sel: None,
            transcript_sel_of: None,
            key_drag: filmcraft_time::Tick::ZERO,
            graph_ranges: Default::default(),
            keyframe_zoom: None,
            mask_vertices: Default::default(),
            lumetri: LumetriView::default(),
            caption_track: None,
            caption_followed: None,
            graphics_search: String::new(),
            transcript_search: String::new(),
            project_transcript_query: String::new(),
            play_after_render: true,
            mixer_fx_open: false,
            mixer_hidden: Vec::new(),
            mixer_show_hide_open: false,
            mixer_meter_input_only: false,
            clip_mixer_keyframes: Vec::new(),
            settings: None,
            caption_export_format: None,
            transcript_export: TranscriptExportChoice::default(),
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

/// An open Edit / Clip / File menu dialog: the engine command it runs on OK and the parameters
/// being edited (the same JSON the command takes, so agents can fill it with `ui.set`).
// Kept for readers not yet migrated: state::ClipDialogDraft; remove when they migrate
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClipDialogDraft {
    pub command: String,
    pub params: serde_json::Value,
    /// Extra data shown by the dialog (effect names, channel count, …); not sent.
    #[serde(default)]
    pub info: serde_json::Value,
    #[serde(default)]
    pub error: String,
}

/// Save Preset dialog (Effect Controls ▸ right-click an effect ▸ Save Preset…).
// Kept for readers not yet migrated: state::SavePresetDraft; remove when they migrate
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavePresetDraft {
    pub clip: u64,
    pub effects: Vec<usize>,
    pub name: String,
    pub description: String,
    /// "scale" | "anchorIn" | "anchorOut" | "none"
    pub keyframes: String,
}

/// The Sequence Settings dialog (Sequence ▸ Sequence Settings…), filled from the active sequence
/// when it opens (`panels::sequence_settings::open`). `tab`: `general`, `color` or `vr`; the
/// timebase is `fps_num`/`fps_den`; `mix`: `Stereo`, `Mono`, `5.1` or `Adaptive`; `working_space`:
/// a [`filmcraft_color::WorkingSpace`] id. `scale_motion` is "Scale motion effects proportionally
/// when changing frame size", on by default as in Premiere.
// Kept for readers not yet migrated: state::SequenceSettingsDraft; remove when they migrate
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SequenceSettingsDraft {
    pub tab: String,
    /// The sequence's name (its Project panel item); a blank name keeps the current one.
    pub name: String,
    /// File ▸ New ▸ Sequence…: the dialog makes a new sequence (`file.newSequence`) with these
    /// settings and `video_tracks` / `audio_tracks` tracks, instead of changing the active one.
    pub new_sequence: bool,
    /// New Sequence: the bin the Project panel was showing, which the new sequence lands in.
    pub bin: Option<u64>,
    pub video_tracks: u32,
    pub audio_tracks: u32,
    pub fps_num: i64,
    pub fps_den: i64,
    pub width: u32,
    pub height: u32,
    pub scale_motion: bool,
    pub drop_frame: bool,
    /// Video Display Format: Timecode, Feet + Frames 35mm / 16mm or Frames.
    pub display: filmcraft_time::TimeDisplay,
    pub mix: String,
    pub sample_rate: u32,
    pub max_render_quality: bool,
    pub working_space: String,
    pub wide_gamut: bool,
    pub auto_tone_map: bool,
    /// A [`filmcraft_color::HlgSdr`] id.
    pub hlg_sdr: String,
}

// Kept for readers not yet migrated: state::SequenceSettingsDraft; remove when they migrate
impl Default for SequenceSettingsDraft {
    fn default() -> Self {
        Self {
            tab: "general".into(),
            name: String::new(),
            new_sequence: false,
            bin: None,
            video_tracks: 3,
            audio_tracks: 3,
            fps_num: 24_000,
            fps_den: 1001,
            width: 1920,
            height: 1080,
            scale_motion: true,
            drop_frame: false,
            display: filmcraft_time::TimeDisplay::Timecode,
            mix: "Stereo".into(),
            sample_rate: 48_000,
            max_render_quality: false,
            working_space: "rec709".into(),
            wide_gamut: false,
            auto_tone_map: true,
            hlg_sdr: "ootf".into(),
        }
    }
}

/// Clip ▸ Synchronize…, Merge Clips… and Create Multi-Camera Source Sequence… share one draft;
/// `kind` says which dialog it is (`synchronize`, `merge`, `multicam`).
// Kept for readers not yet migrated: state::SyncDraft; remove when they migrate
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncDraft {
    pub kind: String,
    /// Project items (Merge Clips, Create Multi-Camera).
    pub items: Vec<u64>,
    pub name: String,
    /// `in` | `out` | `timecode` | `marker` | `audio`
    pub method: String,
    pub ignore_hours: bool,
    /// Clip marker name to sync on (empty = the first marker).
    pub marker: String,
    /// Frames added to every clip but the reference.
    pub offset: i64,
    /// Synchronize: reference track (`V1`, `A2`…; empty = the lowest track).
    pub track: String,
    /// Create Multi-Camera: `camera1` | `all` | `switch`.
    pub audio: String,
    /// Create Multi-Camera: `clip` | `track` | `metadata`.
    pub camera_names: String,
    pub processed_bin: bool,
    /// Merge Clips: drop the video clip's own audio.
    pub remove_video_audio: bool,
    pub message: String,
}

// Kept for readers not yet migrated: state::SyncDraft; remove when they migrate
impl Default for SyncDraft {
    fn default() -> Self {
        Self {
            kind: "synchronize".into(),
            items: vec![],
            name: String::new(),
            method: "audio".into(),
            ignore_hours: false,
            marker: String::new(),
            offset: 0,
            track: String::new(),
            audio: "camera1".into(),
            camera_names: "clip".into(),
            processed_bin: true,
            remove_video_audio: false,
            message: String::new(),
        }
    }
}

/// Draft of the Text Properties dialog of a text layer: its type (point text, or paragraph text
/// wrapped in a box) and text styling.
// Kept for readers not yet migrated: state::TextPropsDialog; remove when they migrate
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextPropsDialog {
    pub clip: u64,
    pub layer: usize,
    pub paragraph: bool,
    /// Vertical text is always point text.
    pub vertical: bool,
    pub ligatures: bool,
    /// Ligatures when the dialog opened.
    pub ligatures_was: bool,
}

/// The Set Transition Duration dialog (double-click a transition in the Timeline): which
/// transition, and its duration in frames.
// Kept for readers not yet migrated: state::TransitionDurationDraft; remove when they migrate
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransitionDurationDraft {
    pub transition: u64,
    pub frames: i64,
}

/// File ▸ Link Media… (shown automatically when a project opens with missing media).
// Kept for readers not yet migrated: state::LinkMediaDraft; remove when they migrate
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkMediaDraft {
    /// Selected row (index into the missing list).
    pub row: usize,
    pub file_name: bool,
    pub extension: bool,
    pub clip_id: bool,
    pub duration: bool,
    pub media_start: bool,
    pub metadata: bool,
    pub align_timecode: bool,
    pub relink_others: bool,
    /// Search: folder and "Display only exact name matches".
    pub folder: String,
    pub exact_name: bool,
    /// Search results for the selected row: (path, ok, identity match, problems).
    pub candidates: Vec<(String, bool, Option<bool>, String)>,
    pub candidate: Option<usize>,
    /// Rows the user set offline in this session of the dialog (item ids).
    pub skipped: Vec<u64>,
    pub message: String,
    pub pending_script_mark_relink: Option<serde_json::Value>,
}

// Kept for readers not yet migrated: state::LinkMediaDraft; remove when they migrate
impl Default for LinkMediaDraft {
    fn default() -> Self {
        Self {
            row: 0,
            file_name: true,
            extension: true,
            clip_id: true,
            duration: true,
            media_start: false,
            metadata: true,
            align_timecode: false,
            relink_others: true,
            folder: String::new(),
            exact_name: true,
            candidates: vec![],
            candidate: None,
            skipped: vec![],
            message: String::new(),
            pending_script_mark_relink: None,
        }
    }
}

/// File ▸ Project Manager….
// Kept for readers not yet migrated: state::ProjectManagerDraft; remove when they migrate
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectManagerDraft {
    pub sequences: Vec<u64>,
    /// "collect" | "consolidate"
    pub mode: String,
    pub preset: String,
    pub exclude_unused: bool,
    pub handles: u32,
    pub include_proxies: bool,
    pub include_previews: bool,
    pub destination: String,
    /// Last dry-run estimate: (original bytes, resulting bytes, files).
    pub estimate: Option<(u64, u64, usize)>,
    pub message: String,
}

// Kept for readers not yet migrated: state::ProjectManagerDraft; remove when they migrate
impl Default for ProjectManagerDraft {
    fn default() -> Self {
        Self {
            sequences: vec![],
            mode: "collect".into(),
            preset: "prores_lt".into(),
            exclude_unused: true,
            handles: 30,
            include_proxies: true,
            include_previews: false,
            destination: String::new(),
            estimate: None,
            message: String::new(),
        }
    }
}

/// Clip ▸ Proxy ▸ Create Proxies….
// Kept for readers not yet migrated: state::ProxyDraft; remove when they migrate
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyDraft {
    pub items: Vec<u64>,
    pub preset: String,
    /// Empty = a Proxies folder next to the original media.
    pub destination: String,
}

/// A pen mask in progress: vertices placed so far, in clip pixels (`[x, y, tangent x, tangent y]`).
// Kept for readers not yet migrated: state::MaskPenDraft; remove when they migrate
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MaskPenDraft {
    pub clip: u64,
    pub effect: usize,
    pub points: Vec<[f64; 4]>,
}

/// The Edit Cameras dialog: camera names and on/off per angle of a multi-camera source.
// Kept for readers not yet migrated: state::EditCamerasDraft; remove when they migrate
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditCamerasDraft {
    pub sequence: u64,
    pub names: Vec<String>,
    pub enabled: Vec<bool>,
}

/// The Add Tracks dialog (Sequence ▸ Add Tracks…): for video, audio and audio submix tracks, how
/// many to add and where (`*_after`: how many tracks of the kind come before the new ones; 0 is
/// "Before First Track"), and the type of the audio and submix tracks (`standard` / `stereo`,
/// `5.1`, `adaptive`, `mono`). Premiere's defaults: one video track and one audio track after the
/// last ones, no submix track.
// Kept for readers not yet migrated: state::AddTracksDraft; remove when they migrate
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AddTracksDraft {
    pub video: u32,
    pub video_after: usize,
    pub audio: u32,
    pub audio_after: usize,
    pub audio_type: String,
    pub submix: u32,
    pub submix_after: usize,
    pub submix_type: String,
}

// Kept for readers not yet migrated: state::AddTracksDraft; remove when they migrate
impl Default for AddTracksDraft {
    fn default() -> Self {
        Self { video: 1, video_after: 0, audio: 1, audio_after: 0, audio_type: "standard".into(), submix: 0, submix_after: 0, submix_type: "stereo".into() }
    }
}

/// The speech model download (G19): the model, the running download job, and the transcription to run once it is
/// there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeechDownload {
    pub model: String,
    #[serde(skip)]
    pub job: Option<u64>,
    pub then_command: String,
    pub then_params: serde_json::Value,
    pub error: String,
    /// `error` is a failed download (worth retrying), not a refusal such as a build without downloads.
    pub failed: bool,
    /// The session's `document_epoch` when Transcribe was asked for: the transcription is not run in a project opened
    /// since.
    pub epoch: u64,
    /// Another download of the model was running or stopping at the last poll: Download waits.
    #[serde(skip)]
    pub waited: bool,
    /// That wait has ended: the notice says Download is available again, until it starts.
    #[serde(skip)]
    pub ready: bool,
    /// Download (or Try Again) was pressed in this pass; the poll after the panels starts it.
    #[serde(skip)]
    pub start: bool,
    /// Cancel was pressed in this pass; the poll after the panels stops the download and closes the notice.
    #[serde(skip)]
    pub cancel: bool,
}

/// The Audio Gain dialog (Clip ▸ Audio Gain…, G).
// Kept for readers not yet migrated: state::AudioGainDraft; remove when they migrate
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioGainDraft {
    /// "set" | "adjust" | "normalizeMax" | "normalizeAll"
    pub mode: String,
    pub set_db: f64,
    pub adjust_db: f64,
    pub max_peak_db: f64,
    pub all_peaks_db: f64,
}

/// The Delete Tracks dialog (Sequence ▸ Delete Tracks…): per kind, whether to delete and which
/// track (`"empty"` = All Empty Tracks, or a track name such as `"V2"` / `"C2"`).
// Kept for readers not yet migrated: state::DeleteTracksDraft; remove when they migrate
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeleteTracksDraft {
    pub video: bool,
    pub video_target: String,
    pub audio: bool,
    pub audio_target: String,
    pub captions: bool,
    pub captions_target: String,
}

// Kept for readers not yet migrated: state::DeleteTracksDraft; remove when they migrate
impl Default for DeleteTracksDraft {
    fn default() -> Self {
        Self { video: false, video_target: "empty".into(), audio: false, audio_target: "empty".into(), captions: false, captions_target: "empty".into() }
    }
}

/// The transcript export dialog's last format and label choices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscriptExportChoice {
    pub format: Option<String>,
    pub timecodes: bool,
    pub speakers: bool,
}

impl Default for TranscriptExportChoice {
    fn default() -> Self {
        Self { format: None, timecodes: false, speakers: true }
    }
}
