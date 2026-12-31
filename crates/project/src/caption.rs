//! Caption tracks.
//!
//! Premiere keeps captions in their own track area above the video tracks. A [`CaptionTrack`] has a
//! format (Subtitle, CEA-608, CEA-708, Teletext), a track style (font, size, colour, background box,
//! position) and a list of [`Caption`] blocks with exact in/out times in sequence ticks. Captions on
//! one track never overlap (like track items); [`CaptionTrack::check`] verifies it.
//!
//! Caption text is kept as written (lines separated by `\n`, inline `<i>`/`<b>`/`<u>` tags and
//! WebVTT cue settings preserved) so files round-trip; renderers strip markup for display.

use filmcraft_time::{Tick, TimeRange};
use serde::{Deserialize, Serialize};

use crate::{ClipId, TrackId};

/// Caption stream format of a track (Premiere's "Caption Format" choices).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CaptionFormat {
    /// Open/sidecar subtitles (SRT, WebVTT).
    #[default]
    Subtitle,
    /// CEA-608 (line 21) closed captions.
    Cea608,
    /// CEA-708 (DTVCC) closed captions.
    Cea708,
    /// EBU Teletext subtitles.
    Teletext,
}

impl CaptionFormat {
    pub const ALL: [CaptionFormat; 4] = [CaptionFormat::Subtitle, CaptionFormat::Cea608, CaptionFormat::Cea708, CaptionFormat::Teletext];
    pub fn label(self) -> &'static str {
        match self {
            CaptionFormat::Subtitle => "Subtitle",
            CaptionFormat::Cea608 => "CEA-608",
            CaptionFormat::Cea708 => "CEA-708",
            CaptionFormat::Teletext => "Teletext",
        }
    }
    pub fn from_name(s: &str) -> Option<CaptionFormat> {
        let n = s.to_ascii_lowercase().replace(['-', ' ', '_'], "");
        Self::ALL.iter().copied().find(|f| f.label().to_ascii_lowercase().replace(['-', ' '], "") == n)
    }
    /// Characters per line limit used when wrapping (608 is fixed at 32 columns).
    pub fn max_columns(self) -> Option<usize> {
        match self {
            CaptionFormat::Cea608 => Some(32),
            CaptionFormat::Teletext => Some(40),
            CaptionFormat::Cea708 => Some(42),
            CaptionFormat::Subtitle => None,
        }
    }
}

/// Horizontal text alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CaptionAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// Vertical placement of the caption block in the frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CaptionAnchor {
    Top,
    Middle,
    #[default]
    Bottom,
}

/// How an animated caption (one with a highlight colour) moves through its words as it plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptionAnimation {
    /// The word being spoken is drawn in the highlight colour.
    #[default]
    Highlight,
    /// The highlight sweeps through each line like a karaoke fill.
    Karaoke,
    /// The spoken word grows briefly and settles back.
    Pop,
    /// Words appear one by one as they are spoken; words not yet spoken are hidden.
    Reveal,
    /// The spoken word pulses in opacity.
    Pulse,
    /// The spoken word bounces up as it is spoken.
    Bounce,
    /// A rounded highlight-coloured pill sits behind the spoken word.
    Pill,
    /// Characters appear one by one, the newest in the highlight colour.
    Typewriter,
    /// The spoken word slides in from `animation_direction`, fading in.
    Slide,
    /// The spoken word grows while it is spoken.
    Zoom,
    /// The spoken word jitters horizontally and vertically.
    Shake,
    /// A soft halo in the highlight colour glows behind the spoken word.
    Glow,
    /// An underline grows beneath the spoken word.
    Underline,
    /// The spoken word rocks around its centre.
    Spin,
    /// The caption text cycles through the colour wheel along the line.
    Rainbow,
}

impl CaptionAnimation {
    pub const ALL: [CaptionAnimation; 15] = [
        CaptionAnimation::Highlight,
        CaptionAnimation::Karaoke,
        CaptionAnimation::Pop,
        CaptionAnimation::Reveal,
        CaptionAnimation::Pulse,
        CaptionAnimation::Bounce,
        CaptionAnimation::Pill,
        CaptionAnimation::Typewriter,
        CaptionAnimation::Slide,
        CaptionAnimation::Zoom,
        CaptionAnimation::Shake,
        CaptionAnimation::Glow,
        CaptionAnimation::Underline,
        CaptionAnimation::Spin,
        CaptionAnimation::Rainbow,
    ];

