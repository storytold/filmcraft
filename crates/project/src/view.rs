use super::{BTreeMap, Deserialize, ItemId, Serialize, TICKS_PER_SECOND, Tick};
use std::collections::BTreeSet;

/// How a sequence is shown in the Timeline panel: its zoom, scroll position and track heights.
/// Each open sequence keeps its own (as Premiere's sequence tabs do).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SequenceView {
    /// Zoom: points per second.
    pub pps: f64,
    /// Time at the left edge, in seconds.
    pub scroll: f64,
    /// Vertical scroll of the video and audio halves, in points.
    #[serde(default)]
    pub v_scroll: f32,
    #[serde(default)]
    pub a_scroll: f32,
    pub video_track_h: f32,
    pub audio_track_h: f32,
}

impl SequenceView {
    /// The view with every number brought into a usable range, or `None` when a number is not
    /// finite. Views are read from project files, so nothing in them is trusted.
    pub fn checked(self) -> Option<SequenceView> {
        let all = [self.pps, self.scroll, self.v_scroll as f64, self.a_scroll as f64, self.video_track_h as f64, self.audio_track_h as f64];
        if all.iter().any(|x| !x.is_finite()) {
            return None;
        }
        Some(SequenceView {
            pps: self.pps.clamp(1e-3, 1e5),
            scroll: self.scroll.clamp(0.0, 1e7),
            v_scroll: self.v_scroll.clamp(0.0, 1e6),
            a_scroll: self.a_scroll.clamp(0.0, 1e6),
            video_track_h: self.video_track_h.clamp(8.0, 600.0),
            audio_track_h: self.audio_track_h.clamp(8.0, 600.0),
        })
    }
}

/// What was open when a project was saved: the Timeline's sequence tabs in order, the active one,
/// how each sequence was shown and where its playhead was. Stored beside the project in its file,
/// not in it: it is not part of the edit and never an undo step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectView {
    #[serde(default)]
    pub script_tabs: ScriptTabsView,
    #[serde(default)]
    pub open_sequences: Vec<ItemId>,
    #[serde(default)]
    pub active_sequence: Option<ItemId>,
    #[serde(default)]
    pub sequences: BTreeMap<ItemId, SequenceView>,
    /// Sequences whose first Timeline fit is still pending. Their stored track heights are
    /// intentional; zoom and horizontal scroll will be initialized by the next visible fit.
    #[serde(default, deserialize_with = "lenient_pending_fits", skip_serializing_if = "BTreeSet::is_empty")]
    pub pending_fits: BTreeSet<ItemId>,
    /// Each sequence's playhead, so a sequence reopens where it was left. Files
    /// written before it existed have none, and every playhead starts at zero as it did then.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub playheads: BTreeMap<ItemId, Tick>,
    /// Project-scoped Timeline settings, stored beside this view. A malformed or non-object
    /// `timeline_ui` block falls back to defaults without discarding tabs or playheads; valid
    /// settings are clamped before they reach controls or geometry.
    #[serde(default, deserialize_with = "lenient_timeline_ui")]
    pub timeline_ui: TimelineUiSettings,
}

fn lenient_pending_fits<'de, D>(deserializer: D) -> Result<BTreeSet<ItemId>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}
/// Open and active Lined Script tabs stored with the project view.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScriptTabsView {
    pub open: Vec<Option<ItemId>>,
    pub active: Option<ItemId>,
}

impl ScriptTabsView {
    pub fn checked(mut self, project: &super::Project) -> Self {
        let mut seen = std::collections::HashSet::new();
        self.open.retain(|tab| tab.is_none_or(|id| project.item(id).is_some_and(|item| item.as_script().is_some())) && seen.insert(*tab));
        if !self.open.contains(&self.active) {
            self.active = self.open.first().copied().flatten();
        }
        self
    }
}

