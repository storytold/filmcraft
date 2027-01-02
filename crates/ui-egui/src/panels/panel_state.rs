//! Frontend state of the Video Scopes, Timecode, Events, Progress and Reference Monitor panels
//! (`UiState::panels`). Plain serde, so agents read it with `ui.inspect` (`ui.panels`) and change
//! it with `ui.set {"panels": {"scopes": {...}, "timecode": {...}, ...}}` (fields merged).

use craft::ui::list::EventLevel;
use filmcraft_engine::panels::Level;
use filmcraft_scopes::{Brightness, ColorSpace, ParadeType, Scale, ScopeKind, Targets, WaveformType};
use filmcraft_time::TimeDisplay;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PanelsState {
    pub scopes: ScopesState,
    pub timecode: TimecodeState,
    pub reference: ReferenceState,
    pub events: EventsState,
    pub progress: ProgressState,
    /// Preferred selection for Metadata and Info; inspector focus does not replace it.
    pub inspector_source: InspectorSource,
}

/// The last selection panel used by the item inspectors. Only the source is retained, so
/// project changes, deletion and deselection always resolve against the current selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InspectorSource {
    #[default]
    Project,
    Timeline,
}

/// Video Scopes settings (the wrench / right-click menu and the footer).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ScopesState {
    /// The scopes shown, in layout order.
    pub shown: Vec<ScopeKind>,
    pub waveform_type: WaveformType,
    pub parade_type: ParadeType,
    pub color_space: ColorSpace,
    pub brightness: Brightness,
    /// The bit-depth dropdown: 8 Bit, Float or HDR.
    pub scale: Scale,
    /// Clamp Signal.
    pub clamp: bool,
    /// YUV vectorscope targets (75 % / 100 %).
    pub targets: Targets,
    /// The preset last applied ("" = custom).
    pub preset: String,
}

impl Default for ScopesState {
    fn default() -> Self {
        ScopesState {
            shown: vec![ScopeKind::Parade],
            waveform_type: WaveformType::Rgb,
            parade_type: ParadeType::Rgb,
            color_space: ColorSpace::Auto,
            brightness: Brightness::Normal,
            scale: Scale::Bits8,
            clamp: true,
            targets: Targets::Percent75,
            preset: String::new(),
        }
    }
}

/// A scopes layout preset: (name, scopes, waveform type, parade type, scale, clamp).
pub type ScopePreset = (&'static str, &'static [ScopeKind], WaveformType, ParadeType, Scale, bool);

/// The Presets submenu (our own names).
pub const SCOPE_PRESETS: [ScopePreset; 8] = {
    use ScopeKind::*;
    [
        ("Waveform (RGB)", &[Waveform], WaveformType::Rgb, ParadeType::Rgb, Scale::Bits8, true),
        ("Waveform (Luma)", &[Waveform], WaveformType::Luma, ParadeType::Rgb, Scale::Bits8, true),
        ("Parade (RGB)", &[Parade], WaveformType::Rgb, ParadeType::Rgb, Scale::Bits8, true),
        ("Vectorscope (YUV)", &[VectorscopeYuv], WaveformType::Rgb, ParadeType::Rgb, Scale::Bits8, true),
        ("Vectorscope + Waveform YC", &[VectorscopeYuv, Waveform], WaveformType::Yc, ParadeType::Rgb, Scale::Bits8, true),
        ("Four Scopes (YUV, float, no clamp)", &[VectorscopeYuv, Histogram, Parade, Waveform], WaveformType::Yc, ParadeType::Yuv, Scale::Float, false),
        ("Four Scopes (RGB, 8 bit)", &[VectorscopeYuv, Histogram, Parade, Waveform], WaveformType::Rgb, ParadeType::Rgb, Scale::Bits8, true),
        ("HLS Vectorscope + Histogram", &[VectorscopeHls, Histogram], WaveformType::Rgb, ParadeType::Rgb, Scale::Bits8, true),
    ]
};

impl ScopesState {
    pub fn apply_preset(&mut self, name: &str) -> bool {
        let Some(p) = SCOPE_PRESETS.iter().find(|p| p.0.eq_ignore_ascii_case(name)) else { return false };
        self.shown = p.1.to_vec();
        self.waveform_type = p.2;
        self.parade_type = p.3;
        self.scale = p.4;
        self.clamp = p.5;
        self.preset = p.0.to_string();
        true
    }
    /// Show or hide a scope (the last one cannot be hidden).
    pub fn toggle(&mut self, k: ScopeKind) {
        if let Some(i) = self.shown.iter().position(|x| *x == k) {
            if self.shown.len() > 1 {
                self.shown.remove(i);
            }
        } else {
            // keep the menu's order
            self.shown.push(k);
            self.shown.sort_by_key(|x| ScopeKind::ALL.iter().position(|a| a == x));
        }
        self.preset.clear();
    }
}

/// What a Timecode panel row measures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TcMode {
    /// The playhead (sequence time / source clip time).
    #[default]
    Current,
    /// The media timecode of the clip under the playhead (topmost video clip; the file's own
    /// timecode for the Source monitor).
    Media,
    /// The sequence's / clip's duration.
    Duration,
    /// In to Out duration (the whole duration when no marks).
    InOut,
    /// From the playhead to the end (or to the Out point).
    Remaining,
}