    /// The name `captions.setStyle` takes and `captions.list` reports.
    pub fn name(self) -> &'static str {
        match self {
            CaptionAnimation::Highlight => "highlight",
            CaptionAnimation::Karaoke => "karaoke",
            CaptionAnimation::Pop => "pop",
            CaptionAnimation::Reveal => "reveal",
            CaptionAnimation::Pulse => "pulse",
            CaptionAnimation::Bounce => "bounce",
            CaptionAnimation::Pill => "pill",
            CaptionAnimation::Typewriter => "typewriter",
            CaptionAnimation::Slide => "slide",
            CaptionAnimation::Zoom => "zoom",
            CaptionAnimation::Shake => "shake",
            CaptionAnimation::Glow => "glow",
            CaptionAnimation::Underline => "underline",
            CaptionAnimation::Spin => "spin",
            CaptionAnimation::Rainbow => "rainbow",
        }
    }

    /// The name shown in the interface before translation.
    pub fn label(self) -> &'static str {
        match self {
            CaptionAnimation::Highlight => "Word highlight",
            CaptionAnimation::Karaoke => "Karaoke",
            CaptionAnimation::Pop => "Pop",
            CaptionAnimation::Reveal => "Reveal",
            CaptionAnimation::Pulse => "Pulse",
            CaptionAnimation::Bounce => "Bounce",
            CaptionAnimation::Pill => "Pill",
            CaptionAnimation::Typewriter => "Typewriter",
            CaptionAnimation::Slide => "Slide in",
            CaptionAnimation::Zoom => "Zoom",
            CaptionAnimation::Shake => "Shake",
            CaptionAnimation::Glow => "Glow",
            CaptionAnimation::Underline => "Animated underline",
            CaptionAnimation::Spin => "Spin",
            CaptionAnimation::Rainbow => "Rainbow",
        }
    }

    pub fn from_name(s: &str) -> Option<CaptionAnimation> {
        let n = s.trim().to_ascii_lowercase().replace(['-', '_', ' '], "");
        Self::ALL.iter().copied().find(|a| a.name() == n)
    }
}

/// The side a sliding word enters from (or moves toward as an accent).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptionDirection {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

impl CaptionDirection {
    pub const ALL: [CaptionDirection; 4] = [CaptionDirection::Bottom, CaptionDirection::Top, CaptionDirection::Left, CaptionDirection::Right];

    pub fn name(self) -> &'static str {
        match self {
            CaptionDirection::Bottom => "bottom",
            CaptionDirection::Top => "top",
            CaptionDirection::Left => "left",
            CaptionDirection::Right => "right",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CaptionDirection::Bottom => "From bottom",
            CaptionDirection::Top => "From top",
            CaptionDirection::Left => "From left",
            CaptionDirection::Right => "From right",
        }
    }

    pub fn from_name(s: &str) -> Option<CaptionDirection> {
        let n = s.trim().to_ascii_lowercase().replace(['-', '_', ' '], "");
        Self::ALL.iter().copied().find(|d| n == d.name() || n.strip_prefix("from") == Some(d.name()))
    }
}

/// Whether a word's animation runs across its whole spoken time or only as it enters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptionAnimationMode {
    /// The animation plays over the word's whole duration.
    #[default]
    Continuous,
    /// The animation plays during the word's first moments, then rests in its final pose.
    Entry,
}

impl CaptionAnimationMode {
    pub const ALL: [CaptionAnimationMode; 2] = [CaptionAnimationMode::Continuous, CaptionAnimationMode::Entry];

    pub fn name(self) -> &'static str {
        match self {
            CaptionAnimationMode::Continuous => "continuous",
            CaptionAnimationMode::Entry => "entry",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CaptionAnimationMode::Continuous => "Continuous",
            CaptionAnimationMode::Entry => "Entry",
        }
    }

    pub fn from_name(s: &str) -> Option<CaptionAnimationMode> {
        let n = s.trim().to_ascii_lowercase().replace(['-', '_', ' '], "");
        Self::ALL.iter().copied().find(|m| m.name() == n)
    }
}

