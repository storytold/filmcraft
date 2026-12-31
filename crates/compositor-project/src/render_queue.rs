//! The Render Queue: compositions queued for export, each with Render Settings (what to render:
//! quality, resolution, time span, frame rate) and an Output Module (how to write it: format,
//! channels, codec options, output path). Saved with the project, like After Effects.
//!
//! Output paths are templates: `[compName].[fileExtension]` (the default), with the tokens
//! `[compName]`, `[projectName]`, `[fileExtension]`, `[width]`, `[height]`, `[frameRate]`,
//! `[startFrame]`, `[endFrame]`, `[outputModuleName]` and, for image sequences, a run of `#`
//! (`[#####]`) that becomes the zero-padded frame number. A relative result is resolved against the
//! project's folder (or the working directory for unsaved projects).

use effectcraft_time::{FrameRate, TICKS_PER_SECOND, Tick};
use serde::{Deserialize, Serialize};

use crate::{Comp, ItemId};

/// The default output path template.
pub const DEFAULT_TEMPLATE: &str = "[compName].[fileExtension]";
/// The default template for image sequences.
pub const DEFAULT_SEQUENCE_TEMPLATE: &str = "[compName]_[#####].[fileExtension]";

/// Render Settings ▸ Quality.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderQuality {
    #[default]
    Best,
    Draft,
}

/// Render Settings ▸ Time Span.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum TimeSpan {
    /// The composition's work area.
    #[default]
    WorkArea,
    /// The whole composition.
    LengthOfComp,
    /// An explicit span `[start, end)` in comp time.
    Custom { start: Tick, end: Tick },
}

/// Render Settings ▸ Proxy Use: which proxies a render uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProxyUse {
    /// Each item's Use Proxy switch (what the viewer shows).
    #[default]
    CurrentSettings,
    /// Every item that has a proxy uses it.
    UseAll,
    /// Only compositions' proxies.
    UseCompOnly,
    /// No proxies (full-resolution sources).
    UseNone,
}

impl ProxyUse {
    pub const ALL: [ProxyUse; 4] = [ProxyUse::CurrentSettings, ProxyUse::UseAll, ProxyUse::UseCompOnly, ProxyUse::UseNone];
    pub fn label(self) -> &'static str {
        match self {
            ProxyUse::CurrentSettings => "Current Settings",
            ProxyUse::UseAll => "Use All Proxies",
            ProxyUse::UseCompOnly => "Use Comp Proxies Only",
            ProxyUse::UseNone => "Use No Proxies",
        }
    }
    pub fn parse(s: &str) -> Option<ProxyUse> {
        match s.to_ascii_lowercase().replace([' ', '_', '-'], "").as_str() {
            "current" | "currentsettings" => Some(ProxyUse::CurrentSettings),
            "all" | "useall" | "useallproxies" => Some(ProxyUse::UseAll),
            "comp" | "componly" | "usecompproxiesonly" | "usecomponly" => Some(ProxyUse::UseCompOnly),
            "none" | "usenone" | "usenoproxies" => Some(ProxyUse::UseNone),
            _ => None,
        }
    }
    /// Whether an item's proxy is used: `comp` = the item is a composition, `enabled` = its Use
    /// Proxy switch.
    pub fn uses(self, comp: bool, enabled: bool) -> bool {
        match self {
            ProxyUse::CurrentSettings => enabled,
            ProxyUse::UseAll => true,
            ProxyUse::UseCompOnly => comp,
            ProxyUse::UseNone => false,
        }
    }
}

/// Render Settings ▸ Field Render: interlaced output, each frame woven from two fields rendered
/// half a frame apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldRender {
    #[default]
    Off,
    /// The upper field (lines 0, 2, 4…) holds the earlier time.
    UpperFirst,
    LowerFirst,
}

impl FieldRender {
    pub const ALL: [FieldRender; 3] = [FieldRender::Off, FieldRender::UpperFirst, FieldRender::LowerFirst];
    pub fn label(self) -> &'static str {
        match self {
            FieldRender::Off => "Off",
            FieldRender::UpperFirst => "Upper Field First",
            FieldRender::LowerFirst => "Lower Field First",
        }
    }
    pub fn parse(s: &str) -> Option<FieldRender> {
        match norm(s).as_str() {
            "off" | "none" | "progressive" => Some(FieldRender::Off),
            "upper" | "upperfirst" | "upperfieldfirst" => Some(FieldRender::UpperFirst),
            "lower" | "lowerfirst" | "lowerfieldfirst" => Some(FieldRender::LowerFirst),
            _ => None,
        }
    }
}

fn norm(s: &str) -> String {
    s.to_ascii_lowercase().replace([' ', '_', '-', '.', ':', '&'], "")
}

/// Render Settings ▸ 3:2 Pulldown: with field rendering, four film frames (at 4/5 of the output
/// rate) spread over five interlaced frames in 2:3 cadence. The phase names which of the five
/// frames are Whole (both fields from one film frame) or Split.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pulldown {
    #[default]
    Off,
    Wssww,
    Sswww,
    Swwws,
    Wwwss,
    Wwssw,
}

/// Film frame (within a group of four) of each of the ten fields of the 2:3 cadence.
const CADENCE: [i64; 10] = [0, 0, 1, 1, 1, 2, 2, 3, 3, 3];

impl Pulldown {
    pub const ALL: [Pulldown; 6] = [Pulldown::Off, Pulldown::Wssww, Pulldown::Sswww, Pulldown::Swwws, Pulldown::Wwwss, Pulldown::Wwssw];
    pub fn label(self) -> &'static str {
        match self {
            Pulldown::Off => "Off",
            Pulldown::Wssww => "WSSWW",
            Pulldown::Sswww => "SSWWW",
            Pulldown::Swwws => "SWWWS",
            Pulldown::Wwwss => "WWWSS",
            Pulldown::Wwssw => "WWSSW",
        }
    }
    pub fn parse(s: &str) -> Option<Pulldown> {
        let n = norm(s);
        if matches!(n.as_str(), "off" | "none") {
            return Some(Pulldown::Off);
        }
        Pulldown::ALL.into_iter().find(|p| p.label().eq_ignore_ascii_case(&n))
    }
    /// Offset (in frames) into the WWSSW base cadence.
    fn rotation(self) -> Option<i64> {
        Some(match self {
            Pulldown::Off => return None,
            Pulldown::Wwssw => 0,
            Pulldown::Wssww => 1,
            Pulldown::Sswww => 2,
            Pulldown::Swwws => 3,
            Pulldown::Wwwss => 4,
        })
    }
    /// The film frames (counted from the first film frame of the render) of the first and
    /// second field of output frame `k`.
    pub fn fields(self, k: u64) -> Option<(i64, i64)> {
        let r = self.rotation()?;
        let film = |f: i64| f.div_euclid(10) * 4 + CADENCE[f.rem_euclid(10) as usize];
        // Clamp an index past i64::MAX forward instead of wrapping it to a frame before the
        // start (or overflowing the doubling); real indices are below `frame_count`.
        let f0 = i64::try_from(k).unwrap_or(i64::MAX).saturating_add(r).saturating_mul(2);
        let base = film(2 * r);
        Some((film(f0) - base, film(f0.saturating_add(1)) - base))
    }
    /// The W/S pattern of five consecutive output frames.
    pub fn pattern(self) -> String {
        (0..5).filter_map(|k| self.fields(k).map(|(a, b)| if a == b { 'W' } else { 'S' })).collect()
    }
}

/// A layer switch override (Render Settings ▸ Frame Blending / Motion Blur).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwitchOverride {
    /// The layer switches and the composition's enable switch.
    #[default]
    Current,
    /// Every layer whose switch is on, whatever the composition's enable switch.
    OnForChecked,
    OffForAll,
}

impl SwitchOverride {
    pub const ALL: [SwitchOverride; 3] = [SwitchOverride::Current, SwitchOverride::OnForChecked, SwitchOverride::OffForAll];
    pub fn label(self) -> &'static str {
        match self {
            SwitchOverride::Current => "Current Settings",
            SwitchOverride::OnForChecked => "On for Checked Layers",
            SwitchOverride::OffForAll => "Off for All Layers",
        }
    }
    pub fn parse(s: &str) -> Option<SwitchOverride> {
        match norm(s).as_str() {
            "current" | "currentsettings" => Some(SwitchOverride::Current),
            "on" | "onforchecked" | "onforcheckedlayers" | "true" => Some(SwitchOverride::OnForChecked),
            "off" | "offforall" | "offforalllayers" | "false" => Some(SwitchOverride::OffForAll),
            _ => None,
        }
    }
}

/// Render Settings ▸ Effects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectsMode {
    #[default]
    Current,
    AllOn,
    AllOff,
}

impl EffectsMode {
    pub const ALL: [EffectsMode; 3] = [EffectsMode::Current, EffectsMode::AllOn, EffectsMode::AllOff];
    pub fn label(self) -> &'static str {
        match self {
            EffectsMode::Current => "Current Settings",
            EffectsMode::AllOn => "All On",
            EffectsMode::AllOff => "All Off",
        }
    }
    pub fn parse(s: &str) -> Option<EffectsMode> {
        match norm(s).as_str() {
            "current" | "currentsettings" => Some(EffectsMode::Current),
            "allon" | "on" => Some(EffectsMode::AllOn),
            "alloff" | "off" => Some(EffectsMode::AllOff),
            _ => None,
        }
    }
}

/// Render Settings ▸ Solo Switches / Guide Layers: the current switches, or all off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CurrentOrOff {
    #[default]
    Current,
    AllOff,
}

impl CurrentOrOff {
    pub fn label(self) -> &'static str {
        match self {
            CurrentOrOff::Current => "Current Settings",
            CurrentOrOff::AllOff => "All Off",
        }
    }
    pub fn parse(s: &str) -> Option<CurrentOrOff> {
        match norm(s).as_str() {
            "current" | "currentsettings" | "on" => Some(CurrentOrOff::Current),
            "alloff" | "off" => Some(CurrentOrOff::AllOff),
            _ => None,
        }
    }
}

/// Render Settings ▸ Color Depth.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorDepth {
    /// The project's bit depth.
    #[default]
    Current,
    Bpc8,
    Bpc16,
    Bpc32,
}

impl ColorDepth {
    pub const ALL: [ColorDepth; 4] = [ColorDepth::Current, ColorDepth::Bpc8, ColorDepth::Bpc16, ColorDepth::Bpc32];
    pub fn label(self) -> &'static str {
        match self {
            ColorDepth::Current => "Current Settings",
            ColorDepth::Bpc8 => "8 bits per channel",
            ColorDepth::Bpc16 => "16 bits per channel",
            ColorDepth::Bpc32 => "32 bits per channel",
        }
    }
    pub fn parse(s: &str) -> Option<ColorDepth> {
        match norm(s).as_str() {
            "current" | "currentsettings" => Some(ColorDepth::Current),
            "8" | "8bpc" | "8bitsperchannel" => Some(ColorDepth::Bpc8),
            "16" | "16bpc" | "16bitsperchannel" => Some(ColorDepth::Bpc16),
            "32" | "32bpc" | "32bitsperchannel" | "float" => Some(ColorDepth::Bpc32),
            _ => None,
        }
    }
    /// The depth renders use in a project of depth `project`.
    pub fn resolve(self, project: crate::BitDepth) -> crate::BitDepth {
        match self {
            ColorDepth::Current => project,
            ColorDepth::Bpc8 => crate::BitDepth::Bpc8,
            ColorDepth::Bpc16 => crate::BitDepth::Bpc16,
            ColorDepth::Bpc32 => crate::BitDepth::Bpc32,
        }
    }
}

/// How one output frame is sampled in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameSample {
    Progressive(Tick),
    /// Two fields woven together: `first` goes to the dominant field.
    Fields {
        first: Tick,
        second: Tick,
        upper_first: bool,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderSettings {
    /// The template these settings came from ("" or "Custom" once edited).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub quality: RenderQuality,
    /// Output scale (1 = Full, 0.5 = Half, 1/3 = Third, 0.25 = Quarter).
    pub resolution: f64,
    pub time_span: TimeSpan,
    /// `None` = use the comp's frame rate (Time Sampling ▸ Use comp's frame rate).
    pub frame_rate: Option<FrameRate>,
    /// Motion blur allowed at all (false = Off for All Layers; see `motion_blur_mode`).
    pub motion_blur: bool,
    /// Motion Blur: Current Settings / On for Checked Layers / Off for All Layers.
    pub motion_blur_mode: SwitchOverride,
    /// Frame Blending: Current Settings / On for Checked Layers / Off for All Layers.
    pub frame_blending: SwitchOverride,
    /// Field Render.
    pub field_render: FieldRender,
    /// 3:2 Pulldown phase (with field rendering).
    pub pulldown: Pulldown,
    /// For a split render only, the original span start and the number of output frames
    /// preceding this segment. The film grid and cadence both start at the original span.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pulldown_origin: Option<(Tick, u64)>,
    /// Effects: Current Settings / All On / All Off.
    pub effects: EffectsMode,
    /// Solo Switches: Current Settings / All Off.
    pub solo: CurrentOrOff,
    /// Guide Layers: Current Settings / All Off.
    pub guide_layers: CurrentOrOff,
    /// Color Depth.
    pub color_depth: ColorDepth,
    /// Image sequences: skip frames whose file already exists.
    pub skip_existing: bool,
    /// Proxy Use (Best Settings: Use No Proxies).
    pub proxy_use: ProxyUse,
    /// Use Storage Overflow: when the output volume is full, continue in the project's overflow
    /// folders.
    #[serde(default = "default_true")]
    pub storage_overflow: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        RenderSettings {
            name: String::new(),
            quality: RenderQuality::Best,
            resolution: 1.0,
            time_span: TimeSpan::WorkArea,
            frame_rate: None,
            motion_blur: true,
            motion_blur_mode: SwitchOverride::Current,
            frame_blending: SwitchOverride::Current,
            field_render: FieldRender::Off,
            pulldown: Pulldown::Off,
            pulldown_origin: None,
            effects: EffectsMode::Current,
            solo: CurrentOrOff::Current,
            guide_layers: CurrentOrOff::AllOff,
            color_depth: ColorDepth::Current,
            skip_existing: false,
            proxy_use: ProxyUse::UseNone,
            storage_overflow: true,
        }
    }
}