/// What was open when a project was saved: the Lined Script tabs, the Timeline's sequence tabs,
/// how each sequence was shown and where its playhead was. Stored beside the project in its file,
/// not in it: it is not part of the edit and never an undo step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectView {
    #[serde(default)]
    pub script_tabs: ScriptTabsView,
    #[serde(default)]
    pub open_sequences: Vec<ItemId>,
    #[serde(default)]
    pub active_sequence: Option<ItemId>,
    #[serde(default)]
    pub sequences: BTreeMap<ItemId, SequenceView>,
    /// Sequences whose first Timeline fit is still pending. Their stored track heights are
    /// intentional; zoom and horizontal scroll will be initialized by the next visible fit.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending_fits: BTreeSet<ItemId>,
    /// Each sequence's playhead, so a sequence reopens where it was left. Files
    /// written before it existed have none, and every playhead starts at zero as it did then.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub playheads: BTreeMap<ItemId, Tick>,
    /// Project-scoped Timeline settings, stored beside this view. A malformed or non-object
    /// `timeline_ui` block falls back to defaults without discarding tabs or playheads; valid
    /// settings are clamped before they reach controls or geometry.
    #[serde(default, deserialize_with = "lenient_timeline_ui")]
    pub timeline_ui: TimelineUiSettings,
}