/// Track-level caption style (Premiere's caption track style / Essential Graphics text settings).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptionStyle {
    /// Font family name (bundled, craft-fonts or system); unknown or empty names fall back to Inter.
    pub font: String,
    /// Font size in pixels for a 1080-line frame (scaled with the frame height).
    pub size: f32,
    /// Text colour, sRGB + alpha.
    pub color: [u8; 4],
    /// Draw a background box behind each line.
    pub background: bool,
    /// Background box colour, sRGB + alpha.
    pub background_color: [u8; 4],
    pub align: CaptionAlign,
    pub anchor: CaptionAnchor,
    /// Distance from the anchored frame edge, as a fraction of the frame height.
    pub margin: f32,
    /// Line height as a multiple of the font size.
    pub line_spacing: f32,
    /// Text outline width in pixels at 1080 lines (0 = none).
    pub outline: f32,
    pub outline_color: [u8; 4],
    /// Font style within the family (`Regular`, `Medium`, `SemiBold`, `Bold Italic`…), resolved
    /// like graphic text: the nearest weight when the family has no face of that name.
    pub font_style: String,
    /// Animated captions: the word being spoken is drawn in this colour (sRGB + alpha) as the
    /// caption plays, each word timed in proportion to its length. None: plain captions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight: Option<[u8; 4]>,
    /// How an animated caption (one with a highlight colour) moves through its words.
    #[serde(default)]
    pub animation: CaptionAnimation,
    /// Strength of the animation (1 = the style's default; 0 turns the motion off).
    #[serde(default = "one")]
    pub animation_intensity: f32,
    /// Rate of the animation (1 = the style's default; pulses, shakes, spins and hue turns).
    #[serde(default = "one")]
    pub animation_speed: f32,
    /// Side a sliding word enters from.
    #[serde(default)]
    pub animation_direction: CaptionDirection,
    /// Whether a word's animation runs over its whole duration or only on entry.
    #[serde(default)]
    pub animation_mode: CaptionAnimationMode,
}

fn one() -> f32 {
    1.0
}

impl Default for CaptionStyle {
    fn default() -> Self {
        Self {
            font: "Inter".into(),
            size: 54.0,
            color: [255, 255, 255, 255],
            background: true,
            background_color: [0, 0, 0, 191],
            align: CaptionAlign::Center,
            anchor: CaptionAnchor::Bottom,
            margin: 0.08,
            line_spacing: 1.25,
            outline: 0.0,
            outline_color: [0, 0, 0, 255],
            font_style: "SemiBold".into(),
            highlight: None,
            animation: CaptionAnimation::Highlight,
            animation_intensity: 1.0,
            animation_speed: 1.0,
            animation_direction: CaptionDirection::Bottom,
            animation_mode: CaptionAnimationMode::Continuous,
        }
    }
}

/// One caption block on a caption track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Caption {
    pub id: ClipId,
    /// Timeline start (sequence ticks).
    pub start: Tick,
    pub duration: Tick,
    /// Caption text; lines separated by `\n`.
    pub text: String,
    /// Speaker name (WebVTT `<v Name>` voice span).
    #[serde(default)]
    pub speaker: Option<String>,
    /// WebVTT cue identifier, kept for round trips.
    #[serde(default)]
    pub cue_id: Option<String>,
    /// WebVTT cue settings (`line:90% align:start`…), kept verbatim.
    #[serde(default)]
    pub settings: String,
    /// When generated from a script line, the script item and line it follows for syncing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<crate::ScriptClipLink>,
}

impl Caption {
    pub fn end(&self) -> Tick {
        self.start + self.duration
    }
    pub fn range(&self) -> TimeRange {
        TimeRange::new(self.start, self.duration)
    }
    /// The caption's text with markup removed and entities decoded (what is drawn).
    pub fn plain_lines(&self) -> Vec<String> {
        plain_text(&self.text).lines().map(str::to_string).collect()
    }
}

/// A caption track (shown in the caption area above the video tracks).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptionTrack {
    pub id: TrackId,
    pub name: String,
    pub format: CaptionFormat,
    /// BCP-47 language tag (`en`, `fr-CA`…).
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub style: CaptionStyle,
    /// Track output (eye): shown in the Program monitor and burned in on export.
    pub enabled: bool,
    pub locked: bool,
    /// Follows inserts / extracts on other tracks.
    #[serde(default = "yes")]
    pub sync_lock: bool,
    /// Captions sorted by start, non-overlapping.
    pub captions: Vec<Caption>,
    /// WebVTT header blocks (STYLE / REGION / NOTE) kept for round trips.
    #[serde(default)]
    pub vtt_blocks: Vec<String>,
}