impl RenderSettings {
    /// Effective Motion Blur override.
    pub fn motion_blur_override(&self) -> SwitchOverride {
        if self.motion_blur { self.motion_blur_mode } else { SwitchOverride::OffForAll }
    }
    /// How output frame `i` is sampled (field rendering and 3:2 pulldown).
    pub fn sample(&self, comp: &Comp, i: u64) -> FrameSample {
        let upper_first = match self.field_render {
            FieldRender::Off => return FrameSample::Progressive(self.frame_time(comp, i)),
            FieldRender::UpperFirst => true,
            FieldRender::LowerFirst => false,
        };
        let r = self.rate(comp);
        let offset = self.pulldown_origin.map_or(0, |(_, offset)| offset);
        if let Some((a, b)) = self.pulldown.fields(offset.saturating_add(i)) {
            // Film frames at 4/5 of the output rate, from the first one starting in the span.
            let film = FilmGrid::new(r);
            let start = self.pulldown_origin.map_or_else(|| self.span(comp).0, |(start, _)| start);
            let f0 = film.ceil_frame(start);
            return FrameSample::Fields { first: film.tick_of(f0.saturating_add(a)), second: film.tick_of(f0.saturating_add(b)), upper_first };
        }
        let f = self.first_frame(comp).saturating_add(i64::try_from(i).unwrap_or(i64::MAX));
        let t = r.tick_of(f);
        let half = Tick(r.tick_of(f.saturating_add(1)).0.saturating_sub(t.0) / 2);
        FrameSample::Fields { first: t, second: Tick(t.0.saturating_add(half.0)), upper_first }
    }
    /// The comp-time span `[start, end)` to render.
    pub fn span(&self, comp: &Comp) -> (Tick, Tick) {
        let (a, b) = match self.time_span {
            TimeSpan::WorkArea => comp.work_area,
            TimeSpan::LengthOfComp => (Tick::ZERO, comp.duration),
            TimeSpan::Custom { start, end } => (start, end),
        };
        let a = a.clamp(Tick::ZERO, comp.duration);
        let b = b.clamp(a, comp.duration);
        (a, b)
    }
    /// The output frame rate: the Frame Rate override, unless the comp preserves its frame rate
    /// (Composition Settings ▸ Preserve frame rate when nested or in render queue).
    pub fn rate(&self, comp: &Comp) -> FrameRate {
        if comp.preserve_frame_rate {
            return comp.frame_rate;
        }
        // A saved override is held to the supported rates, as a comp's own rate is: its frame count
        // is the export's work.
        self.frame_rate.map_or(comp.frame_rate, |r| crate::limits::frame_rate(r, comp.frame_rate))
    }
    /// First output-rate frame starting at or after `t`.
    fn ceil_frame(r: FrameRate, t: Tick) -> i64 {
        let f = r.frame_at(t);
        if r.tick_of(f) < t { f.saturating_add(1) } else { f }
    }
    /// Output-rate frame number of output frame 0 (the first frame starting inside the span).
    pub fn first_frame(&self, comp: &Comp) -> i64 {
        Self::ceil_frame(self.rate(comp), self.span(comp).0)
    }
    /// Number of output frames: those starting in `[start, end)` (at least 1).
    pub fn frame_count(&self, comp: &Comp) -> u64 {
        let (_, b) = self.span(comp);
        let n = Self::ceil_frame(self.rate(comp), b).saturating_sub(self.first_frame(comp));
        n.max(1) as u64
    }
    /// Comp time of output frame `i`.
    pub fn frame_time(&self, comp: &Comp, i: u64) -> Tick {
        self.rate(comp).tick_of(self.first_frame(comp).saturating_add(i64::try_from(i).unwrap_or(i64::MAX)))
    }
    pub fn effective_scale(&self, comp: &Comp) -> f64 {
        let s = self.resolution.clamp(0.01, 4.0);
        let max = f64::from(crate::limits::MAX_SIZE);
        s.min(max / f64::from(comp.width.max(1))).min(max / f64::from(comp.height.max(1)))
    }
    pub fn output_size(&self, comp: &Comp) -> (u32, u32) {
        let s = self.effective_scale(comp);
        // The scale is clamped so neither side exceeds the comp limit, keeping the aspect
        // ratio: a 30 000 px side at 4x renders at 1x instead of cropping to a corner.
        let w = ((comp.width as f64 * s).round() as u32).max(1);
        let h = ((comp.height as f64 * s).round() as u32).max(1);
        (w, h)
    }
    pub fn resolution_label(&self) -> &'static str {
        match self.resolution {
            r if (r - 1.0).abs() < 1e-6 => "Full",
            r if (r - 0.5).abs() < 1e-6 => "Half",
            r if (r - 1.0 / 3.0).abs() < 1e-3 => "Third",
            r if (r - 0.25).abs() < 1e-6 => "Quarter",
            _ => "Custom",
        }
    }
    /// One-line summary shown next to "Render Settings:" (the template name, like AE).
    pub fn summary(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let q = if self.quality == RenderQuality::Best { "Best Settings" } else { "Draft Settings" };
        format!("{q} · {}", self.resolution_label())
    }
    /// Every setting as `(label, value)` lines (render logs, the settings dialog).
    pub fn describe(&self, comp: Option<&Comp>) -> Vec<(&'static str, String)> {
        let span = match self.time_span {
            TimeSpan::WorkArea => "Work Area Only".to_string(),
            TimeSpan::LengthOfComp => "Length of Comp".to_string(),
            TimeSpan::Custom { start, end } => format!("Custom ({:.3}s – {:.3}s)", start.seconds(), end.seconds()),
        };
        let rate = match (self.frame_rate, comp) {
            // A saved override outside the supported rates renders at the clamped one: say so.
            (Some(r), Some(c)) if self.rate(c) != r => format!("{:.3} fps (renders at {:.3})", r.as_f64(), self.rate(c).as_f64()),
            (Some(r), _) => format!("{:.3} fps", r.as_f64()),
            (None, Some(c)) => format!("Use comp's frame rate ({:.3})", c.frame_rate.as_f64()),
            (None, None) => "Use comp's frame rate".into(),
        };
        vec![
            ("Template", if self.name.is_empty() { "Custom".into() } else { self.name.clone() }),
            ("Quality", format!("{:?}", self.quality)),
            ("Resolution", format!("{} ({:.3})", self.resolution_label(), self.resolution)),
            ("Proxy Use", self.proxy_use.label().into()),
            ("Effects", self.effects.label().into()),
            ("Solo Switches", self.solo.label().into()),
            ("Guide Layers", self.guide_layers.label().into()),
            ("Color Depth", self.color_depth.label().into()),
            ("Frame Blending", self.frame_blending.label().into()),
            ("Field Render", self.field_render.label().into()),
            ("3:2 Pulldown", self.pulldown.label().into()),
            ("Motion Blur", self.motion_blur_override().label().into()),
            ("Time Span", span),
            ("Frame Rate", rate),
            ("Skip Existing Files", if self.skip_existing { "On" } else { "Off" }.into()),
            ("Use Storage Overflow", if self.storage_overflow { "On" } else { "Off" }.into()),
        ]
    }
}

/// The pulldown film grid, 4/5 of the output rate `r`, kept as an exact ratio in wider arithmetic
/// so huge coprime components select the same film frames as the exact rate would.
struct FilmGrid {
    /// Film frames per second is `num / den`, reduced, with `den > 0`.
    num: i128,
    den: i128,
}

impl FilmGrid {
    fn new(r: FrameRate) -> Self {
        let mut num = i128::from(r.num) * 4;
        let mut den = i128::from(r.den) * 5;
        if den < 0 {
            (num, den) = (-num, -den);
        }
        let (mut a, mut b) = (num.unsigned_abs(), den.unsigned_abs());
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let g = i128::try_from(a.max(1)).unwrap_or(1);
        Self { num: num / g, den: (den / g).max(1) }
    }
    /// Film frame containing `t` (floored).
    fn frame_at(&self, t: Tick) -> i64 {
        let n = i128::from(t.0).saturating_mul(self.num);
        clamp_i64(n.div_euclid(i128::from(TICKS_PER_SECOND).saturating_mul(self.den)))
    }
    /// First tick of film frame `f` (ceiling at a fractional tick boundary), as `FrameRate::tick_of`.
    fn tick_of(&self, f: i64) -> Tick {
        let n = i128::from(f).saturating_mul(i128::from(TICKS_PER_SECOND)).saturating_mul(self.den);
        let d = if self.num == 0 { 1 } else { self.num };
        let q = n.checked_div_euclid(d).unwrap_or(i128::MAX);
        let r = n.checked_rem_euclid(d).unwrap_or(0);
        Tick(clamp_i64(if d > 0 && r != 0 { q.saturating_add(1) } else { q }))
    }
    /// First film frame starting at or after `t`.
    fn ceil_frame(&self, t: Tick) -> i64 {
        let f = self.frame_at(t);
        if self.tick_of(f) < t { f.saturating_add(1) } else { f }
    }
}

fn clamp_i64(v: i128) -> i64 {
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

/// Output Module ▸ Format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutputFormat {
    /// H.264 video (+ AAC audio) in MP4.
    #[default]
    H264,
    /// Apple ProRes in QuickTime (+ PCM audio). 4444 when channels include alpha.
    ProRes,
    PngSequence,
    JpegSequence,
    TiffSequence,
    /// OpenEXR sequence (half or full float, linear light).
    ExrSequence,
    /// Targa sequence: uncompressed 24-bit RGB or 32-bit RGB + Alpha (8 alpha bits), top-left
    /// origin.
    TargaSequence,
    /// Animated GIF.
    Gif,
    /// WebM: VP9 video (alpha with RGB + Alpha) + Opus audio.
    WebM,
    /// Audio only: WAV (integer or float PCM).
    Wav,
    /// Audio only: AIFF (integer PCM) or AIFF-C (float).
    Aiff,
    /// HEVC (H.265) video (+ AAC audio) in MP4 (`hvc1`).
    Hevc,
    /// AV1 video (+ AAC audio) in MP4 (`av01`). WebM with AV1: [`OutputFormat::WebM`] with
    /// [`WebmVideoCodec::Av1`].
    Av1,
    /// Uncompressed 8-bit RGB / ARGB (`raw `) in QuickTime (+ PCM audio), for handing to an
    /// external encoder.
    Uncompressed,
}

impl OutputFormat {
    pub const ALL: [OutputFormat; 14] = [
        OutputFormat::H264,
        OutputFormat::Hevc,
        OutputFormat::Av1,
        OutputFormat::ProRes,
        OutputFormat::Uncompressed,
        OutputFormat::WebM,
        OutputFormat::PngSequence,
        OutputFormat::JpegSequence,
        OutputFormat::TiffSequence,
        OutputFormat::ExrSequence,
        OutputFormat::TargaSequence,
        OutputFormat::Gif,
        OutputFormat::Wav,
        OutputFormat::Aiff,
    ];

    /// Stored colour depths across this format's codecs, or sample widths for audio-only files.
    /// WebM reaches 10 bits only with AV1. These are independent of render precision.
    pub fn bit_depths(self) -> &'static [u32] {
        use OutputFormat::*;
        match self {
            Hevc | Av1 | WebM => &[8, 10],
            PngSequence | TiffSequence => &[8, 16],
            ProRes => &[10, 12],
            ExrSequence => &[16, 32],
            Wav | Aiff => &[16, 24, 32],
            H264 | Uncompressed | JpegSequence | TargaSequence | Gif => &[8],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            OutputFormat::H264 => "H.264",
            OutputFormat::ProRes => "QuickTime (ProRes)",
            OutputFormat::PngSequence => "PNG Sequence",
            OutputFormat::JpegSequence => "JPEG Sequence",
            OutputFormat::TiffSequence => "TIFF Sequence",
            OutputFormat::ExrSequence => "OpenEXR Sequence",
            OutputFormat::TargaSequence => "Targa Sequence",
            OutputFormat::Gif => "Animated GIF",
            OutputFormat::WebM => "WebM (VP9 + Opus)",
            OutputFormat::Wav => "WAV",
            OutputFormat::Aiff => "AIFF",
            OutputFormat::Hevc => "HEVC (H.265)",
            OutputFormat::Av1 => "AV1",
            OutputFormat::Uncompressed => "QuickTime (Uncompressed)",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::H264 => "mp4",
            OutputFormat::ProRes | OutputFormat::Uncompressed => "mov",
            OutputFormat::PngSequence => "png",
            OutputFormat::JpegSequence => "jpg",
            OutputFormat::TiffSequence => "tif",
            OutputFormat::ExrSequence => "exr",
            OutputFormat::TargaSequence => "tga",
            OutputFormat::Gif => "gif",
            OutputFormat::WebM => "webm",
            OutputFormat::Wav => "wav",
            OutputFormat::Aiff => "aif",
            OutputFormat::Hevc | OutputFormat::Av1 => "mp4",
        }
    }
    pub fn is_sequence(self) -> bool {
        matches!(
            self,
            OutputFormat::PngSequence | OutputFormat::JpegSequence | OutputFormat::TiffSequence | OutputFormat::ExrSequence | OutputFormat::TargaSequence
        )
    }
    pub fn is_movie(self) -> bool {
        matches!(self, OutputFormat::H264 | OutputFormat::ProRes | OutputFormat::Uncompressed | OutputFormat::WebM | OutputFormat::Hevc | OutputFormat::Av1)
    }
    /// Audio-only outputs (no video is rendered).
    pub fn is_audio_only(self) -> bool {
        matches!(self, OutputFormat::Wav | OutputFormat::Aiff)
    }
    pub fn supports_alpha(self) -> bool {
        !matches!(self, OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::JpegSequence | OutputFormat::Wav | OutputFormat::Aiff)
    }
    pub fn supports_audio(self) -> bool {
        self.is_movie() || self.is_audio_only()
    }
    /// The written frame size for a rendered size: H.264 and HEVC need even dimensions (rounded down,
    /// at least 2).
    pub fn coded_size(self, w: u32, h: u32) -> (u32, u32) {
        let even = |v: u32| if v < 2 { 2 } else { v & !1 };
        if matches!(self, OutputFormat::H264 | OutputFormat::Hevc) { (even(w), even(h)) } else { (w, h) }
    }
    /// Parse a format name: `h264`, `mp4`, `prores`, `mov`, `uncompressed`, `png`, `jpeg`/`jpg`,
    /// `tiff`/`tif`, `exr`, `tga`/`targa`, `gif`, or a label.
    pub fn from_name(s: &str) -> Option<OutputFormat> {
        let n = s.trim().to_ascii_lowercase().replace([' ', '.', '-', '_'], "");
        Some(match n.as_str() {
            "h264" | "mp4" | "avc" => OutputFormat::H264,
            "hevc" | "h265" | "hevch265" | "hvc1" | "x265" => OutputFormat::Hevc,
            "av1" | "av01" | "mp4av1" => OutputFormat::Av1,
            "prores" | "mov" | "quicktime" | "quicktimeprores" => OutputFormat::ProRes,
            "uncompressed" | "quicktimeuncompressed" | "rawvideo" => OutputFormat::Uncompressed,
            "png" | "pngsequence" => OutputFormat::PngSequence,
            "jpg" | "jpeg" | "jpegsequence" => OutputFormat::JpegSequence,
            "tif" | "tiff" | "tiffsequence" => OutputFormat::TiffSequence,
            "exr" | "exrsequence" | "openexr" | "openexrsequence" => OutputFormat::ExrSequence,
            "tga" | "targa" | "targasequence" => OutputFormat::TargaSequence,
            "gif" | "animatedgif" => OutputFormat::Gif,
            "webm" | "vp9" | "webmvp9opus" => OutputFormat::WebM,
            "wav" | "wave" => OutputFormat::Wav,
            "aif" | "aiff" | "aifc" => OutputFormat::Aiff,
            _ => return None,
        })
    }
    /// Guess from a file name's extension.
    pub fn from_path(path: &str) -> Option<OutputFormat> {
        let ext = std::path::Path::new(path).extension()?.to_string_lossy().to_ascii_lowercase();
        OutputFormat::from_name(&ext)
    }
    /// An output `path` without its extensions, for this format to add its own: the project
    /// extensions a save dialog filtered to projects appended (`Comp 1.png.ecproj`, #293), one
    /// output format's extension (the one being replaced), and any more of this format's
    /// (`Comp 2.mov.mov`, from a format change or a comp named `Comp 2.mov`). Another extension
    /// stays part of the name (`logo.png.mov`).
    pub fn output_stem(self, path: &str) -> &str {
        let stem = without_project_extension(path);
        let mut stem = strip_extension(stem, |e| OutputFormat::from_name(e).is_some()).unwrap_or(stem);
        while let Some(s) = strip_extension(stem, |e| e.eq_ignore_ascii_case(self.extension())) {
            stem = s;
        }
        stem
    }
    /// `path` ending in this format's extension exactly once (see [`OutputFormat::output_stem`]);
    /// a path that already does is kept as it is. Templates still to expand `[fileExtension]` are
    /// kept too.
    pub fn with_extension(self, path: &str) -> String {
        if path.contains("[fileExtension]") {
            return path.to_string();
        }
        let fixed = format!("{}.{}", self.output_stem(path), self.extension());
        if fixed.eq_ignore_ascii_case(path) { path.to_string() } else { fixed }
    }
}