/// Project-scoped Timeline display and interaction settings. These are serialized beside the
/// project content, not in it. Deserialization tolerates a damaged settings block, and [`Self::checked`]
/// clamps numbers and normalizes colours before the settings reach the UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimelineUiSettings {
    /// Enables eased motion for Timeline slider interactions, including playhead-centering
    /// gravity while zooming. When disabled, centering is applied immediately.
    pub smooth_animations: bool,
    /// Inverted controls: the wheel over the tracks scrolls the Timeline the other way in time,
    /// and the wheel while grabbing the zoom slider's middle zooms the other way.
    pub inverted_controls: bool,
    /// Drag vertically from the timeline slider's middle to resize both track sections.
    pub control_tracks: bool,
    /// Allowed drag angles to either side of vertical, in degrees.
    pub control_tracks_angle_left: f32,
    pub control_tracks_angle_right: f32,
    pub playhead_side_seconds: f64,
    pub playhead_side_custom: bool,
    /// Shift-drag speed as a multiplier of the Auto sensitivity for the current view (0.25 = four
    /// times slower, 2 = twice as fast).
    pub shift_drag_speed: f64,
    pub shift_drag_custom: bool,
    /// Zooming via the zoom bar's edges keeps the playhead exactly in the middle of the view
    /// once a zoom out has brought it into view (gravity), and never lets it slip off while the
    /// user keeps nudging the edges. Escaped only by dragging the slider's middle manually.
    pub playhead_centering: bool,
    /// Hide Slider: the zoom scroll bar is gone and the tracks fill its space. Brought back by
    /// right-clicking the Timeline (Unhide Timeline Slider).
    pub zoom_bar_hidden: bool,
    /// Alternate Slider Position: the zoom bar sits at the top edge, just above the ruler,
    /// instead of at the bottom edge.
    pub alternate_slider_position: bool,
    /// Slider Minimap: clip outlines drawn on the zoom scroll bar's track (draft).
    pub slider_minimap: bool,
    /// Show Whole Timeline (the minimap's own menu): the minimap is locked to the full Timeline
    /// extent (the sequence plus its ten minute tail) so the viewport marker can travel past the
    /// last clip. Off: the map stops at the end of the sequence.
    pub show_whole_timeline: bool,
    /// Fill Clips (the minimap's own menu): minimap clips are filled in. Off: outlines only.
    pub fill_clips: bool,
    /// Position Indicator Color (the minimap's own menu): the "#rrggbb" colour of the "you are
    /// here" line on the zoom scroll bar.
    pub position_indicator_color: String,
    /// Prioritise Audio (the minimap's own menu): where an audio clip and a video clip sit at the
    /// same place, the audio shows on top of the video. Off: the video covers the audio.
    pub prioritise_audio: bool,
    /// Video / Audio / Media Offline indicator colours ("#rrggbb") of the minimap's clips.
    pub video_indicator_color: String,
    pub audio_indicator_color: String,
    pub offline_indicator_color: String,
    /// Maximum Zoom Level: the smallest number of seconds the view may show (0.1 = Closest,
    /// 0.2 = Close, 0.4 = Default, 0.8 = Far; Custom 0.05-3).
    pub max_zoom_seconds: f64,
    pub max_zoom_custom: bool,
    /// The last Custom values of each dialog slider, restored when Custom is chosen again.
    /// Files written before they existed start at the one-time Custom defaults.
    #[serde(default = "default_playhead_custom")]
    pub playhead_side_last_custom: f64,
    #[serde(default = "default_speed_custom")]
    pub shift_drag_last_custom: f64,
    #[serde(default = "default_max_zoom_custom")]
    pub max_zoom_last_custom: f64,
    /// Hide Slider (track sliders): the side track sliders are gone and the tracks fill their
    /// column. Brought back by right-clicking the Timeline (Unhide Track Slider).
    pub track_slider_hidden: bool,
    /// Ease the track sliders' double-click moves toward their destinations instead of jumping.
    pub track_slider_smooth: bool,
    /// Move the track-slider column to the left of the track headers.
    pub track_slider_alternate_position: bool,
    /// Snap the dragged track-view edge to clip boundaries when slider edges are decoupled.
    pub track_slider_snap: bool,
    /// Decouple Edges: dragging one end circle of a track slider moves only that end -- the
    /// other end stays exactly where it is instead of mirroring about the thumb's middle.
    pub track_slider_decouple: bool,
    /// Position Indicator (the minimap's own menu): the "you are here" line on the zoom scroll
    /// bar. Off: hidden.
    pub show_position_indicator: bool,
    /// Track sliders' Alternate Drag Speed: the Shift-drag sensitivity (0.5 = Slow, 1.0 =
    /// Default, the default; Custom 0.1-10).
    pub track_slider_shift_drag_speed: f64,
    /// The user has typed a Custom Alternate Drag Speed: the tick slider stays on Custom even
    /// when the number matches a preset (the main slider's `shift_drag_custom` on its end).
    pub track_slider_shift_drag_custom: bool,
    /// The last Custom Alternate Drag Speed the user typed, restored when Custom is picked
    /// again (`shift_drag_last_custom` the same way).
    pub track_slider_shift_drag_last_custom: f64,
    /// Controls (the flyouts): the input the user chose for each action, as its display text
    /// ("Ctrl + K", "Right Click"). Empty means the built-in gesture (Double Click / Triple
    /// Click / Shift + Drag / Right Click).
    pub control_center_on_playhead: String,
    pub control_explode_slider: String,
    pub control_alternate_drag_speed: String,
    pub control_settings: String,
    /// The track sliders' own Controls bindings: kept separate from the zoom bar's so naming
    /// one slider's control never rebinds the other's (Mirror Slider / Explode Slider / ...)
    /// even though both menus share the action names.
    pub track_control_mirror: String,
    pub track_control_explode: String,
    pub track_control_alternate_drag_speed: String,
    pub track_control_settings: String,
    /// Additional Timeline Controls-flyout actions. Fixed slot meanings are owned by the UI;
    /// empty strings retain each action's built-in gesture.
    #[serde(default)]
    pub timeline_control_bindings: Vec<String>,
}

fn default_playhead_custom() -> f64 {
    15.0
}

fn default_speed_custom() -> f64 {
    1.0
}

fn default_max_zoom_custom() -> f64 {
    0.4
}