/// Which monitor a Timecode row follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TcSource {
    /// The Source monitor when it has focus, else the Program / Timeline.
    #[default]
    Active,
    Program,
    Source,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TimecodeRow {
    pub source: TcSource,
    pub mode: TcMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<TimeDisplay>,
}

impl From<TcMode> for craft::timeline::ui::TimecodeRowKind {
    fn from(value: TcMode) -> Self {
        match value {
            TcMode::Current => Self::CurrentTime,
            TcMode::Media => Self::MediaTime,
            TcMode::Duration => Self::Duration,
            TcMode::InOut => Self::InOutDuration,
            TcMode::Remaining => Self::Remaining,
        }
    }
}

impl From<craft::timeline::ui::TimecodeRowKind> for TcMode {
    fn from(value: craft::timeline::ui::TimecodeRowKind) -> Self {
        use craft::timeline::ui::TimecodeRowKind;
        match value {
            TimecodeRowKind::CurrentTime => Self::Current,
            TimecodeRowKind::MediaTime => Self::Media,
            TimecodeRowKind::Duration => Self::Duration,
            TimecodeRowKind::InOutDuration => Self::InOut,
            TimecodeRowKind::Remaining => Self::Remaining,
            _ => Self::Current,
        }
    }
}

impl From<TcSource> for craft::timeline::ui::TimecodeSource {
    fn from(value: TcSource) -> Self {
        match value {
            TcSource::Active => Self::Active,
            TcSource::Program => Self::Program,
            TcSource::Source => Self::Source,
        }
    }
}

impl From<craft::timeline::ui::TimecodeSource> for TcSource {
    fn from(value: craft::timeline::ui::TimecodeSource) -> Self {
        use craft::timeline::ui::TimecodeSource;
        match value {
            TimecodeSource::Active => Self::Active,
            TimecodeSource::Program => Self::Program,
            TimecodeSource::Source => Self::Source,
            _ => Self::Active,
        }
    }
}

impl From<TimecodeRow> for craft::timeline::ui::TimecodeRow {
    fn from(row: TimecodeRow) -> Self {
        Self::new(row.mode.into()).source(row.source.into()).display(row.display)
    }
}

impl From<craft::timeline::ui::TimecodeRow> for TimecodeRow {
    fn from(row: craft::timeline::ui::TimecodeRow) -> Self {
        Self { mode: row.kind.into(), source: row.source.into(), display: row.display }
    }
}

/// The Timecode panel: one large row plus optional smaller rows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TimecodeState {
    pub rows: Vec<TimecodeRow>,
    /// Show the clip / sequence name under the timecode.
    pub show_name: bool,
}

impl Default for TimecodeState {
    fn default() -> Self {
        TimecodeState { rows: vec![TimecodeRow::default()], show_name: true }
    }
}

/// What the Reference Monitor shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RefDisplay {
    #[default]
    Composite,
    /// Video Scopes of the reference frame (the panel's scope selection).
    Scopes,
}

/// The Reference Monitor: a second view of the active sequence, ganged to the Program monitor or
/// parked on its own frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReferenceState {
    /// Gang to Program Monitor: follow the playhead.
    pub ganged: bool,
    /// The reference time (ticks) when not ganged.
    pub time: i64,
    pub display: RefDisplay,
    /// Scopes shown in Scopes mode.
    pub scopes: Vec<ScopeKind>,
}

impl Default for ReferenceState {
    fn default() -> Self {
        ReferenceState { ganged: false, time: 0, display: RefDisplay::Composite, scopes: vec![ScopeKind::VectorscopeYuv, ScopeKind::Waveform] }
    }
}

/// The Events panel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EventsState {
    /// Lowest level shown ("info", "warning", "error").
    pub level: String,
    /// The selected entry (details shown below the list).
    pub selected: Option<u64>,
}

/// Converts an engine log level to the list's level.
pub(crate) fn list_level(level: Level) -> EventLevel {
    match level {
        Level::Info => EventLevel::Info,
        Level::Warning => EventLevel::Warning,
        Level::Error => EventLevel::Error,
    }
}

/// Converts the saved event-level name to the list's level (the engine owns the names).
pub(crate) fn event_level(name: &str) -> EventLevel {
    list_level(Level::from_name(name).unwrap_or(Level::Info))
}

/// The saved name of a list level.
pub(crate) fn event_level_name(level: EventLevel) -> String {
    // The engine knows three levels; a list level it does not know saves as the lowest.
    let level = match level {
        EventLevel::Warning => Level::Warning,
        EventLevel::Error => Level::Error,
        _ => Level::Info,
    };
    level.label().to_ascii_lowercase()
}

/// The Progress panel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProgressState {
    /// Also list finished jobs.
    pub show_finished: bool,
    /// The header's Progress popover is open.
    #[serde(skip)]
    pub popover_open: bool,
}

impl Default for ProgressState {
    fn default() -> Self {
        ProgressState { show_finished: true, popover_open: false }
    }
}