/// Project file extensions: never a render's output.
const PROJECT_EXTENSIONS: [&str; 2] = ["ecproj", "ecprojx"];

/// An output `path` without the project extensions a save dialog filtered to projects appended
/// to it (`Comp 1.mov.ecproj` → `Comp 1.mov`, #293).
pub fn without_project_extension(path: &str) -> &str {
    let mut p = path;
    while let Some(s) = strip_extension(p, |e| PROJECT_EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x))) {
        p = s;
    }
    p
}

/// `path` without its last extension when `strip` accepts that extension.
fn strip_extension(path: &str, strip: impl Fn(&str) -> bool) -> Option<&str> {
    let ext = std::path::Path::new(path).extension()?.to_str()?;
    if !strip(ext) {
        return None;
    }
    path.strip_suffix(ext)?.strip_suffix('.')
}

/// Output Module ▸ Channels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Channels {
    /// Opaque, composited over the comp background colour.
    #[default]
    Rgb,
    /// With alpha (straight or premultiplied: [`AlphaMode`]).
    Rgba,
    /// The alpha channel alone, as an opaque greyscale matte.
    Alpha,
}

impl Channels {
    pub fn label(self) -> &'static str {
        match self {
            Channels::Rgb => "RGB",
            Channels::Rgba => "RGB + Alpha",
            Channels::Alpha => "Alpha",
        }
    }
}

/// Output Module ▸ Color: how RGB is stored with alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlphaMode {
    /// Unmatted colour.
    #[default]
    Straight,
    /// Colour multiplied by alpha (matted with black).
    Premultiplied,
}

/// WebM's Opus encoder and track clock both run at this sample rate.
pub const OPUS_RATE: u32 = 48_000;

/// Fixed target for MP4's AAC encoder, in kilobits per second per channel.
pub const AAC_KBPS_PER_CHANNEL: u32 = 160;

/// Output Module ▸ Audio Output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioOutput {
    /// On when the comp has audible layers.
    #[default]
    Auto,
    On,
    Off,
}

/// Output Module ▸ Audio Output ▸ sample format (PCM outputs: WAV, AIFF, QuickTime).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    #[default]
    S16,
    S24,
    /// 32-bit float (WAV, QuickTime or AIFF-C).
    F32,
}

impl AudioFormat {
    pub fn label(self) -> &'static str {
        match self {
            AudioFormat::S16 => "16 Bit",
            AudioFormat::S24 => "24 Bit",
            AudioFormat::F32 => "32 Bit Float",
        }
    }
    pub fn parse(s: &str) -> Option<AudioFormat> {
        match norm(s).as_str() {
            "16" | "16bit" | "s16" => Some(AudioFormat::S16),
            "24" | "24bit" | "s24" => Some(AudioFormat::S24),
            "32" | "32bit" | "32bitfloat" | "f32" | "float" => Some(AudioFormat::F32),
            _ => None,
        }
    }
}

/// Output Module ▸ Crop (pixels of the rendered frame; negative values add transparent pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    pub enabled: bool,
    /// Use Region of Interest: crop to `roi` (comp pixels, captured from the viewer's region of
    /// interest when the option is turned on) instead of the edge values.
    pub use_roi: bool,
    pub roi: Option<[f64; 4]>,
    pub top: i32,
    pub left: i32,
    pub bottom: i32,
    pub right: i32,
}

/// The largest side of a frame an output module writes (Resize is capped there too).
pub const MAX_OUTPUT_SIDE: i32 = 30_000;

/// Crop edges `a`/`b` of one axis of `side` pixels: padding is taken back only as far as keeps
/// the result within [`MAX_OUTPUT_SIDE`], so a mixed pair that stays inside the cap is kept as
/// saved. Each edge is also bounded (what the larger of the side and the cap allows), so the
/// arithmetic on them cannot overflow.
fn bound_edges(a: i32, b: i32, side: i32) -> (i32, i32) {
    let hi = side.max(MAX_OUTPUT_SIDE);
    let (mut a, mut b) = (a.clamp(-MAX_OUTPUT_SIDE, hi), b.clamp(-MAX_OUTPUT_SIDE, hi));
    let excess = i64::from(side) - i64::from(a) - i64::from(b) - i64::from(MAX_OUTPUT_SIDE);
    if excess > 0 {
        // Only padding (negative edges) grows the side: take back as much of it as needed.
        let excess = i32::try_from(excess).unwrap_or(i32::MAX);
        let from_a = excess.min(-a.min(0));
        a += from_a;
        b += (excess - from_a).min(-b.min(0));
    }
    (a, b)
}

impl Crop {
    /// Edges `(top, left, bottom, right)` in pixels of a `w`×`h` frame rendered at `scale`.
    pub fn edges(&self, w: u32, h: u32, scale: f64) -> (i32, i32, i32, i32) {
        if !self.enabled {
            return (0, 0, 0, 0);
        }
        if self.use_roi
            && let Some([x, y, rw, rh]) = self.roi
        {
            // The quad arrives unvalidated (control channel or a hand-edited project). As in
            // After Effects, the region of interest lies inside the frame: each converted edge
            // is clamped to [0, w] / [0, h] (inf clamps to a side, NaN converts to 0), and the
            // far edge never passes the near one. Every edge then lies inside the frame, so the
            // crop can't be larger than the frame and no subtraction can overflow.
            let (wi, hi) = (i32::try_from(w).unwrap_or(i32::MAX), i32::try_from(h).unwrap_or(i32::MAX));
            let conv = |v: f64, side: i32| v.round().clamp(0.0, f64::from(side)) as i32;
            let l = conv(x * scale, wi);
            let t = conv(y * scale, hi);
            let r = conv((x + rw) * scale, wi).max(l);
            let b = conv((y + rh) * scale, hi).max(t);
            return (t, l, hi - b, wi - r);
        }
        // Negative edges pad the frame: keep each padded side within the largest frame an
        // output module writes, or a few saved integers ask for a canvas of gigapixels.
        let (wi, hi) = (i32::try_from(w).unwrap_or(i32::MAX), i32::try_from(h).unwrap_or(i32::MAX));
        let (t, b) = bound_edges(self.top, self.bottom, hi);
        let (l, r) = bound_edges(self.left, self.right, wi);
        (t, l, b, r)
    }
}

/// Output Module ▸ Resize quality.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResizeQuality {
    /// Bilinear.
    Low,
    /// Bicubic.
    #[default]
    High,
}

/// Output Module ▸ Resize.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Resize {
    pub enabled: bool,
    pub width: u32,
    pub height: u32,
    /// Lock Aspect Ratio: setting one dimension derives the other from the rendered frame.
    pub lock_aspect: bool,
    pub quality: ResizeQuality,
}

impl Default for Resize {
    fn default() -> Self {
        Resize { enabled: false, width: 1920, height: 1080, lock_aspect: true, quality: ResizeQuality::High }
    }
}

/// Output Module ▸ Resize ▸ Resize to: presets.
pub const RESIZE_PRESETS: [(&str, u32, u32); 10] = [
    ("HDTV 1080", 1920, 1080),
    ("HDTV 720", 1280, 720),
    ("UHD 4K", 3840, 2160),
    ("DCI 2K", 2048, 1080),
    ("DCI 4K", 4096, 2160),
    ("NTSC DV", 720, 480),
    ("PAL D1/DV", 720, 576),
    ("Square 1080", 1080, 1080),
    ("Vertical 1080×1920", 1080, 1920),
    ("Web 640×360", 640, 360),
];

/// Output Module ▸ Post-Render Action.
pub fn post_render_parse(s: &str) -> Option<PostRenderAction> {
    match norm(s).as_str() {
        "none" => Some(PostRenderAction::None),
        "import" => Some(PostRenderAction::Import),
        "importreplace" | "importandreplace" | "importandreplaceusage" | "importreplaceusage" | "replace" => Some(PostRenderAction::ImportAndReplace),
        "setproxy" | "proxy" => Some(PostRenderAction::SetProxy),
        _ => None,
    }
}

/// ProRes flavour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProResProfile {
    Proxy,
    Lt,
    Standard,
    #[default]
    Hq,
    P4444,
    P4444Xq,
}

impl ProResProfile {
    pub const ALL: [ProResProfile; 6] =
        [ProResProfile::Proxy, ProResProfile::Lt, ProResProfile::Standard, ProResProfile::Hq, ProResProfile::P4444, ProResProfile::P4444Xq];
    pub fn label(self) -> &'static str {
        match self {
            ProResProfile::Proxy => "Apple ProRes 422 Proxy",
            ProResProfile::Lt => "Apple ProRes 422 LT",
            ProResProfile::Standard => "Apple ProRes 422",
            ProResProfile::Hq => "Apple ProRes 422 HQ",
            ProResProfile::P4444 => "Apple ProRes 4444",
            ProResProfile::P4444Xq => "Apple ProRes 4444 XQ",
        }
    }
    pub fn is_4444(self) -> bool {
        matches!(self, ProResProfile::P4444 | ProResProfile::P4444Xq)
    }
    pub fn from_name(s: &str) -> Option<ProResProfile> {
        let n = s.to_ascii_lowercase().replace([' ', '-', '_'], "");
        ProResProfile::ALL.into_iter().find(|p| {
            let l = p.label().to_ascii_lowercase().replace(' ', "");
            l == n || l.trim_start_matches("appleprores") == n.trim_start_matches("appleprores") || format!("{p:?}").to_ascii_lowercase() == n
        })
    }
}

/// OpenEXR sequence compression. Every method writes scan lines, in blocks of the method's own
/// height (1 line for None, RLE and ZIPS; 16 for ZIP and PXR24; 32 for PIZ, B44, B44A and DWAA;
/// 256 for DWAB).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExrCompression {
    None,
    Rle,
    /// ZIP, one scan line per block.
    Zips,
    /// ZIP, 16 scan lines per block.
    #[default]
    Zip,
    Piz,
    /// Lossy for 32-bit float (rounded to 24 bits), lossless for half float.
    Pxr24,
    /// Lossy for half float; 32-bit float channels are stored uncompressed.
    B44,
    /// B44 that also packs flat areas smaller; lossy for half float, 32-bit float is stored uncompressed.
    B44a,
    /// Lossy DCT, 32 scan lines per block.
    Dwaa,
    /// Lossy DCT, 256 scan lines per block.
    Dwab,
}

impl ExrCompression {
    pub const ALL: [ExrCompression; 10] = [
        ExrCompression::None,
        ExrCompression::Rle,
        ExrCompression::Zips,
        ExrCompression::Zip,
        ExrCompression::Piz,
        ExrCompression::Pxr24,
        ExrCompression::B44,
        ExrCompression::B44a,
        ExrCompression::Dwaa,
        ExrCompression::Dwab,
    ];
    /// The parameter value (`exrCompression`).
    pub fn name(self) -> &'static str {
        match self {
            ExrCompression::None => "none",
            ExrCompression::Rle => "rle",
            ExrCompression::Zips => "zips",
            ExrCompression::Zip => "zip",
            ExrCompression::Piz => "piz",
            ExrCompression::Pxr24 => "pxr24",
            ExrCompression::B44 => "b44",
            ExrCompression::B44a => "b44a",
            ExrCompression::Dwaa => "dwaa",
            ExrCompression::Dwab => "dwab",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ExrCompression::None => "None",
            ExrCompression::Rle => "RLE",
            ExrCompression::Zips => "ZIPS (1 scan line)",
            ExrCompression::Zip => "ZIP (16 scan lines)",
            ExrCompression::Piz => "PIZ",
            ExrCompression::Pxr24 => "PXR24",
            ExrCompression::B44 => "B44",
            ExrCompression::B44a => "B44A",
            ExrCompression::Dwaa => "DWAA",
            ExrCompression::Dwab => "DWAB",
        }
    }
    /// Whether the written samples can differ from the rendered ones at `depth` (half float is
    /// already rounded from the 32-bit render; that rounding is not counted here).
    pub fn is_lossy(self, depth: ExrBitDepth) -> bool {
        match self {
            ExrCompression::None | ExrCompression::Rle | ExrCompression::Zips | ExrCompression::Zip | ExrCompression::Piz => false,
            ExrCompression::Pxr24 => depth == ExrBitDepth::Float,
            ExrCompression::B44 | ExrCompression::B44a => depth == ExrBitDepth::Half,
            ExrCompression::Dwaa | ExrCompression::Dwab => true,
        }
    }
    /// Whether the method leaves the samples uncompressed at `depth` (B44 and B44A pack only half
    /// floats).
    pub fn stores_uncompressed(self, depth: ExrBitDepth) -> bool {
        self == ExrCompression::None || (matches!(self, ExrCompression::B44 | ExrCompression::B44a) && depth == ExrBitDepth::Float)
    }
    /// Parse a compression name: `none`/`uncompressed`, `rle`, `zips`/`zip1` (Nuke's "Zip (1
    /// scanline)"), `zip`/`zip16`,
    /// `piz`, `pxr24`, `b44`, `b44a`, `dwaa`, `dwab` (any case).
    pub fn from_name(s: &str) -> Option<ExrCompression> {
        let n = s.to_ascii_lowercase().replace([' ', '-', '_', '(', ')'], "");
        match n.as_str() {
            "uncompressed" | "off" => Some(ExrCompression::None),
            "zip1" | "zips1scanline" | "zip1scanline" | "zip1scanlines" => Some(ExrCompression::Zips),
            "zip16" | "zip16scanlines" => Some(ExrCompression::Zip),
            _ => ExrCompression::ALL.into_iter().find(|c| c.name() == n),
        }
    }
}