impl Default for TimelineUiSettings {
    fn default() -> Self {
        Self {
            smooth_animations: false,
            inverted_controls: false,
            control_tracks: false,
            control_tracks_angle_left: 71.565_05,
            control_tracks_angle_right: 71.565_05,
            playhead_side_seconds: 10.0,
            playhead_side_custom: false,
            shift_drag_speed: 1.0,
            shift_drag_custom: false,
            playhead_centering: true,
            zoom_bar_hidden: false,
            alternate_slider_position: false,
            slider_minimap: true,
            show_whole_timeline: true,
            fill_clips: false,
            position_indicator_color: "#5895ec".to_string(),
            prioritise_audio: false,
            video_indicator_color: "#64b5f6".to_string(),
            audio_indicator_color: "#2e7d32".to_string(),
            offline_indicator_color: "#d32f2f".to_string(),
            max_zoom_seconds: 0.4,
            max_zoom_custom: false,
            playhead_side_last_custom: 15.0,
            shift_drag_last_custom: 1.0,
            max_zoom_last_custom: 0.4,
            track_slider_hidden: false,
            track_slider_smooth: false,
            track_slider_alternate_position: false,
            track_slider_snap: true,
            track_slider_decouple: true,
            show_position_indicator: true,
            track_slider_shift_drag_speed: 1.0,
            track_slider_shift_drag_custom: false,
            track_slider_shift_drag_last_custom: 1.0,
            control_center_on_playhead: String::new(),
            control_explode_slider: String::new(),
            control_alternate_drag_speed: String::new(),
            control_settings: String::new(),
            track_control_mirror: String::new(),
            track_control_explode: String::new(),
            track_control_alternate_drag_speed: String::new(),
            track_control_settings: String::new(),
            timeline_control_bindings: vec![String::new(); 14],
        }
    }
}

impl TimelineUiSettings {
    /// Validate settings read from a project file before they reach UI geometry or controls.
    ///
    /// Playhead side seconds and its last Custom value are clamped to 0.1–3600 (fallbacks 10 and
    /// 15); Shift-drag speed and its last Custom value to 0.1–50 (fallback 1); Maximum Zoom and its
    /// last Custom value to 0.05–3 seconds (fallback 0.4); and track-slider Shift-drag speed and
    /// its last Custom value to 0.1–10 (fallback 1). Non-finite values use those fallbacks, and a
    /// non-positive Maximum Zoom value uses 0.4. Track angles are clamped to 30–89 degrees. Colour
    /// fields accept six-digit `#rrggbb` values; other forms use their defaults. Control bindings are
    /// limited to 14 entries of at most 64 characters.
    pub fn checked(mut self) -> Self {
        if !self.track_slider_decouple {
            self.track_slider_snap = false;
        }
        self.timeline_control_bindings.truncate(14);
        self.timeline_control_bindings.resize(14, String::new());
        for binding in &mut self.timeline_control_bindings {
            *binding = binding.chars().take(64).collect();
        }
        self.playhead_side_seconds = if self.playhead_side_seconds.is_finite() { self.playhead_side_seconds.clamp(0.1, 3600.0) } else { 10.0 };
        self.control_tracks_angle_left = if self.control_tracks_angle_left.is_finite() { self.control_tracks_angle_left.clamp(30.0, 89.0) } else { 71.565_05 };
        self.control_tracks_angle_right =
            if self.control_tracks_angle_right.is_finite() { self.control_tracks_angle_right.clamp(30.0, 89.0) } else { 71.565_05 };
        self.shift_drag_speed = if self.shift_drag_speed.is_finite() { self.shift_drag_speed.clamp(0.1, 50.0) } else { 1.0 };
        self.playhead_side_last_custom = if self.playhead_side_last_custom.is_finite() { self.playhead_side_last_custom.clamp(0.1, 3600.0) } else { 15.0 };
        self.shift_drag_last_custom = if self.shift_drag_last_custom.is_finite() { self.shift_drag_last_custom.clamp(0.1, 50.0) } else { 1.0 };
        // a non-positive Maximum Zoom Level is "unset": the documented 0.4 s default, never the
        // clamp floor (0.05), or the fallback could no longer apply
        self.max_zoom_seconds = if self.max_zoom_seconds.is_finite() && self.max_zoom_seconds > 0.0 { self.max_zoom_seconds.clamp(0.05, 3.0) } else { 0.4 };
        self.max_zoom_last_custom =
            if self.max_zoom_last_custom.is_finite() && self.max_zoom_last_custom > 0.0 { self.max_zoom_last_custom.clamp(0.05, 3.0) } else { 0.4 };
        self.track_slider_shift_drag_speed =
            if self.track_slider_shift_drag_speed.is_finite() { self.track_slider_shift_drag_speed.clamp(0.1, 10.0) } else { 1.0 };
        // the value Custom restores must be bounded like the active one
        self.track_slider_shift_drag_last_custom =
            if self.track_slider_shift_drag_last_custom.is_finite() { self.track_slider_shift_drag_last_custom.clamp(0.1, 10.0) } else { 1.0 };
        self.position_indicator_color = normalize_project_hex_color(&self.position_indicator_color).unwrap_or_else(|| "#5895ec".to_string());
        self.video_indicator_color = normalize_project_hex_color(&self.video_indicator_color).unwrap_or_else(|| "#64b5f6".to_string());
        self.audio_indicator_color = normalize_project_hex_color(&self.audio_indicator_color).unwrap_or_else(|| "#2e7d32".to_string());
        self.offline_indicator_color = normalize_project_hex_color(&self.offline_indicator_color).unwrap_or_else(|| "#d32f2f".to_string());
        self
    }