fn yes() -> bool {
    true
}

impl CaptionTrack {
    pub fn new(id: TrackId, name: String, format: CaptionFormat) -> Self {
        Self {
            id,
            name,
            format,
            language: "en".into(),
            style: CaptionStyle::default(),
            enabled: true,
            locked: false,
            sync_lock: true,
            captions: Vec::new(),
            vtt_blocks: Vec::new(),
        }
    }
    pub fn end(&self) -> Tick {
        self.captions.iter().map(Caption::end).max().unwrap_or(Tick::ZERO)
    }
    /// Caption covering `t`.
    pub fn caption_at(&self, t: Tick) -> Option<&Caption> {
        let idx = self.captions.partition_point(|c| c.start <= t);
        idx.checked_sub(1).map(|i| &self.captions[i]).filter(|c| t < c.end())
    }
    pub fn caption(&self, id: ClipId) -> Option<&Caption> {
        self.captions.iter().find(|c| c.id == id)
    }
    pub fn caption_mut(&mut self, id: ClipId) -> Option<&mut Caption> {
        self.captions.iter_mut().find(|c| c.id == id)
    }
    pub fn sort(&mut self) {
        self.captions.sort_by_key(|c| c.start);
    }
    /// Invariant check: captions sorted, positive duration, no overlaps.
    pub fn check(&self) -> Result<(), String> {
        self.check_bounds()?;
        for c in &self.captions {
            if c.duration.0 <= 0 {
                return Err(format!("{}: caption {:?} has non-positive duration", self.name, c.id));
            }
        }
        for w in self.captions.windows(2) {
            if w[0].end() > w[1].start {
                return Err(format!("{}: captions {:?} and {:?} overlap", self.name, w[0].id, w[1].id));
            }
        }
        Ok(())
    }
    /// Only the time bounds that keep caption arithmetic from overflowing (see `Track::check_bounds`).
    pub fn check_bounds(&self) -> Result<(), String> {
        for c in &self.captions {
            if !crate::bounded_time_range(c.start, c.duration) {
                return Err(format!("{}: caption {:?} is outside supported time bounds", self.name, c.id));
            }
        }
        Ok(())
    }
}