/// OpenEXR sequence sample type: 16-bit half float (the usual VFX interchange) or 32-bit float.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExrBitDepth {
    Half,
    #[default]
    Float,
}

impl ExrBitDepth {
    pub const ALL: [ExrBitDepth; 2] = [ExrBitDepth::Half, ExrBitDepth::Float];
    /// The parameter value (`exrBitDepth`).
    pub fn name(self) -> &'static str {
        match self {
            ExrBitDepth::Half => "half",
            ExrBitDepth::Float => "float",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ExrBitDepth::Half => "16-bit Half Float",
            ExrBitDepth::Float => "32-bit Float",
        }
    }
    pub fn bits(self) -> u32 {
        match self {
            ExrBitDepth::Half => 16,
            ExrBitDepth::Float => 32,
        }
    }
    /// Parse `half`/`16`/`f16` or `float`/`32`/`f32` (any case).
    pub fn from_name(s: &str) -> Option<ExrBitDepth> {
        match s.to_ascii_lowercase().replace([' ', '-', '_'], "").as_str() {
            "half" | "16" | "f16" | "16bit" | "halffloat" | "16bithalffloat" => Some(ExrBitDepth::Half),
            "float" | "32" | "f32" | "32bit" | "full" | "fullfloat" | "32bitfloat" => Some(ExrBitDepth::Float),
            _ => None,
        }
    }
}

/// HEVC / AV1 profile: 8-bit (HEVC Main, AV1 Main 8-bit) or 10-bit (HEVC Main 10, AV1 Main 10-bit).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodecProfile {
    #[default]
    Main,
    Main10,
}

impl CodecProfile {
    pub const ALL: [CodecProfile; 2] = [CodecProfile::Main, CodecProfile::Main10];
    pub fn label(self) -> &'static str {
        match self {
            CodecProfile::Main => "Main",
            CodecProfile::Main10 => "Main 10",
        }
    }
    pub fn bit_depth(self) -> u8 {
        match self {
            CodecProfile::Main => 8,
            CodecProfile::Main10 => 10,
        }
    }
    pub fn from_name(s: &str) -> Option<CodecProfile> {
        match s.to_ascii_lowercase().replace([' ', '-', '_'], "").as_str() {
            "main" | "main8" | "8" | "8bit" => Some(CodecProfile::Main),
            "main10" | "10" | "10bit" => Some(CodecProfile::Main10),
            _ => None,
        }
    }
}

/// HEVC / AV1 rate control: a target bitrate ([`OutputModule::bitrate_kbps`]) or constant
/// quality ([`VideoCodecOptions::quality`], CRF-like).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateControlMode {
    #[default]
    Bitrate,
    Quality,
}

impl RateControlMode {
    pub fn label(self) -> &'static str {
        match self {
            RateControlMode::Bitrate => "Target Bitrate",
            RateControlMode::Quality => "Constant Quality",
        }
    }
    pub fn from_name(s: &str) -> Option<RateControlMode> {
        match s.to_ascii_lowercase().replace([' ', '-', '_'], "").as_str() {
            "bitrate" | "vbr" | "abr" | "targetbitrate" => Some(RateControlMode::Bitrate),
            "quality" | "crf" | "cq" | "constantquality" | "qp" => Some(RateControlMode::Quality),
            _ => None,
        }
    }
}

/// Video codec options of the HEVC and AV1 formats (and AV1 in WebM).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoCodecOptions {
    pub profile: CodecProfile,
    /// Level × 10 (`41` = level 4.1); `None` picks the lowest level that fits the frame size and rate.
    pub level: Option<u8>,
    pub rate_control: RateControlMode,
    /// Constant-quality setting 1–100 (100 ≈ visually lossless), used with [`RateControlMode::Quality`].
    pub quality: u8,
}

impl Default for VideoCodecOptions {
    fn default() -> Self {
        VideoCodecOptions { profile: CodecProfile::Main, level: None, rate_control: RateControlMode::Bitrate, quality: 70 }
    }
}

impl VideoCodecOptions {
    /// HEVC levels (× 10) offered in the UI (Main tier).
    pub const HEVC_LEVELS: [u8; 13] = [10, 20, 21, 30, 31, 40, 41, 50, 51, 52, 60, 61, 62];
    /// AV1 levels (× 10) offered in the UI.
    pub const AV1_LEVELS: [u8; 14] = [20, 21, 30, 31, 40, 41, 50, 51, 52, 53, 60, 61, 62, 63];
    /// HEVC QP (0–51) for the constant-quality setting.
    pub fn hevc_qp(&self) -> u8 {
        (4.0 + (100 - self.quality.clamp(1, 100)) as f64 * 0.45).round() as u8
    }
    /// AV1 `base_q_idx` (1–255) for the constant-quality setting.
    pub fn av1_qindex(&self) -> u8 {
        (4.0 + (100 - self.quality.clamp(1, 100)) as f64 * 2.4).round() as u8
    }
    /// `general_level_idc` (30 × level).
    pub fn hevc_level_idc(&self) -> Option<u8> {
        self.level.map(|l| l.saturating_mul(3))
    }
    /// AV1 `seq_level_idx`: (major − 2) × 4 + minor.
    pub fn av1_level_idx(&self) -> Option<u8> {
        self.level.map(|l| ((l / 10).clamp(2, 7) - 2) * 4 + (l % 10).min(3))
    }
    pub fn level_label(&self) -> String {
        match self.level {
            None => "Auto".into(),
            Some(l) => format!("{}.{}", l / 10, l % 10),
        }
    }
    /// Parse `"auto"`, `"4.1"`, `"41"` (level × 10). `None` when unparsable; `Some(None)` = auto.
    pub fn parse_level(s: &str) -> Option<Option<u8>> {
        let s = s.trim().to_ascii_lowercase();
        if s == "auto" || s.is_empty() {
            return Some(None);
        }
        let v: f64 = s.trim_start_matches('l').parse().ok()?;
        let l = if v >= 10.0 { v.round() } else { (v * 10.0).round() };
        (10.0..=73.0).contains(&l).then_some(Some(l as u8))
    }
}

/// The video codec of a WebM output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WebmVideoCodec {
    #[default]
    Vp9,
    /// AV1 (`V_AV1`) with the [`OutputModule::codec`] options; no alpha.
    Av1,
}

impl WebmVideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            WebmVideoCodec::Vp9 => "VP9",
            WebmVideoCodec::Av1 => "AV1",
        }
    }
}

/// Opus coding application: general audio (music and mixed content) or voice (speech-tuned
/// SILK / hybrid coding at low bitrates).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpusApplication {
    #[default]
    Audio,
    Voip,
}

impl OpusApplication {
    pub fn label(self) -> &'static str {
        match self {
            OpusApplication::Audio => "Audio",
            OpusApplication::Voip => "Voice",
        }
    }
}

/// Integer sample width in PNG and TIFF sequences. Existing modules keep their
/// dithered 8-bit output even when the render depth is higher.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StillBitDepth {
    #[default]
    Bpc8,
    Bpc16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputModule {
    /// The template this module came from ("" or "Custom" once edited).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub format: OutputFormat,
    pub channels: Channels,
    /// Color: straight or premultiplied RGB with alpha.
    pub alpha_mode: AlphaMode,
    /// Output path or template (see the module docs).
    pub output: String,
    /// JPEG / WebM quality 1–100.
    pub quality: u8,
    /// H.264 target bitrate (and WebM's when `webm_bitrate`; HEVC / AV1 with [`RateControlMode::Bitrate`]).
    pub bitrate_kbps: u32,
    pub h264_preset: H264Preset,
    /// WebM: rate control by `bitrate_kbps` instead of `quality`.
    pub webm_bitrate: bool,
    /// Movies: frames between key frames (0 = automatic, two seconds).
    pub keyframe_interval: u32,
    pub prores_profile: ProResProfile,
    /// OpenEXR sequence: compression (scan lines).
    pub exr_compression: ExrCompression,
    /// OpenEXR sequence: half or 32-bit float samples.
    pub exr_bit_depth: ExrBitDepth,
    pub still_bit_depth: StillBitDepth,
    pub crop: Crop,
    pub resize: Resize,
    pub audio: AudioOutput,
    pub audio_sample_rate: u32,
    /// 1 (mono) or 2 (stereo).
    pub audio_channels: u8,
    pub audio_format: AudioFormat,
    /// GIF: loop forever.
    pub gif_loop: bool,
    /// HEVC / AV1 options.
    pub codec: VideoCodecOptions,
    /// WebM video codec.
    pub webm_codec: WebmVideoCodec,
    /// WebM Opus audio bitrate (stereo total), kbit/s.
    pub opus_bitrate_kbps: u32,
    pub opus_application: OpusApplication,
    /// Legacy field. No writer embeds a project link, even for older projects that saved it as on.
    #[serde(skip_deserializing)]
    pub include_project_link: bool,
}

/// Software H.264 compression effort. Speed also avoids frame reordering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum H264Preset {
    Speed,
    #[default]
    Balanced,
    Quality,
}

impl Default for OutputModule {
    fn default() -> Self {
        OutputModule {
            name: String::new(),
            format: OutputFormat::H264,
            channels: Channels::Rgb,
            alpha_mode: AlphaMode::Straight,
            output: DEFAULT_TEMPLATE.into(),
            quality: 90,
            bitrate_kbps: 10_000,
            h264_preset: H264Preset::Balanced,
            webm_bitrate: false,
            keyframe_interval: 0,
            prores_profile: ProResProfile::Hq,
            exr_compression: ExrCompression::Zip,
            exr_bit_depth: ExrBitDepth::Float,
            still_bit_depth: StillBitDepth::default(),
            crop: Crop::default(),
            resize: Resize::default(),
            audio: AudioOutput::Auto,
            audio_sample_rate: 48_000,
            audio_channels: 2,
            audio_format: AudioFormat::S16,
            gif_loop: true,
            codec: VideoCodecOptions::default(),
            webm_codec: WebmVideoCodec::Vp9,
            opus_bitrate_kbps: 192,
            opus_application: OpusApplication::Audio,
            include_project_link: false,
        }
    }
}

impl OutputModule {
    /// Total AAC target for the mono or stereo track written to MP4.
    pub fn aac_target_kbps(&self) -> u32 {
        AAC_KBPS_PER_CHANNEL * if self.audio_channels == 1 { 1 } else { 2 }
    }

    /// Only the 4444 profiles can store RGB + Alpha. Keep an explicit XQ selection.
    pub fn effective_prores_profile(&self) -> ProResProfile {
        if self.channels == Channels::Rgba && !self.prores_profile.is_4444() { ProResProfile::P4444 } else { self.prores_profile }
    }

    /// Bits per colour channel (or per audio-only sample) written by this specific module.
    pub fn output_bits(&self) -> u32 {
        match self.format {
            OutputFormat::PngSequence | OutputFormat::TiffSequence => match self.still_bit_depth {
                StillBitDepth::Bpc8 => 8,
                StillBitDepth::Bpc16 => 16,
            },
            OutputFormat::ExrSequence => self.exr_bit_depth.bits(),
            OutputFormat::Wav | OutputFormat::Aiff => match self.audio_format {
                AudioFormat::S16 => 16,
                AudioFormat::S24 => 24,
                AudioFormat::F32 => 32,
            },
            OutputFormat::ProRes => {
                if self.effective_prores_profile().is_4444() {
                    12
                } else {
                    10
                }
            }
            OutputFormat::WebM if self.webm_codec == WebmVideoCodec::Vp9 => 8,
            OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM => self.codec.profile.bit_depth().into(),
            fixed => fixed.bit_depths()[0],
        }
    }