    /// The Maximum Zoom Level in seconds: the smallest number of seconds the view may show,
    /// sanely clamped to 0.05-3 (hostile or unset values give the 0.4 s default).
    pub fn max_zoom_secs(&self) -> f64 {
        if self.max_zoom_seconds.is_finite() && self.max_zoom_seconds > 0.0 { self.max_zoom_seconds.clamp(0.05, 3.0) } else { 0.4 }
    }
}

impl ProjectView {
    /// The latest playhead a project file may ask for: ten million seconds (about 115 days), the
    /// same bound as a sequence view's scroll position. Playheads are read from project files, so
    /// nothing in them is trusted.
    pub const MAX_PLAYHEAD: Tick = Tick(10_000_000 * TICKS_PER_SECOND);
}

/// One bad value in `timeline_ui` must not throw away the whole saved view (the open tabs and
/// playheads beside it): a block that fails to deserialize falls back to the defaults, and
/// [`TimelineUiSettings::checked`] then bounds whatever survived.
fn lenient_timeline_ui<'de, D: serde::Deserializer<'de>>(d: D) -> Result<TimelineUiSettings, D::Error> {
    let value = serde_json::Value::deserialize(d).unwrap_or(serde_json::Value::Null);
    Ok(TimelineUiSettings::deserialize(value).map(|s| s.checked()).unwrap_or_default())
}

/// A colour string from a project file or the control channel, normalised to the canonical
/// `#rrggbb` form the indicator colours are stored in. `#rgb` shorthand expands; anything else
/// (empty, wrong length, non-hex) is rejected and the caller falls back to its default.
pub fn normalize_hex_color(value: &str) -> Option<String> {
    let hex = value.as_bytes().strip_prefix(b"#")?;
    match hex {
        [r, g, b] if r.is_ascii_hexdigit() && g.is_ascii_hexdigit() && b.is_ascii_hexdigit() => {
            let (r, g, b) = (char::from(*r).to_ascii_lowercase(), char::from(*g).to_ascii_lowercase(), char::from(*b).to_ascii_lowercase());
            Some(format!("#{r}{r}{g}{g}{b}{b}"))
        }
        [r, g, b, a, c, d] if [r, g, b, a, c, d].iter().all(|x| x.is_ascii_hexdigit()) => Some(value.to_ascii_lowercase()),
        _ => None,
    }
}

fn normalize_project_hex_color(value: &str) -> Option<String> {
    let hex = value.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| value.to_ascii_lowercase())
}