/// Strip `<…>` tags and decode the common HTML/WebVTT entities.
pub fn plain_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => {
                // A tag runs to the next '>'.  Scan forward once; preserving an unterminated
                // tag as literal text must not rescan every later opening bracket.
                let mut literal = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    if next == '>' {
                        closed = true;
                        break;
                    }
                    literal.push(next);
                }
                if !closed {
                    out.push('<');
                    out.push_str(&literal);
                }
            }
            '{' if chars.peek() == Some(&'\\') => {
                // SSA-style override blocks some SRT files carry: {\an8}
                let mut literal = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    if next == '}' {
                        closed = true;
                        break;
                    }
                    literal.push(next);
                }
                if !closed {
                    out.push('{');
                    out.push_str(&literal);
                }
            }
            '&' => {
                let rest: String = chars.clone().take(8).collect();
                let ents = [
                    ("amp;", '&'),
                    ("lt;", '<'),
                    ("gt;", '>'),
                    ("nbsp;", '\u{a0}'),
                    ("quot;", '"'),
                    ("apos;", '\''),
                    ("lrm;", '\u{200e}'),
                    ("rlm;", '\u{200f}'),
                ];
                if let Some((name, ch)) = ents.iter().find(|(n, _)| rest.starts_with(n)) {
                    for _ in 0..name.len() {
                        chars.next();
                    }
                    out.push(*ch);
                } else {
                    out.push('&');
                }
            }
            '\r' => {}
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_saved_without_a_font_style_load_semibold() {
        let old = r#"{"font":"Inter","size":54.0,"color":[255,255,255,255],"background":true,"background_color":[0,0,0,191],
            "align":"Center","anchor":"Bottom","margin":0.08,"line_spacing":1.25,"outline":0.0,"outline_color":[0,0,0,255]}"#;
        let st: CaptionStyle = serde_json::from_str(old).unwrap();
        assert_eq!(st, CaptionStyle::default());
        assert_eq!(st.font_style, "SemiBold");
    }

    #[test]
    fn every_animation_name_parses_and_round_trips() {
        for animation in CaptionAnimation::ALL {
            assert_eq!(CaptionAnimation::from_name(animation.name()), Some(animation), "{}", animation.name());
            let json = serde_json::to_string(&animation).unwrap();
            assert_eq!(serde_json::from_str::<CaptionAnimation>(&json).unwrap(), animation, "{json}");
            let style = CaptionStyle { animation, ..Default::default() };
            let saved = serde_json::to_string(&style).unwrap();
            assert_eq!(serde_json::from_str::<CaptionStyle>(&saved).unwrap(), style);
        }
        assert_eq!(CaptionAnimation::from_name("Karaoke"), Some(CaptionAnimation::Karaoke));
        assert_eq!(CaptionAnimation::from_name("no such style"), None);
        for direction in CaptionDirection::ALL {
            assert_eq!(CaptionDirection::from_name(direction.name()), Some(direction));
            assert_eq!(CaptionDirection::from_name(&format!("from{}", direction.name())), Some(direction));
            let saved = serde_json::to_string(&direction).unwrap();
            assert_eq!(serde_json::from_str::<CaptionDirection>(&saved).unwrap(), direction);
        }
        for mode in CaptionAnimationMode::ALL {
            assert_eq!(CaptionAnimationMode::from_name(mode.name()), Some(mode));
            let saved = serde_json::to_string(&mode).unwrap();
            assert_eq!(serde_json::from_str::<CaptionAnimationMode>(&saved).unwrap(), mode);
        }
        assert_eq!(CaptionDirection::from_name("diagonal"), None);
        assert_eq!(CaptionAnimationMode::from_name("loop"), None);
    }

    /// A style saved before animations were selectable plays as the word highlight.
    #[test]
    fn styles_saved_without_an_animation_highlight_word_by_word() {
        let old: CaptionStyle = serde_json::from_str(r#"{"font":"Inter"}"#).unwrap();
        assert_eq!(old.animation, CaptionAnimation::Highlight);
    }

    #[test]
    fn plain() {
        assert_eq!(plain_text("<i>Hello</i> &amp; <b>bye</b>"), "Hello & bye");
        assert_eq!(plain_text("{\\an8}Top"), "Top");
        assert_eq!(plain_text("a < b"), "a < b");
        assert_eq!(plain_text("<v Bob>Hi</v>"), "Hi");
    }

    #[test]
    fn malformed_caption_markup_is_preserved_without_repeated_suffix_scans() {
        let angle = "<".repeat(10_000);
        let ssa = format!("{{\\{}", "{".repeat(10_000));
        assert_eq!(plain_text(&angle), angle);
        assert_eq!(plain_text(&ssa), ssa);
    }

    #[test]
    fn caption_at() {
        let mut t = CaptionTrack::new(TrackId(1), "Subtitle".into(), CaptionFormat::Subtitle);
        for (i, s) in [0i64, 100, 300].iter().enumerate() {
            t.captions.push(Caption {
                id: ClipId(i as u64),
                start: Tick(*s),
                duration: Tick(50),
                text: format!("c{i}"),
                speaker: None,
                cue_id: None,
                settings: String::new(),
                script: None,
            });
        }
        assert_eq!(t.caption_at(Tick(120)).unwrap().text, "c1");
        assert!(t.caption_at(Tick(160)).is_none());
        assert!(t.check().is_ok());
        assert_eq!(CaptionFormat::from_name("cea608"), Some(CaptionFormat::Cea608));
        assert_eq!(CaptionFormat::from_name("CEA-708"), Some(CaptionFormat::Cea708));
    }

    #[test]
    fn corrupt_caption_times_do_not_overflow_the_overlap_check() {
        let mut track = CaptionTrack::new(TrackId(1), "Subtitles".into(), CaptionFormat::Subtitle);
        for (id, start) in [(1, i64::MAX), (2, 10)] {
            track.captions.push(Caption {
                id: ClipId(id),
                start: Tick(start),
                duration: Tick(50),
                text: String::new(),
                speaker: None,
                cue_id: None,
                settings: String::new(),
                script: None,
            });
        }
        let result = std::panic::catch_unwind(|| track.check());
        assert!(result.is_ok());
        assert!(result.unwrap().is_err());
    }
}