    /// The size of the frames this module writes for frames rendered at `w`×`h` with render
    /// scale `scale`: after Crop and Resize (before codec rounding).
    pub fn frame_size(&self, w: u32, h: u32, scale: f64) -> (u32, u32) {
        let (t, l, b, r) = self.crop.edges(w, h, scale);
        let cw = (w as i32).saturating_sub(l).saturating_sub(r).max(1) as u32;
        let ch = (h as i32).saturating_sub(t).saturating_sub(b).max(1) as u32;
        if !self.resize.enabled {
            return (cw, ch);
        }
        let (mut rw, mut rh) = (self.resize.width.max(1), self.resize.height.max(1));
        if self.resize.lock_aspect {
            // Width rules; height follows the cropped frame's aspect.
            rh = ((rw as f64 * ch as f64 / cw as f64).round() as u32).max(1);
        }
        rw = rw.min(MAX_OUTPUT_SIDE as u32);
        rh = rh.min(MAX_OUTPUT_SIDE as u32);
        (rw, rh)
    }
    /// The written frame size of an item (Render Settings resolution, Crop, Resize, codec
    /// rounding).
    pub fn output_size(&self, comp: &Comp, settings: &RenderSettings) -> (u32, u32) {
        let (w, h) = settings.output_size(comp);
        let (w, h) = self.frame_size(w, h, settings.effective_scale(comp));
        self.format.coded_size(w, h)
    }
    /// Every setting as `(label, value)` lines (render logs).
    pub fn describe(&self) -> Vec<(&'static str, String)> {
        let mut v = vec![
            ("Template", if self.name.is_empty() { "Custom".into() } else { self.name.clone() }),
            ("Format", if self.format == OutputFormat::WebM { format!("WebM ({} + Opus)", self.webm_codec.label()) } else { self.format.label().into() }),
            ("Channels", self.channels.label().into()),
            ("Output To", self.output.clone()),
        ];
        if self.format != OutputFormat::ExrSequence && !self.format.is_audio_only() {
            v.push(("Bit Depth", format!("{} bpc", self.output_bits())));
        }
        if self.channels == Channels::Rgba {
            v.insert(3, ("Color", format!("{:?}", self.alpha_mode)));
        }
        match self.format {
            OutputFormat::H264 => {
                v.push(("Bitrate", format!("{} kbps", self.bitrate_kbps)));
                if self.h264_preset != H264Preset::Balanced {
                    v.push(("Encoder Preset", format!("{:?}", self.h264_preset)));
                }
            }
            OutputFormat::ProRes => v.push(("Codec", self.effective_prores_profile().label().into())),
            OutputFormat::ExrSequence => {
                v.push(("Compression", self.exr_compression_label()));
                v.push(("Bit Depth", self.exr_bit_depth.label().into()));
            }
            OutputFormat::WebM if self.webm_bitrate => v.push(("Bitrate", format!("{} kbps", self.bitrate_kbps))),
            OutputFormat::WebM | OutputFormat::JpegSequence => v.push(("Quality", self.quality.to_string())),
            _ => {}
        }
        if self.crop.enabled {
            let c = &self.crop;
            v.push((
                "Crop",
                if c.use_roi { format!("Region of Interest {:?}", c.roi) } else { format!("T {} L {} B {} R {}", c.top, c.left, c.bottom, c.right) },
            ));
        }
        if self.resize.enabled {
            let r = &self.resize;
            v.push(("Resize", format!("{}×{} ({:?} quality{})", r.width, r.height, r.quality, if r.lock_aspect { ", aspect locked" } else { "" })));
        }
        if self.format.supports_audio() {
            let codec = match self.format {
                OutputFormat::WebM => format!("Opus {} kbps", self.opus_bitrate_kbps.clamp(6, 510)),
                OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 => format!("AAC target {} kbps (fixed)", self.aac_target_kbps()),
                _ => self.audio_format.label().to_string(),
            };
            v.push((
                "Audio Output",
                format!(
                    "{:?} · {} Hz · {} · {}",
                    self.audio,
                    if self.format == OutputFormat::WebM { OPUS_RATE } else { self.audio_sample_rate },
                    if self.audio_channels == 1 { "Mono" } else { "Stereo" },
                    codec
                ),
            ));
        }
        v.push(("Include Project Link", "Unsupported".into()));
        v
    }
    pub fn for_format(format: OutputFormat) -> OutputModule {
        let mut m = OutputModule { format, ..Default::default() };
        if format.is_sequence() {
            m.output = DEFAULT_SEQUENCE_TEMPLATE.into();
        }
        m
    }
    /// Change the format, keeping the output name but fixing its extension / frame-number token.
    pub fn set_format(&mut self, format: OutputFormat) {
        let old = self.format;
        self.format = format;
        if !self.supports_alpha() && self.channels == Channels::Rgba {
            self.channels = Channels::Rgb;
        }
        if self.output.contains("[fileExtension]") {
            if format.is_sequence() && !self.output.contains('#') {
                self.output = self.output.replace(".[fileExtension]", "_[#####].[fileExtension]");
            } else if !format.is_sequence() && old.is_sequence() {
                self.output = self.output.replace("_[#####]", "").replace("[#####]", "");
            }
            return;
        }
        let mut stem = format.output_stem(&self.output).to_string();
        if format.is_sequence() && !stem.contains('#') {
            stem.push_str("_[#####]");
        } else if !format.is_sequence() {
            stem = stem.replace("_[#####]", "").replace("[#####]", "");
        }
        self.output = format!("{stem}.{}", format.extension());
    }
    /// The OpenEXR compression's label, marked when it is lossy at the module's bit depth or, for
    /// B44 / B44A at 32-bit float, stores the samples uncompressed.
    pub fn exr_compression_label(&self) -> String {
        let (c, d) = (self.exr_compression, self.exr_bit_depth);
        if c.is_lossy(d) {
            format!("{} (lossy)", c.label())
        } else if c != ExrCompression::None && c.stores_uncompressed(d) {
            format!("{} (uncompressed at float)", c.label())
        } else {
            c.label().into()
        }
    }
    /// Whether this module can write alpha (the format can, and WebM uses VP9).
    pub fn supports_alpha(&self) -> bool {
        self.format.supports_alpha() && !(self.format == OutputFormat::WebM && self.webm_codec == WebmVideoCodec::Av1)
    }
    /// The key-frame interval in frames at `fps` ([`OutputModule::keyframe_interval`]; automatic: 2 s).
    pub fn keyint(&self, fps: f64) -> u32 {
        if self.keyframe_interval > 0 { self.keyframe_interval } else { (fps * 2.0).round().max(1.0) as u32 }
    }
    /// Codec options summary: `Main · 10000 kbps · Level Auto · Key every auto`.
    fn codec_summary(&self) -> String {
        let c = &self.codec;
        let rate = match c.rate_control {
            RateControlMode::Bitrate => format!("{} kbps", self.bitrate_kbps),
            RateControlMode::Quality => format!("Quality {}", c.quality),
        };
        let gop = if self.keyframe_interval == 0 { "auto".to_string() } else { self.keyframe_interval.to_string() };
        format!("{} · {rate} · Level {} · Key every {gop}", c.profile.label(), c.level_label())
    }
    /// One-line summary shown next to "Output Module:".
    pub fn summary(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let ch = self.channels.label();
        match self.format {
            OutputFormat::H264 => format!("H.264 · {} kbps", self.bitrate_kbps),
            OutputFormat::ProRes => format!("{} · {ch}", self.effective_prores_profile().label()),
            OutputFormat::Hevc | OutputFormat::Av1 => format!("{} · {}", self.format.label(), self.codec_summary()),
            OutputFormat::PngSequence | OutputFormat::TiffSequence if self.still_bit_depth == StillBitDepth::Bpc16 => {
                format!("{} · 16 bpc · {ch}", self.format.label())
            }
            OutputFormat::ExrSequence => format!("{} · {} · {} · {ch}", self.format.label(), self.exr_compression_label(), self.exr_bit_depth.label()),
            OutputFormat::WebM if self.webm_codec == WebmVideoCodec::Av1 => {
                format!("WebM (AV1 + Opus {} kbps) · {}", self.opus_bitrate_kbps, self.codec_summary())
            }
            f => format!("{} · {ch}", f.label()),
        }
    }
}

/// Render Queue item status (the Status column).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum RenderStatus {
    /// Render checkbox off.
    Unqueued,
    #[default]
    Queued,
    NeedsOutput,
    Rendering,
    Done,
    UserStopped,
    Failed(String),
}

impl RenderStatus {
    /// What the reason of an item starts with when the render preflight refused it for footage
    /// that cannot be read.
    pub const FOOTAGE_REFUSAL: &'static str = "Footage cannot be read:";

    /// Whether the item was refused for footage that cannot be read, so rendering it anyway
    /// (`allowMissing`) is an option.
    pub fn footage_refused(&self) -> bool {
        matches!(self, RenderStatus::Failed(why) if why.starts_with(Self::FOOTAGE_REFUSAL))
    }

    pub fn label(&self) -> &str {
        match self {
            RenderStatus::Unqueued => "Unqueued",
            RenderStatus::Queued => "Queued",
            RenderStatus::NeedsOutput => "Needs Output",
            RenderStatus::Rendering => "Rendering",
            RenderStatus::Done => "Done",
            RenderStatus::UserStopped => "User Stopped",
            RenderStatus::Failed(_) => "Failed",
        }
    }
}

/// Where one export's time went, and what it ran on (the render log's summary line, #3713).
/// The stages overlap (the encoder works on one batch while the next renders), so the
/// `*_seconds` are each stage's busy time and not a sum; none of them is more than `wall_seconds`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderTiming {
    /// The whole job, start to end.
    pub wall_seconds: f64,
    /// Time rendering frames (the compositor, including the conversion to the encoder's pixels).
    /// For formats that encode and write inside the frame loop (image sequences) it also holds
    /// the encoding and writing: `encode_seconds` and `write_seconds` are `None`.
    pub render_seconds: f64,
    /// Time in the video encoder (`None`: not measured apart from rendering).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encode_seconds: Option<f64>,
    /// Time writing and muxing the output file (`None`: not measured apart from rendering).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_seconds: Option<f64>,
    /// Time in an encoder that writes as it encodes (GIF): encoding and writing are not apart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encode_write_seconds: Option<f64>,
    /// Time mixing and encoding the audio track (`None`: no separate audio stage).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_seconds: Option<f64>,
    pub frames: u64,
    /// Frames per second of wall time over the whole job.
    pub frames_per_second: f64,
    /// The compositor chosen when the job started, why, and the GPU adapter attached then. Frames
    /// that later fell back to the CPU are counted in `gpu_fallback_frames`, not in this label.
    pub renderer: String,
    /// Frames asked of the GPU compositor that fell back to the CPU because the GPU became
    /// unavailable after the job started (0: none).
    #[serde(skip_serializing_if = "is_zero")]
    pub gpu_fallback_frames: u64,
    /// The encoder: name, software or hardware, codec settings.
    pub encoder: String,
}

impl RenderTiming {
    /// The one-line summary for the render log.
    pub fn summary(&self) -> String {
        let head = format!("export took {:.2} s for {} frames ({:.2} frames/s)", self.wall_seconds, self.frames, self.frames_per_second);
        self.line(&head)
    }

    /// The summary of a job that was stopped or failed `how` (the frames done are not counted).
    pub fn summary_of_unfinished(&self, how: &str) -> String {
        self.line(&format!("export {how} after {:.2} s", self.wall_seconds))
    }

    fn line(&self, head: &str) -> String {
        let (r, mut s) = (self.render_seconds, String::new());
        if self.encode_seconds.is_none() && self.write_seconds.is_none() && self.encode_write_seconds.is_none() {
            s.push_str(&format!("rendering, encoding and writing measured together {r:.2} s"));
        } else if self.encode_write_seconds.is_some() {
            // The GIF palette is quantised on the render threads, so it counts as rendering.
            s.push_str(&format!("rendering frames (GIF: including palette quantizing) {r:.2} s"));
        } else if r > 0.0 {
            s.push_str(&format!("rendering frames {r:.2} s"));
        }
        for (label, v) in [
            ("encoder", self.encode_seconds),
            ("writing output", self.write_seconds),
            ("encoding and writing output measured together", self.encode_write_seconds),
            ("audio", self.audio_seconds),
        ] {
            if let Some(v) = v {
                s.push_str(&format!("{}{label} {v:.2} s", if s.is_empty() { "" } else { ", " }));
            }
        }
        let stages = s;
        let fallback = match (self.gpu_fallback_frames, self.frames) {
            (0, _) => String::new(),
            (n, 0) => format!(". Later GPU fallback: {n} frames rendered on the CPU after the GPU became unavailable"),
            (n, m) => format!(". Later GPU fallback: {n} of {m} frames rendered on the CPU after the GPU became unavailable"),
        };
        format!(
            "{head}. Busy time per stage (the stages overlap, so this is not a sum): {stages}. Initial compositor: {}{fallback}. Encoder: {}",
            self.renderer, self.encoder
        )
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One output module segment of the most recent queue run. The frame
/// count records progress callbacks, not proof that files were published.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputOutcome {
    /// One-based positions in the render snapshot.
    pub module: usize,
    pub segment: usize,
    /// Resolved destination (number pattern for an image sequence).
    pub path: String,
    /// Sequence frame number at offset zero, absent for other formats.
    pub first_frame: Option<i64>,
    pub frames_total: u64,
    pub frames_done: u64,
    pub state: OutputState,
    pub seconds: f64,
    /// Reported by the exporter on success, including the first file of a sequence.
    pub file: Option<String>,
    pub bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OutputState {
    Rendering,
    Paused,
    Done,
    Failed(String),
    UserStopped,
    NotRun,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenderQueueItem {
    /// Stable id (unique within the queue).
    pub id: u64,
    pub comp: ItemId,
    /// The Render checkbox.
    pub render: bool,
    #[serde(default)]
    pub status: RenderStatus,
    #[serde(default)]
    pub settings: RenderSettings,
    #[serde(default)]
    pub output: OutputModule,
    /// Unix seconds when the last render of this item started.
    #[serde(default)]
    pub started: Option<u64>,
    /// Seconds the last render took.
    #[serde(default)]
    pub render_time: Option<f64>,
    /// Resolved path of the last render (first file for sequences).
    #[serde(default)]
    pub last_output: Option<String>,
    /// Where the last render's time went (see [`RenderTiming`]): of the first Output Module's
    /// export; the item's own Render Time covers all of its Output Modules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_timing: Option<RenderTiming>,
    /// Outcomes in dispatch order. Never use these as permission to skip files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_outputs: Vec<OutputOutcome>,
    /// Further Output Modules (Composition ▸ Add Output Module): the same frames are encoded
    /// once per module.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_outputs: Vec<OutputModule>,
    /// Post-Render Action of the first output module.
    #[serde(default, skip_serializing_if = "PostRenderAction::is_none")]
    pub post_render: PostRenderAction,
    /// The Log menu: what the render log next to the output records.
    #[serde(default, skip_serializing_if = "RenderLog::is_default")]
    pub log: RenderLog,
}

/// Render Queue item ▸ Log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderLog {
    /// A log only when the render fails.
    #[default]
    ErrorsOnly,
    /// Always: the result plus every Render Settings and Output Module setting.
    PlusSettings,
    /// Also one line per rendered frame.
    PlusPerFrameInfo,
}

impl RenderLog {
    pub const ALL: [RenderLog; 3] = [RenderLog::ErrorsOnly, RenderLog::PlusSettings, RenderLog::PlusPerFrameInfo];
    pub fn is_default(&self) -> bool {
        *self == RenderLog::ErrorsOnly
    }
    pub fn label(self) -> &'static str {
        match self {
            RenderLog::ErrorsOnly => "Errors Only",
            RenderLog::PlusSettings => "Plus Settings",
            RenderLog::PlusPerFrameInfo => "Plus Per Frame Info",
        }
    }
    pub fn parse(s: &str) -> Option<RenderLog> {
        match norm(s).as_str() {
            "errors" | "errorsonly" => Some(RenderLog::ErrorsOnly),
            "settings" | "plussettings" => Some(RenderLog::PlusSettings),
            "perframe" | "plusperframe" | "plusperframeinfo" | "frames" => Some(RenderLog::PlusPerFrameInfo),
            _ => None,
        }
    }
}

/// The render log's path for an output: next to it, `<name>_RenderLog.txt` (a sequence's
/// frame-number run is dropped).
pub fn log_path(output: &str) -> String {
    let p = std::path::Path::new(output);
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut stem = stem;
    if let Some(i) = stem.find('#') {
        // The run of `#`s, with its brackets when it has them (`[###]`, `[#####]`).
        let n = stem[i..].chars().take_while(|c| *c == '#').count();
        let (a, b) = if stem[..i].ends_with('[') && stem[i + n..].starts_with(']') { (i - 1, i + n + 1) } else { (i, i + n) };
        stem.replace_range(a..b, "");
    }
    let stem = stem.trim_end_matches(['_', '.', ' ']);
    let name = format!("{}_RenderLog.txt", if stem.is_empty() { "Render" } else { stem });
    match p.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(d) => d.join(name).to_string_lossy().to_string(),
        None => name,
    }
}