/// A LUT imported into the project (`lut.import`). Color Grading refers to it as `lib:<id>`.
/// Largest embedded LUT source accepted from a project or import (8 MiB).
pub const MAX_LUT_TEXT_BYTES: usize = 8 << 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectLut {
    pub id: String,
    pub name: String,
    /// Where it was imported from (informational).
    #[serde(default)]
    pub source_path: Option<String>,
    /// `cube` or `3dl`.
    pub format: String,
    /// The file's text.
    pub text: std::sync::Arc<str>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Controls bindings start empty (the built-in gestures do the actions) and Snap to
    /// Tracks starts on: the defaults of everything the slider menus added.
    #[test]
    fn the_controls_bindings_start_empty_and_snap_to_tracks_starts_on() {
        let s = TimelineUiSettings::default().checked();
        assert!(s.control_center_on_playhead.is_empty());
        assert!(s.control_explode_slider.is_empty());
        assert!(s.control_alternate_drag_speed.is_empty());
        assert!(s.control_settings.is_empty());
        assert!(s.track_slider_snap, "Snap to Tracks is on by default");
        assert_eq!(s.timeline_control_bindings.len(), 14);
        assert!(s.timeline_control_bindings.iter().all(String::is_empty));
    }

    #[test]
    fn extra_timeline_control_bindings_are_bounded_and_shortened() {
        let s = TimelineUiSettings { timeline_control_bindings: vec!["x".repeat(100); 10_000], ..TimelineUiSettings::default() }.checked();
        assert_eq!(s.timeline_control_bindings.len(), 14);
        assert!(s.timeline_control_bindings.iter().all(|binding| binding.len() == 64));
    }

    /// Values a project file may carry (hostile or stale) come back clamped and finite, so no
    /// setting read from disk can drive UI geometry outside its range.
    #[test]
    fn checked_disables_track_snap_when_edges_are_coupled() {
        let settings = TimelineUiSettings { track_slider_snap: true, track_slider_decouple: false, ..Default::default() }.checked();
        assert!(!settings.track_slider_snap);
    }

    #[test]
    fn checked_clamps_values_read_from_a_project_file() {
        let s = TimelineUiSettings {
            playhead_side_seconds: 0.0,
            shift_drag_speed: f64::NAN,
            max_zoom_seconds: 99.0,
            track_slider_shift_drag_speed: -3.0,
            playhead_side_last_custom: f64::INFINITY,
            max_zoom_last_custom: f64::NAN,
            shift_drag_last_custom: 1e9,
            track_slider_shift_drag_last_custom: 1e9,
            position_indicator_color: "#1234567890".to_string(),
            video_indicator_color: "x".repeat(64),
            audio_indicator_color: "#2e7d32".to_string(),
            offline_indicator_color: "z".repeat(200),
            ..TimelineUiSettings::default()
        }
        .checked();
        assert_eq!(s.playhead_side_seconds, 0.1);
        assert_eq!(s.shift_drag_speed, 1.0);
        assert_eq!(s.max_zoom_seconds, 3.0);
        assert_eq!(s.track_slider_shift_drag_speed, 0.1);
        assert_eq!(s.playhead_side_last_custom, 15.0);
        assert_eq!(s.max_zoom_last_custom, 0.4);
        assert_eq!(s.shift_drag_last_custom, 50.0);
        assert_eq!(s.track_slider_shift_drag_last_custom, 10.0);
        assert_eq!(s.position_indicator_color, "#5895ec");
        assert_eq!(s.video_indicator_color, "#64b5f6");
        assert_eq!(s.audio_indicator_color, "#2e7d32");
        assert_eq!(s.offline_indicator_color, "#d32f2f");
        assert_eq!(s.max_zoom_secs(), 3.0);
    }

    /// In-range values pass through; project colors must use the six-digit stored form.
    /// The read-time helper falls back to the 0.4 s default for anything that cannot be a view width.
    #[test]
    fn checked_keeps_sane_values_and_max_zoom_secs_falls_back() {
        let s = TimelineUiSettings {
            playhead_side_seconds: 15.0,
            shift_drag_speed: 2.0,
            max_zoom_seconds: 0.2,
            max_zoom_last_custom: 0.05,
            position_indicator_color: "#AABBCC".to_string(),
            ..TimelineUiSettings::default()
        }
        .checked();
        assert_eq!(s.playhead_side_seconds, 15.0);
        assert_eq!(s.shift_drag_speed, 2.0);
        assert_eq!(s.max_zoom_seconds, 0.2);
        assert_eq!(s.max_zoom_last_custom, 0.05);
        assert_eq!(s.position_indicator_color, "#aabbcc");
        assert_eq!(s.max_zoom_secs(), 0.2);
        // shorthand is not a stored color form; a non-positive zoom is "unset" (0.4), never 0.05
        let s = TimelineUiSettings {
            position_indicator_color: "#abc".to_string(),
            video_indicator_color: "#def".to_string(),
            audio_indicator_color: "#123".to_string(),
            offline_indicator_color: "#456".to_string(),
            max_zoom_seconds: 0.0,
            track_slider_shift_drag_last_custom: -3.0,
            ..TimelineUiSettings::default()
        }
        .checked();
        assert_eq!(s.position_indicator_color, "#5895ec");
        assert_eq!(s.video_indicator_color, "#64b5f6");
        assert_eq!(s.audio_indicator_color, "#2e7d32");
        assert_eq!(s.offline_indicator_color, "#d32f2f");
        assert_eq!(s.max_zoom_seconds, 0.4);
        assert_eq!(s.track_slider_shift_drag_last_custom, 0.1);
        let s = TimelineUiSettings { max_zoom_seconds: 0.0, ..TimelineUiSettings::default() };
        assert_eq!(s.max_zoom_secs(), 0.4);
        let s = TimelineUiSettings { max_zoom_seconds: f64::NAN, ..TimelineUiSettings::default() };
        assert_eq!(s.max_zoom_secs(), 0.4);
    }

    #[test]
    fn checked_keeps_each_documented_slider_range_boundary_and_clamps_outside_values() {
        let min = TimelineUiSettings {
            playhead_side_seconds: 0.1,
            playhead_side_last_custom: 0.1,
            shift_drag_speed: 0.1,
            shift_drag_last_custom: 0.1,
            max_zoom_seconds: 0.05,
            max_zoom_last_custom: 0.05,
            track_slider_shift_drag_speed: 0.1,
            track_slider_shift_drag_last_custom: 0.1,
            ..Default::default()
        }
        .checked();
        assert_eq!(min.playhead_side_seconds, 0.1);
        assert_eq!(min.playhead_side_last_custom, 0.1);
        assert_eq!(min.shift_drag_speed, 0.1);
        assert_eq!(min.shift_drag_last_custom, 0.1);
        assert_eq!(min.max_zoom_seconds, 0.05);
        assert_eq!(min.max_zoom_last_custom, 0.05);
        assert_eq!(min.track_slider_shift_drag_speed, 0.1);
        assert_eq!(min.track_slider_shift_drag_last_custom, 0.1);

        let max = TimelineUiSettings {
            playhead_side_seconds: 3600.0,
            playhead_side_last_custom: 3600.0,
            shift_drag_speed: 50.0,
            shift_drag_last_custom: 50.0,
            max_zoom_seconds: 3.0,
            max_zoom_last_custom: 3.0,
            track_slider_shift_drag_speed: 10.0,
            track_slider_shift_drag_last_custom: 10.0,
            ..Default::default()
        }
        .checked();
        assert_eq!(max.playhead_side_seconds, 3600.0);
        assert_eq!(max.playhead_side_last_custom, 3600.0);
        assert_eq!(max.shift_drag_speed, 50.0);
        assert_eq!(max.shift_drag_last_custom, 50.0);
        assert_eq!(max.max_zoom_seconds, 3.0);
        assert_eq!(max.max_zoom_last_custom, 3.0);
        assert_eq!(max.track_slider_shift_drag_speed, 10.0);
        assert_eq!(max.track_slider_shift_drag_last_custom, 10.0);

        let outside = TimelineUiSettings {
            playhead_side_seconds: 0.09,
            playhead_side_last_custom: 3600.1,
            shift_drag_speed: 0.09,
            shift_drag_last_custom: 50.1,
            max_zoom_seconds: 0.049,
            max_zoom_last_custom: 3.01,
            track_slider_shift_drag_speed: 0.09,
            track_slider_shift_drag_last_custom: 10.1,
            ..Default::default()
        }
        .checked();
        assert_eq!(outside.playhead_side_seconds, 0.1);
        assert_eq!(outside.playhead_side_last_custom, 3600.0);
        assert_eq!(outside.shift_drag_speed, 0.1);
        assert_eq!(outside.shift_drag_last_custom, 50.0);
        assert_eq!(outside.max_zoom_seconds, 0.05);
        assert_eq!(outside.max_zoom_last_custom, 3.0);
        assert_eq!(outside.track_slider_shift_drag_speed, 0.1);
        assert_eq!(outside.track_slider_shift_drag_last_custom, 10.0);
    }

    #[test]
    fn timeline_ui_deserialization_defaults_wrong_types_and_keeps_partial_objects() {
        for malformed in [serde_json::json!("settings"), serde_json::json!(7), serde_json::json!([])] {
            let view: ProjectView = serde_json::from_value(serde_json::json!({"timeline_ui": malformed})).unwrap();
            assert_eq!(view.timeline_ui, TimelineUiSettings::default());
        }

        let view: ProjectView = serde_json::from_value(serde_json::json!({"timeline_ui": {"smooth_animations": true}})).unwrap();
        assert!(view.timeline_ui.smooth_animations);
        assert_eq!(view.timeline_ui.playhead_side_last_custom, 15.0);
        assert_eq!(view.timeline_ui.shift_drag_last_custom, 1.0);
        assert_eq!(view.timeline_ui.max_zoom_last_custom, 0.4);
        assert_eq!(view.timeline_ui.track_slider_shift_drag_last_custom, 1.0);
        assert_eq!(view.timeline_ui.playhead_side_seconds, 10.0);
    }

    #[test]
    fn non_default_timeline_ui_settings_round_trip_through_project_view() {
        let view = ProjectView {
            timeline_ui: TimelineUiSettings {
                smooth_animations: true,
                alternate_slider_position: true,
                track_slider_snap: true,
                playhead_side_seconds: 23.0,
                max_zoom_seconds: 0.2,
                position_indicator_color: "#123456".to_string(),
                ..TimelineUiSettings::default()
            },
            ..ProjectView::default()
        };

        let encoded = serde_json::to_vec(&view).expect("project view serializes");
        let decoded: ProjectView = serde_json::from_slice(&encoded).expect("project view deserializes");

        assert_eq!(decoded.timeline_ui, view.timeline_ui);
    }

    #[test]
    fn malformed_timeline_ui_keeps_sibling_project_view_fields() {
        let view: ProjectView =
            serde_json::from_str(r#"{"timeline_ui":{"smooth_animations":true,"playhead_side_seconds":"private"},"open_sequences":[7],"active_sequence":7}"#)
                .unwrap();

        assert_eq!(view.timeline_ui, TimelineUiSettings::default(), "the malformed settings block falls back as a unit");
        assert_eq!(view.open_sequences, vec![ItemId(7)], "the parser continues after buffering the malformed settings block");
        assert_eq!(view.active_sequence, Some(ItemId(7)));
    }

    #[test]
    fn normalize_hex_color_accepts_uppercase_and_rejects_malformed_forms() {
        assert_eq!(normalize_hex_color("#AABBCC").as_deref(), Some("#aabbcc"));
        assert_eq!(normalize_hex_color("#ABC").as_deref(), Some("#aabbcc"));
        for malformed in ["", "#", "aabbcc", "#abcd", "#abcde", "#1234567", "#12g456"] {
            assert_eq!(normalize_hex_color(malformed), None, "{malformed:?}");
        }
    }
}