/// Estimated bytes per output frame, excluding any accompanying audio track.
pub fn bytes_per_frame(om: &OutputModule, w: u32, h: u32, fps: f64) -> f64 {
    payload_bytes_per_frame(om, w, h, fps, false)
}

/// Estimated payload for segmentation and quota selection. Use the written dimensions
/// and the active rate control. Quality modes have no target, so scale a nominal
/// 8 Mbps at 1080p by pixel count. PCM-only outputs always include audio.
pub fn payload_bytes_per_frame(om: &OutputModule, w: u32, h: u32, fps: f64, with_audio: bool) -> f64 {
    use ProResProfile::*;
    let fps = fps.max(crate::limits::MIN_FPS);
    let per_frame = |kbps: u32| f64::from(kbps) * 125.0 / fps;
    let px = (w as f64 * h as f64) / (1920.0 * 1080.0);
    let video = match om.format {
        OutputFormat::H264 => per_frame(om.bitrate_kbps.max(100)),
        OutputFormat::WebM if om.webm_codec == WebmVideoCodec::Vp9 => {
            let color = if om.webm_bitrate { per_frame(om.bitrate_kbps.max(50)) } else { per_frame(8000) * px };
            if om.channels == Channels::Rgba { color * 2.0 } else { color }
        }
        OutputFormat::Hevc | OutputFormat::Av1 | OutputFormat::WebM => match om.codec.rate_control {
            RateControlMode::Bitrate => per_frame(om.bitrate_kbps.max(50)),
            RateControlMode::Quality => per_frame(8000) * px,
        },
        OutputFormat::ProRes => {
            // Published ProRes target rates at 1080p29.97, scaled by frame size.
            // The encoder promotes alpha modules to 4444; estimate that profile.
            let profile = if om.channels == Channels::Rgba && !om.prores_profile.is_4444() { P4444 } else { om.prores_profile };
            let rate = match profile {
                Proxy => 45.0,
                Lt => 102.0,
                Standard => 147.0,
                Hq => 220.0,
                P4444 => 330.0,
                P4444Xq => 500.0,
            };
            rate * 125_000.0 * px / 29.97
        }
        // 24-bit RGB rows padded to even bytes, or 32-bit ARGB.
        OutputFormat::Uncompressed => {
            let bpp = if om.channels == Channels::Rgba { 4 } else { 3 };
            ((w as u64 * bpp).next_multiple_of(2) * h as u64) as f64
        }
        // An 18-byte header and 24-bit BGR, 32-bit BGRA or 8-bit grey (Alpha) pixels, uncompressed.
        OutputFormat::TargaSequence => {
            let bpp = match om.channels {
                Channels::Rgb => 3,
                Channels::Rgba => 4,
                Channels::Alpha => 1,
            };
            (18 + w as u64 * h as u64 * bpp) as f64
        }
        OutputFormat::Gif => w as f64 * h as f64 * 0.5,
        OutputFormat::Wav | OutputFormat::Aiff => 0.0,
        _ => w as f64 * h as f64 * 3.0,
    };
    if !(om.format.is_audio_only() || with_audio && om.format.is_movie()) {
        return video;
    }
    let audio = match om.format {
        OutputFormat::WebM => per_frame(om.opus_bitrate_kbps.clamp(6, 510)),
        OutputFormat::H264 | OutputFormat::Hevc | OutputFormat::Av1 => per_frame(om.aac_target_kbps()),
        _ => {
            let channels = if om.audio_channels == 1 { 1.0 } else { 2.0 };
            let bytes = match om.audio_format {
                AudioFormat::S16 => 2.0,
                AudioFormat::S24 => 3.0,
                AudioFormat::F32 => 4.0,
            };
            f64::from(om.audio_sample_rate.clamp(8_000, 192_000)) * channels * bytes / fps
        }
    };
    video + audio
}

/// Storage hook (Render Settings ▸ Use Storage Overflow): whether `bytes` more fit on the volume
/// holding `path`. The desktop app has no quota by default; tests and hosts with quotas supply
/// one.
pub trait StorageQuota: Send + Sync {
    fn has_room(&self, path: &str, bytes: u64) -> bool;
}

/// Project-wide Render Queue preferences.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderQueuePrefs {
    /// Notify when the render finishes (a sound and a notification in the desktop app).
    pub notify: bool,
    /// Storage overflow folders, used in order when the output volume is full.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub overflow_folders: Vec<String>,
}

impl RenderQueuePrefs {
    pub fn is_default(&self) -> bool {
        *self == RenderQueuePrefs::default()
    }
}

/// What happens after an item renders (Output Module ▸ Post-Render Action).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostRenderAction {
    #[default]
    None,
    /// Import the rendered file into the project.
    Import,
    /// Import it and replace every use of the rendered composition (Composition ▸ Pre-render).
    ImportAndReplace,
    /// Set the rendered file as the composition's proxy (File ▸ Create Proxy).
    SetProxy,
}

impl PostRenderAction {
    pub fn is_none(&self) -> bool {
        *self == PostRenderAction::None
    }
    pub fn label(self) -> &'static str {
        match self {
            PostRenderAction::None => "None",
            PostRenderAction::Import => "Import",
            PostRenderAction::ImportAndReplace => "Import & Replace Usage",
            PostRenderAction::SetProxy => "Set Proxy",
        }
    }
}

impl RenderQueueItem {
    pub fn new(id: u64, comp: ItemId) -> RenderQueueItem {
        RenderQueueItem {
            id,
            comp,
            render: true,
            status: RenderStatus::Queued,
            settings: RenderSettings::default(),
            output: OutputModule::default(),
            started: None,
            render_time: None,
            last_output: None,
            last_timing: None,
            last_outputs: Vec::new(),
            extra_outputs: vec![],
            post_render: PostRenderAction::None,
            log: RenderLog::ErrorsOnly,
        }
    }
    /// Every output module, the first one first.
    pub fn output_modules(&self) -> impl Iterator<Item = &OutputModule> {
        std::iter::once(&self.output).chain(self.extra_outputs.iter())
    }
    /// Will be rendered by the next Render.
    pub fn is_queued(&self) -> bool {
        self.render && matches!(self.status, RenderStatus::Queued)
    }
}

/// Values for template tokens.
pub struct TemplateVars<'a> {
    pub comp_name: &'a str,
    pub project_name: &'a str,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    pub start_frame: i64,
    pub end_frame: i64,
}

/// Expand template tokens (all but the `#` frame-number run).
pub fn expand_template(template: &str, format: OutputFormat, v: &TemplateVars) -> String {
    let fps = if (v.frame_rate - v.frame_rate.round()).abs() < 1e-6 { format!("{}", v.frame_rate.round() as i64) } else { format!("{:.2}", v.frame_rate) };
    template
        .replace("[compName]", &sanitize(v.comp_name))
        .replace("[projectName]", &sanitize(v.project_name))
        .replace("[fileExtension]", format.extension())
        .replace("[width]", &v.width.to_string())
        .replace("[height]", &v.height.to_string())
        .replace("[frameRate]", &fps)
        .replace("[startFrame]", &v.start_frame.to_string())
        .replace("[endFrame]", &v.end_frame.to_string())
        .replace("[outputModuleName]", format.label())
}

/// Replace the first run of `#` (optionally in brackets, `[####]`) with the zero-padded frame
/// number. Paths without a run get `_NNNNN` before the extension.
pub fn sequence_path(path: &str, frame: i64) -> String {
    let (before, width, after) = sequence_parts(path);
    format!("{before}{frame:0width$}{after}")
}

/// A sequence output path around its frame number: what comes before it, how many digits it is
/// padded to and what comes after (`out/a_[#####].png` → `out/a_`, 5, `.png`).
pub fn sequence_parts(path: &str) -> (String, usize, String) {
    if let Some(start) = path.find('#') {
        let len = path[start..].chars().take_while(|c| *c == '#').count();
        let (mut a, mut b) = (start, start + len);
        if a > 0 && path.as_bytes().get(a - 1) == Some(&b'[') && path.as_bytes().get(b) == Some(&b']') {
            a -= 1;
            b += 1;
        }
        return (path[..a].to_string(), len, path[b..].to_string());
    }
    let p = std::path::Path::new(path);
    match p.extension() {
        Some(ext) => (format!("{}_", p.with_extension("").to_string_lossy()), 5, format!(".{}", ext.to_string_lossy())),
        None => (format!("{path}_"), 5, String::new()),
    }
}

/// The frame number `candidate` is the file of, when `path` (a sequence output path) writes it:
/// the inverse of [`sequence_path`].
pub fn sequence_frame(path: &str, candidate: &str) -> Option<i64> {
    let (before, width, after) = sequence_parts(path);
    let digits = candidate.strip_prefix(before.as_str())?.strip_suffix(after.as_str())?;
    let frame: i64 = digits.parse().ok()?;
    (format!("{frame:0width$}") == digits).then_some(frame)
}

/// `template` with `_n` added to the name: before the frame-number run of a sequence, else before
/// the extension (`[compName].[fileExtension]` → `[compName]_1.[fileExtension]`,
/// `[compName]_[#####].[fileExtension]` → `[compName]_1_[#####].[fileExtension]`).
pub fn numbered_template(template: &str, n: u32) -> String {
    let at = match template.find('#') {
        Some(hash) => {
            // The run's `[`, then the separator that sets it off from the name.
            let run = if template[..hash].ends_with('[') { hash - 1 } else { hash };
            if template[..run].ends_with(['_', '-', '.', ' ']) { run - 1 } else { run }
        }
        None => {
            let name = template.rfind(['/', '\\']).map_or(0, |i| i + 1);
            template[name..].rfind('.').map_or(template.len(), |i| name + i)
        }
    };
    format!("{}_{n}{}", &template[..at], &template[at..])
}

/// Make a name safe as a file name component.
pub fn sanitize(name: &str) -> String {
    let mut s: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    // At most a file name's worth (255 UTF-8 bytes, whole characters only): a template repeating
    // a long name token must not expand to gigabytes. A cut name ends in a hash of the whole
    // name so long names that share a prefix stay distinct.
    if s.len() > 255 {
        // shortcut: 64-bit FNV-1a, not collision-resistant against crafted names; use a real hash if names become untrusted keys.
        let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let mut end = 255 - 17;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str(&format!("-{hash:016x}"));
    }
    // `.` and `..` would name the folder itself or its parent when the token is a path component.
    if !s.is_empty() && s.chars().all(|c| c == '.') { "_".repeat(s.len()) } else { s }
}

#[cfg(test)]
mod tests {
    #[test]
    fn crop_padding_stays_within_the_largest_output_frame() {
        use super::*;
        let crop = |top, left, bottom, right| Crop { enabled: true, top, left, bottom, right, ..Default::default() };
        let m = |c: Crop| OutputModule { crop: c, ..Default::default() };
        // Saved edges padding by billions of pixels: the frame stops at the cap.
        assert_eq!(m(crop(i32::MIN, i32::MIN, i32::MIN, i32::MIN)).frame_size(100, 50, 1.0), (30_000, 30_000));
        assert_eq!(m(crop(-20_000, 0, -20_000, -1)).frame_size(100, 50, 1.0), (101, 30_000));
        // Ordinary crops and pads are unchanged.
        assert_eq!(crop(1, -2, 3, 4).edges(100, 50, 1.0), (1, -2, 3, 4));
        // A mixed pair beyond the side that still ends within the cap is kept as saved (50 px).
        assert_eq!(crop(0, 150, 0, -100).edges(100, 50, 1.0), (0, 150, 0, -100));
        assert_eq!(m(crop(0, 150, 0, -100)).frame_size(100, 50, 1.0), (50, 50));
        assert_eq!(m(crop(10, 10, 10, 10)).frame_size(100, 50, 1.0), (80, 30));
        assert_eq!(m(crop(i32::MAX, 0, 0, 0)).frame_size(100, 50, 1.0), (100, 1));
    }

    use super::*;

    #[test]
    fn sanitize_limits_the_name_in_bytes() {
        // 255 two-byte characters are cut to whole characters plus a 17-byte hash suffix.
        let s = sanitize(&"é".repeat(255));
        assert!(s.len() <= 255 && s.len() > 235, "{}", s.len());
        assert!(s.starts_with("éé") && s.is_char_boundary(s.len() - 17));
        // Names that share their first 255 bytes stay distinct, and a name that fits is untouched.
        let (a, b) = (sanitize(&format!("{}A", "界".repeat(85))), sanitize(&format!("{}B", "界".repeat(85))));
        assert_ne!(a, b);
        assert!(a.len() <= 255 && b.len() <= 255);
        assert_eq!(sanitize(&"n".repeat(255)), "n".repeat(255));
        assert_eq!(sanitize(&"é".repeat(127)), "é".repeat(127));
    }

    #[test]
    fn templates_and_sequences() {
        let v = TemplateVars { comp_name: "Main/Title", project_name: "P", width: 1920, height: 1080, frame_rate: 29.97, start_frame: 0, end_frame: 9 };
        assert_eq!(expand_template(DEFAULT_TEMPLATE, OutputFormat::H264, &v), "Main_Title.mp4");
        // A dot-only name is not a parent-folder component; a long one is cut to a file name.
        for name in ["..", "."] {
            let v = TemplateVars { comp_name: name, ..v };
            assert_eq!(expand_template("out/[compName]/x.[fileExtension]", OutputFormat::Gif, &v), format!("out/{}/x.gif", "_".repeat(name.len())));
        }
        let long = "n".repeat(100_000);
        let v2 = TemplateVars { comp_name: &long, ..v };
        assert_eq!(expand_template(&"[compName]".repeat(100), OutputFormat::Gif, &v2).len(), 255 * 100);
        assert_eq!(expand_template("[compName]_[width]x[height]@[frameRate].[fileExtension]", OutputFormat::Gif, &v), "Main_Title_1920x1080@29.97.gif");
        assert_eq!(sequence_path("out/a_[#####].png", 42), "out/a_00042.png");
        assert_eq!(sequence_path("a###.tif", 7), "a007.tif");
        assert_eq!(sequence_path("a.png", 3), "a_00003.png");
    }

    /// `sequence_frame` reads back what `sequence_path` writes, and nothing else.
    #[test]
    fn sequence_frames_read_back() {
        for path in ["out/a_[#####].png", "a###.tif", "a.png", "/x/[compName]/shot_[##].exr", "noext", "dir.v2/clip"] {
            for frame in [0, 7, 42, 99_999, 123_456, -3] {
                assert_eq!(sequence_frame(path, &sequence_path(path, frame)), Some(frame), "{path} {frame}");
            }
        }
        let (before, width, after) = sequence_parts("out/a_[#####].png");
        assert_eq!((before.as_str(), width, after.as_str()), ("out/a_", 5, ".png"));
        let (before, width, after) = sequence_parts("a.png");
        assert_eq!((before.as_str(), width, after.as_str()), ("a_", 5, ".png"));
        // Other numbers, other widths, other names are not frames of the sequence.
        assert_eq!(sequence_frame("a_[#####].png", "a_0042.png"), None, "padded to four");
        assert_eq!(sequence_frame("a_[####].png", "a_+042.png"), None, "a sign is not padding");
        assert_eq!(sequence_frame("a_[#####].png", "a_00042.jpg"), None);
        assert_eq!(sequence_frame("a_[#####].png", "b_00042.png"), None);
        assert_eq!(sequence_frame("a_[#####].png", "a_00x42.png"), None);
        assert_eq!(sequence_frame("a_[#####].png", "a_.png"), None);
        assert_eq!(sequence_frame("a_[#####].png", "a_99999999999999999999.png"), None, "too big for a frame number");
    }

    #[test]
    fn numbered_templates() {
        assert_eq!(numbered_template(DEFAULT_TEMPLATE, 1), "[compName]_1.[fileExtension]");
        assert_eq!(numbered_template(DEFAULT_SEQUENCE_TEMPLATE, 2), "[compName]_2_[#####].[fileExtension]");
        assert_eq!(numbered_template("[compName]_frame.[fileExtension]", 3), "[compName]_frame_3.[fileExtension]");
        assert_eq!(numbered_template("out/[compName]###.png", 1), "out/[compName]_1###.png");
        assert_eq!(numbered_template("my.dir/clip", 4), "my.dir/clip_4", "a dot in a folder is not an extension");
        assert_eq!(numbered_template("clip.v2.mov", 1), "clip.v2_1.mov");
        assert_eq!(numbered_template("", 1), "_1");
        assert_eq!(numbered_template("#", 1), "_1#");
        assert_eq!(numbered_template("[#]", 1), "_1[#]");
        // A numbered default is still a default: it expands to the numbered name.
        let v = TemplateVars { comp_name: "footage", project_name: "P", width: 64, height: 36, frame_rate: 30.0, start_frame: 0, end_frame: 29 };
        assert_eq!(expand_template(&numbered_template(DEFAULT_TEMPLATE, 1), OutputFormat::H264, &v), "footage_1.mp4");
    }

    /// The Output Module menu sends each format by its enum name (`format!("{f:?}")`), so every
    /// name must parse back — `ExrSequence` did not, and picking OpenEXR in the menu silently did
    /// nothing (format, extension and frame-number token all stayed as they were).
    #[test]
    fn from_name_parses_every_debug_name() {
        for f in OutputFormat::ALL {
            assert_eq!(OutputFormat::from_name(&format!("{f:?}")), Some(f), "{f:?}");
        }
    }

    #[test]
    fn set_format_fixes_names() {
        let mut m = OutputModule::default();
        m.set_format(OutputFormat::PngSequence);
        assert_eq!(m.output, "[compName]_[#####].[fileExtension]");
        m.set_format(OutputFormat::ProRes);
        assert_eq!(m.output, DEFAULT_TEMPLATE);
        m.output = "/tmp/x.mov".into();
        m.set_format(OutputFormat::JpegSequence);
        assert_eq!(m.output, "/tmp/x_[#####].jpg");
    }

    /// Output names end in the format's extension exactly once (#293): a save dialog filtered to
    /// projects appended `.ecproj` (`Comp 1.mov.ecproj`, `Comp 1_00001.png.ecproj` for every
    /// frame), and a format change or a comp named `Comp 2.mov` doubled it (`Comp 2.mov.mov`).
    #[test]
    fn output_names_end_in_the_format_extension_once() {
        use OutputFormat::*;
        for (path, format, want) in [
            ("/out/Comp 1.mov.ecproj", ProRes, "/out/Comp 1.mov"),
            ("/out/Comp 1_[#####].png.ecproj", PngSequence, "/out/Comp 1_[#####].png"),
            ("/out/Comp 1.mov.ecprojx.ecproj", ProRes, "/out/Comp 1.mov"),
            ("/out/Comp 2.mov.mov", ProRes, "/out/Comp 2.mov"),
            ("/out/Comp 2.mov.mov.mov", ProRes, "/out/Comp 2.mov"),
            ("/out/render", ProRes, "/out/render.mov"),
            ("/out/frames_[#####]", PngSequence, "/out/frames_[#####].png"),
            ("/out/logo.png.mov", ProRes, "/out/logo.png.mov"),
            ("/out/v1.2", H264, "/out/v1.2.mp4"),
            ("/my.folder/Clip.MOV", ProRes, "/my.folder/Clip.MOV"),
            ("/out/x.mp4", Hevc, "/out/x.mp4"),
            ("[compName].[fileExtension]", ProRes, "[compName].[fileExtension]"),
        ] {
            assert_eq!(format.with_extension(path), want, "{path} as {format:?}");
        }
        assert_eq!(without_project_extension("C:/out/Comp 1.mov.ecproj"), "C:/out/Comp 1.mov");
        assert_eq!(without_project_extension("Comp 1.mov"), "Comp 1.mov");
        // Changing the format replaces one extension and drops the project one.
        let mut m = OutputModule { output: "/out/Comp 1.mov.ecproj".into(), ..OutputModule::for_format(ProRes) };
        m.set_format(H264);
        assert_eq!(m.output, "/out/Comp 1.mp4");
        m.output = "/out/Comp 2.mov.mov".into();
        m.set_format(ProRes);
        assert_eq!(m.output, "/out/Comp 2.mov");
        m.output = "/out/Comp 2.mov.ecproj".into();
        m.set_format(PngSequence);
        assert_eq!(m.output, "/out/Comp 2_[#####].png");
    }

    #[test]
    fn pulldown_cadence() {
        for p in &Pulldown::ALL[1..] {
            assert_eq!(p.pattern(), p.label(), "{p:?}");
        }
        // 2:3 cadence: ten fields carry four film frames; every output frame starts on film 0.
        for p in &Pulldown::ALL[1..] {
            let mut fields = vec![];
            for k in 0..10 {
                let (a, b) = p.fields(k).unwrap();
                fields.extend([a, b]);
            }
            assert_eq!(fields[0], 0, "{p:?}");
            assert!(fields.windows(2).all(|w| w[1] == w[0] || w[1] == w[0] + 1), "{p:?}: {fields:?}");
            // 20 fields = 8 film frames' worth of cadence (a phase may start or end mid-frame).
            assert!((7..=8).contains(&(*fields.last().unwrap() - fields[0])), "{p:?} {fields:?}");
            // Each film frame appears in 2 or 3 consecutive fields, alternating.
            let mut runs = vec![];
            let mut n = 1;
            for w in fields.windows(2) {
                if w[1] == w[0] {
                    n += 1;
                } else {
                    runs.push(n);
                    n = 1;
                }
            }
            assert!(runs[1..].iter().all(|r| *r == 2 || *r == 3), "{p:?}: {runs:?}");
            assert!(runs[1..].windows(2).all(|w| w[0] != w[1]), "2 and 3 alternate: {p:?}: {runs:?}");
        }
        // With field rendering at 29.97, film frames are 23.976 fps.
        let c = Comp::new(64, 48, FrameRate::new(30000, 1001), Tick::from_seconds_f64(2.0));
        let s = RenderSettings { field_render: FieldRender::UpperFirst, pulldown: Pulldown::Wssww, time_span: TimeSpan::LengthOfComp, ..Default::default() };
        let film = FrameRate::new(24000, 1001);
        match s.sample(&c, 1) {
            FrameSample::Fields { first, second, upper_first } => {
                assert!(upper_first);
                assert_eq!((first, second), (film.tick_of(0), film.tick_of(1)), "WSSWW: frame 1 is split between film frames 0 and 1");
            }
            f => panic!("{f:?}"),
        }
    }

    #[test]
    fn field_samples_are_half_a_frame_apart() {
        let c = Comp::new(64, 48, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
        let s = RenderSettings { field_render: FieldRender::LowerFirst, time_span: TimeSpan::LengthOfComp, ..Default::default() };
        assert_eq!(s.sample(&c, 3), FrameSample::Fields { first: Tick::from_seconds_f64(0.12), second: Tick::from_seconds_f64(0.14), upper_first: false });
        let p = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
        assert_eq!(p.sample(&c, 3), FrameSample::Progressive(Tick::from_seconds_f64(0.12)));
    }

    /// Frame-rate components too large to scale in i64 (an in-range ratio the rate cap keeps
    /// unchanged), and an output index past i64::MAX, must not overflow frame arithmetic.
    #[test]
    fn huge_frame_rate_does_not_overflow() {
        let c = Comp::new(64, 48, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
        for rate in [
            FrameRate::new(i64::MAX, 1),
            FrameRate::new(3_000_000_000_000_000_000, 2_000_000_000_000_000_000),
            FrameRate::new(3_000_000_000_000_000_001, 2_000_000_000_000_000_000),
        ] {
            for (field_render, pulldown) in
                [(FieldRender::Off, Pulldown::Off), (FieldRender::UpperFirst, Pulldown::Off), (FieldRender::UpperFirst, Pulldown::Wssww)]
            {
                let s = RenderSettings { frame_rate: Some(rate), field_render, pulldown, time_span: TimeSpan::LengthOfComp, ..Default::default() };
                let _ = (s.first_frame(&c), s.frame_count(&c), s.frame_time(&c, 1), s.sample(&c, 1));
                let _ = (s.frame_time(&c, u64::MAX), s.sample(&c, u64::MAX));
            }
        }
        // Coprime huge components must preserve the 4/5 pulldown film rate, including past the first 5-frame cycle.
        let huge = RenderSettings {
            frame_rate: Some(FrameRate::new(3_000_000_000_000_000_001, 2_000_000_000_000_000_000)),
            field_render: FieldRender::UpperFirst,
            pulldown: Pulldown::Wssww,
            time_span: TimeSpan::LengthOfComp,
            ..Default::default()
        };
        let small = RenderSettings {
            frame_rate: Some(FrameRate::new(3, 2)),
            field_render: FieldRender::UpperFirst,
            pulldown: Pulldown::Wssww,
            time_span: TimeSpan::LengthOfComp,
            ..Default::default()
        };
        for frame in 0..=7 {
            match (huge.sample(&c, frame), small.sample(&c, frame)) {
                (FrameSample::Fields { first: hf, second: hs, upper_first: hu }, FrameSample::Fields { first: sf, second: ss, upper_first: su }) => {
                    assert_eq!(hu, su, "frame {frame}");
                    assert!((hf.0 - sf.0).abs() <= 1, "frame {frame}: {hf:?} vs {sf:?}");
                    assert!((hs.0 - ss.0).abs() <= 1, "frame {frame}: {hs:?} vs {ss:?}");
                }
                other => panic!("frame {frame}: {other:?}"),
            }
        }
        // A reduced ratio still past i64 keeps the exact film grid: frame 2 starts one tick before
        // the span, so sample 0 is film frame 3 in both fields.
        let start = Tick(1_270_080_000_001);
        let s = RenderSettings {
            frame_rate: Some(FrameRate::new(4_000_000_000_000_000_001, 8_000_000_000_000_000_001)),
            field_render: FieldRender::UpperFirst,
            pulldown: Pulldown::Wssww,
            time_span: TimeSpan::Custom { start, end: Tick::from_seconds_f64(10.0) },
            ..Default::default()
        };
        let long = Comp::new(64, 48, FrameRate::new(25, 1), Tick::from_seconds_f64(10.0));
        assert_eq!(s.rate(&long), FrameRate::new(4_000_000_000_000_000_001, 8_000_000_000_000_000_001));
        let frame3 = Tick(1_905_120_000_000);
        assert_eq!(s.sample(&long, 0), FrameSample::Fields { first: frame3, second: frame3, upper_first: true });
        // An index past i64::MAX clamps forward; it must not wrap to a frame before the start.
        let s = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
        assert!(s.frame_time(&c, u64::MAX) > s.frame_time(&c, 0));
        // The pulldown branch clamps the same way, in `Pulldown::fields` and in `sample`.
        assert!(Pulldown::Wssww.fields(u64::MAX).is_some_and(|(a, b)| a > 0 && b >= a));
        let p = RenderSettings { field_render: FieldRender::UpperFirst, pulldown: Pulldown::Wssww, time_span: TimeSpan::LengthOfComp, ..Default::default() };
        match p.sample(&c, u64::MAX) {
            FrameSample::Fields { first, second, .. } => assert!(first > p.frame_time(&c, 0) && second >= first, "{first:?} {second:?}"),
            other => panic!("{other:?}"),
        }
    }

    /// A saved Frame Rate override outside the supported rates is clamped, so a short comp cannot
    /// ask for billions of output frames.
    #[test]
    fn frame_rate_override_is_held_to_the_supported_rates() {
        let c = Comp::new(64, 48, FrameRate::new(25, 1), Tick::from_seconds_f64(2.0));
        let s = |r| RenderSettings { frame_rate: Some(r), time_span: TimeSpan::LengthOfComp, ..Default::default() };
        let huge = s(FrameRate::new(1_000_000_000_000, 1));
        assert_eq!(huge.rate(&c).as_f64(), crate::limits::MAX_FPS);
        assert!(huge.frame_count(&c) <= 2001, "{}", huge.frame_count(&c));
        assert_eq!(s(FrameRate::new(0, 1)).rate(&c), c.frame_rate);
        assert_eq!(s(FrameRate::new(60, 1)).rate(&c), FrameRate::new(60, 1));
        let shown = |r| s(r).describe(Some(&c)).into_iter().find(|l| l.0 == "Frame Rate").map(|l| l.1).unwrap_or_default();
        assert!(shown(FrameRate::new(1_000_000_000_000, 1)).contains("renders at 1000.000"), "{}", shown(FrameRate::new(1_000_000_000_000, 1)));
        assert_eq!(shown(FrameRate::new(60, 1)), "60.000 fps");
    }

    #[test]
    fn crop_and_resize_sizes() {
        let c = Comp::new(1920, 1080, FrameRate::new(25, 1), Tick::from_seconds_f64(1.0));
        let rs = RenderSettings::default();
        let mut m = OutputModule::default();
        assert_eq!(m.output_size(&c, &rs), (1920, 1080));
        m.crop = Crop { enabled: true, top: 10, left: 20, bottom: 30, right: 41, ..Default::default() };
        assert_eq!(m.output_size(&c, &rs), (1858, 1040), "H.264 rounds the odd width down");
        m.format = OutputFormat::PngSequence;
        assert_eq!(m.output_size(&c, &rs), (1859, 1040));
        // Region of interest, at half resolution.
        m.crop = Crop { enabled: true, use_roi: true, roi: Some([100.0, 50.0, 800.0, 400.0]), ..Default::default() };
        let half = RenderSettings { resolution: 0.5, ..Default::default() };
        assert_eq!(m.output_size(&c, &half), (400, 200));
        // Negative crop pads.
        m.crop = Crop { enabled: true, top: -10, bottom: -10, ..Default::default() };
        assert_eq!(m.output_size(&c, &rs), (1920, 1100));
        // Resize: fixed, and with the aspect locked to the (cropped) frame.
        m.crop = Crop::default();
        m.resize = Resize { enabled: true, width: 1280, height: 999, lock_aspect: false, quality: ResizeQuality::High };
        assert_eq!(m.output_size(&c, &rs), (1280, 999));
        m.resize.lock_aspect = true;
        assert_eq!(m.output_size(&c, &rs), (1280, 720));
        m.crop = Crop { enabled: true, left: 480, right: 480, ..Default::default() };
        assert_eq!(m.output_size(&c, &rs), (1280, 1440), "960×1080 cropped, then 1280 wide at 8:9");
        assert_eq!(std::path::PathBuf::from(log_path("/out/a.mov")), std::path::PathBuf::from("/out/a_RenderLog.txt"));
        assert_eq!(log_path("seq###.tif"), "seq_RenderLog.txt");
        assert_eq!(std::path::PathBuf::from(log_path("gen/g_[###].png")), std::path::PathBuf::from("gen/g_RenderLog.txt"), "any bracketed run (M13.15)");
    }

    #[test]
    fn spans() {
        let mut c = Comp::new(100, 50, FrameRate::new(25, 1), Tick::from_seconds_f64(4.0));
        c.work_area = (Tick::from_seconds_f64(1.0), Tick::from_seconds_f64(2.0));
        let mut s = RenderSettings::default();
        assert_eq!(s.frame_count(&c), 25);
        assert_eq!(s.frame_time(&c, 0), Tick::from_seconds_f64(1.0));
        s.time_span = TimeSpan::LengthOfComp;
        assert_eq!(s.frame_count(&c), 100);
        s.frame_rate = Some(FrameRate::new(10, 1));
        assert_eq!(s.frame_count(&c), 40);
        s.resolution = 0.5;
        assert_eq!(s.output_size(&c), (50, 25));
        // NTSC: 1 s – 2 s holds the 30 frames that start inside it.
        let c = Comp::new(100, 50, FrameRate::new(30000, 1001), Tick::from_seconds_f64(4.0));
        let s = RenderSettings { time_span: TimeSpan::Custom { start: Tick::from_seconds_f64(1.0), end: Tick::from_seconds_f64(2.0) }, ..Default::default() };
        assert_eq!(s.frame_count(&c), 30);
        assert_eq!(s.first_frame(&c), 30);
        assert!(s.frame_time(&c, 0) >= Tick::from_seconds_f64(1.0));
    }

    #[test]
    fn hostile_roi_cannot_overflow_crop_math() {
        // `-1e12` is clamped into the frame on conversion: it must not overflow and must still
        // yield a usable (degenerate) frame size.
        let c = Comp::new(1920, 1080, FrameRate::new(30, 1), Tick::from_seconds_f64(1.0));
        let rs = RenderSettings::default();
        let mut m = OutputModule::for_format(OutputFormat::PngSequence);
        m.crop = Crop { enabled: true, use_roi: true, roi: Some([-1e12, -1e12, 200.0, 200.0]), ..Default::default() };
        let (w, h) = m.output_size(&c, &rs);
        assert!((w, h) == (1, 1), "degenerate but valid: {w}x{h}");
        // Sane ROIs are unaffected (existing behavior).
        m.crop = Crop { enabled: true, use_roi: true, roi: Some([100.0, 50.0, 800.0, 400.0]), ..Default::default() };
        let half = RenderSettings { resolution: 0.5, ..Default::default() };
        assert_eq!(m.output_size(&c, &half), (400, 200));
    }

    #[test]
    fn output_size_never_exceeds_the_comp_limit() {
        // The effective scale is clamped so neither side exceeds the limit (exporter
        // `w * h * 4` would overflow at 120 000 px sides); the pipeline renders at the
        // same scale, so it never requests a frame larger than this reports.
        let rs = RenderSettings { resolution: 4.0, ..Default::default() };
        let m = OutputModule::for_format(OutputFormat::PngSequence);
        let square = Comp::new(30_000, 30_000, FrameRate::new(30, 1), Tick::from_seconds_f64(1.0));
        assert_eq!(rs.effective_scale(&square), 1.0);
        assert_eq!(rs.output_size(&square), (30_000, 30_000));
        assert_eq!(m.output_size(&square, &rs), (30_000, 30_000));
        // Wide comps keep their aspect ratio instead of clamping each side on its own.
        let wide = Comp::new(30_000, 15_000, FrameRate::new(30, 1), Tick::from_seconds_f64(1.0));
        assert_eq!(rs.effective_scale(&wide), 1.0);
        assert_eq!(rs.output_size(&wide), (30_000, 15_000));
        assert_eq!(m.output_size(&wide, &rs), (30_000, 15_000));
        // A mid-size comp renders at the largest scale that still fits.
        let mid = Comp::new(20_000, 10_000, FrameRate::new(30, 1), Tick::from_seconds_f64(1.0));
        assert_eq!(mid.width as f64 * rs.effective_scale(&mid), 30_000.0);
        assert_eq!(rs.output_size(&mid), (30_000, 15_000));
    }

    #[test]
    fn valid_wide_roi_endpoints_are_preserved() {
        // A supported 30 000 x 100 frame at scale 1: ROI [10000, 0, 20000, 100] spans x 10 000..30 000
        // and must give 20 000 x 100 (the absolute right edge 30 000 exceeds the old +/-20 000 clamp).
        let c = Comp::new(30_000, 100, FrameRate::new(30, 1), Tick::from_seconds_f64(1.0));
        let rs = RenderSettings::default();
        let mut m = OutputModule::for_format(OutputFormat::PngSequence);
        m.crop = Crop { enabled: true, use_roi: true, roi: Some([10_000.0, 0.0, 20_000.0, 100.0]), ..Default::default() };
        assert_eq!(m.output_size(&c, &rs), (20_000, 100));
        assert_eq!(m.crop.edges(30_000, 100, 1.0), (0, 10_000, 0, 0));
        // Scale 4.0 pushes a valid edge to 120 000 px (30 000 x 4); the left edge 40 000 and the
        // right edge 120 000 are both beyond 20 000 and must survive.
        assert_eq!(m.crop.edges(120_000, 400, 4.0), (0, 40_000, 0, 0));
        assert_eq!(m.frame_size(120_000, 400, 4.0), (80_000, 400));
        // Hostile quads stay inside the frame: never empty, never larger than the frame, so the
        // export can't be asked for an unbounded crop (an ROI reaching far outside the comp
        // used to pad the frame instead).
        let (fw, fh) = (1920, 1080);
        let hostile = [
            [1e300, 1e300, 1e300, 1e300],
            [-1e300, -1e300, 1e300, 1e300],
            [-1e6, -1e6, 2e6 + 1920.0, 2e6 + 1080.0],
            [-1e12, -1e12, -1e12, -1e12],
            [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::NAN],
            [f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY],
        ];
        for roi in hostile {
            m.crop.roi = Some(roi);
            let (t, l, b, r) = m.crop.edges(fw, fh, 1.0);
            assert!([t, l, b, r].iter().all(|e| *e >= 0), "{roi:?}: an edge pads the frame: {:?}", (t, l, b, r));
            let (w, h) = m.frame_size(fw, fh, 1.0);
            assert!((1..=fw).contains(&w) && (1..=fh).contains(&h), "{roi:?}: {w}x{h} is outside 1x1..={fw}x{fh}");
        }
        // An ROI covering more than the frame is the whole frame.
        m.crop.roi = Some([-1e6, -1e6, 2e6 + 1920.0, 2e6 + 1080.0]);
        assert_eq!(m.frame_size(fw, fh, 1.0), (fw, fh));
    }

    #[test]
    fn uncompressed_quicktime_format() {
        let f = OutputFormat::from_name("uncompressed").unwrap();
        assert_eq!(OutputFormat::from_name(&format!("{f:?}")), Some(f));
        // `.mov` still guesses ProRes; switching keeps the name.
        assert_eq!(OutputFormat::from_path("a.mov"), Some(OutputFormat::ProRes));
        let mut m = OutputModule::for_format(OutputFormat::ProRes);
        m.output = "/out/Comp 1.mov".into();
        m.channels = Channels::Rgba;
        m.set_format(f);
        assert_eq!((m.output.as_str(), m.channels), ("/out/Comp 1.mov", Channels::Rgba));
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<OutputModule>(&json).unwrap().format, f);
    }

    #[test]
    fn targa_sequence_format() {
        let f = OutputFormat::from_name("tga").unwrap();
        assert_eq!(OutputFormat::from_name(&format!("{f:?}")), Some(f));
        assert_eq!(OutputFormat::from_path("/out/shot_00001.TGA"), Some(f));
        // A movie name becomes a numbered sequence; RGB + Alpha survives the switch.
        let mut m = OutputModule::for_format(OutputFormat::ProRes);
        m.output = "/out/Comp 1.mov".into();
        m.channels = Channels::Rgba;
        m.set_format(f);
        assert_eq!((m.output.as_str(), m.channels), ("/out/Comp 1_[#####].tga", Channels::Rgba));
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<OutputModule>(&json).unwrap().format, f);
    }

    #[test]
    fn prores_colour_depth_follows_the_profile_that_writes_the_frame() {
        let mut om = OutputModule::for_format(OutputFormat::ProRes);
        assert_eq!(om.output_bits(), 10);
        om.channels = Channels::Rgba;
        assert_eq!(om.output_bits(), 12);
        assert!(om.describe().iter().any(|(k, v)| *k == "Codec" && v == ProResProfile::P4444.label()));
        om.prores_profile = ProResProfile::P4444Xq;
        assert!(om.summary().contains("4444 XQ"));
        om.channels = Channels::Rgb;
        assert_eq!(om.output_bits(), 12);
        om.prores_profile = ProResProfile::Hq;
        om.channels = Channels::Alpha;
        assert_eq!(om.output_bits(), 10);
    }

    #[test]
    fn hevc_av1_codec_options() {
        assert_eq!(OutputFormat::Hevc.coded_size(33, 17), (32, 16));
        assert_eq!(OutputFormat::Av1.coded_size(33, 17), (33, 17));
        assert_eq!(VideoCodecOptions::parse_level("4.1"), Some(Some(41)));
        assert_eq!(VideoCodecOptions::parse_level("51"), Some(Some(51)));
        assert_eq!(VideoCodecOptions::parse_level("auto"), Some(None));
        assert_eq!(VideoCodecOptions::parse_level("9"), None);
        let mut o = VideoCodecOptions { level: Some(41), ..Default::default() };
        assert_eq!((o.hevc_level_idc(), o.av1_level_idx()), (Some(123), Some(9)));
        o.level = Some(20);
        assert_eq!(o.av1_level_idx(), Some(0));
        o.quality = 100;
        assert_eq!((o.hevc_qp(), o.av1_qindex()), (4, 4));
        o.quality = 1;
        assert!(o.hevc_qp() <= 51 && o.av1_qindex() >= 240);
        // WebM with AV1 has no alpha; switching drops RGB + Alpha.
        let mut m = OutputModule::for_format(OutputFormat::WebM);
        m.channels = Channels::Rgba;
        assert!(m.supports_alpha());
        m.webm_codec = WebmVideoCodec::Av1;
        assert!(!m.supports_alpha());
        assert!(m.summary().starts_with("WebM (AV1 + Opus 192 kbps)"), "{}", m.summary());
        m.codec.profile = CodecProfile::Main10;
        assert!(m.describe().iter().any(|(k, v)| *k == "Format" && v.contains("AV1")));
        let mut h = OutputModule::for_format(OutputFormat::Hevc);
        assert_eq!(h.keyint(29.97), 60);
        h.keyframe_interval = 1;
        assert_eq!(h.keyint(29.97), 1);
        h.keyframe_interval = 0;
        assert_eq!(h.summary(), "HEVC (H.265) · Main · 10000 kbps · Level Auto · Key every auto");
        // Older projects (no codec fields) load with the defaults.
        let old: OutputModule = serde_json::from_str(r#"{"format":"H264","bitrate_kbps":5000}"#).unwrap();
        assert_eq!((old.codec, old.webm_codec, old.opus_bitrate_kbps), (VideoCodecOptions::default(), WebmVideoCodec::Vp9, 192));
    }

    /// OpenEXR compression and bit depth (#2911): names parse, lossy methods are marked for the
    /// depth they lose data at, and modules saved before the settings existed load as ZIP, 32-bit
    /// float (what those projects rendered).
    #[test]
    fn exr_compression_and_bit_depth() {
        for c in ExrCompression::ALL {
            assert_eq!(ExrCompression::from_name(c.name()), Some(c));
            assert_eq!(ExrCompression::from_name(&c.name().to_ascii_uppercase()), Some(c));
        }
        assert_eq!(ExrCompression::from_name("htj2k"), None);
        assert_eq!(ExrBitDepth::from_name("8"), None);
        let lossy = |d| ExrCompression::ALL.into_iter().filter(|c| c.is_lossy(d)).map(ExrCompression::name).collect::<Vec<_>>();
        assert_eq!(lossy(ExrBitDepth::Float), ["pxr24", "dwaa", "dwab"]);
        assert_eq!(lossy(ExrBitDepth::Half), ["b44", "b44a", "dwaa", "dwab"]);

        let mut m = OutputModule::for_format(OutputFormat::ExrSequence);
        assert_eq!((m.exr_compression, m.exr_bit_depth), (ExrCompression::Zip, ExrBitDepth::Float));
        assert_eq!(m.summary(), "OpenEXR Sequence · ZIP (16 scan lines) · 32-bit Float · RGB");
        m.exr_compression = ExrCompression::Dwaa;
        m.exr_bit_depth = ExrBitDepth::Half;
        assert!(m.describe().contains(&("Compression", "DWAA (lossy)".to_string())), "{:?}", m.describe());
        assert!(m.describe().contains(&("Bit Depth", "16-bit Half Float".to_string())));
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<OutputModule>(&json).unwrap(), m);
        m.exr_compression = ExrCompression::B44a;
        m.exr_bit_depth = ExrBitDepth::Float;
        assert_eq!(m.exr_compression_label(), "B44A (uncompressed at float)");
        m.exr_bit_depth = ExrBitDepth::Half;
        assert_eq!(m.exr_compression_label(), "B44A (lossy)");
        let old: OutputModule = serde_json::from_str(r#"{"format":"ExrSequence","channels":"Rgba"}"#).unwrap();
        assert_eq!((old.exr_compression, old.exr_bit_depth), (ExrCompression::Zip, ExrBitDepth::Float));
    }
}
