use super::{BTreeMap, Deserialize, Label, Path, PathBuf, Serialize, Session};

/// One editable label colour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LabelColor {
    pub name: String,
    /// `#rrggbb`.
    pub color: String,
}

impl Default for LabelColor {
    fn default() -> Self {
        Self { name: String::new(), color: "#808080".into() }
    }
}

/// Settings ▸ Labels ▸ Label Defaults (which label new items get).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LabelDefaults {
    pub movie: Label,
    pub video: Label,
    pub audio: Label,
    pub still: Label,
    pub sequence: Label,
    pub dynamic_link: Label,
    pub bin: Label,
    pub captions: Label,
}

impl Default for LabelDefaults {
    fn default() -> Self {
        Self {
            movie: Label::Iris,
            video: Label::Violet,
            audio: Label::Caribbean,
            still: Label::Lavender,
            sequence: Label::Forest,
            dynamic_link: Label::Rose,
            bin: Label::Mango,
            captions: Label::Mango,
        }
    }
}

/// Settings ▸ Labels: names and colours of the 16 labels (keyed by the label's id, e.g.
/// `labels.colors.violet.name`) and the label defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LabelPrefs {
    pub colors: BTreeMap<String, LabelColor>,
    pub defaults: LabelDefaults,
    /// Label Color Presets: the preset the names and colours were last taken from.
    pub preset: String,
}

impl Default for LabelPrefs {
    fn default() -> Self {
        Self {
            colors: Label::ALL.iter().map(|l| (label_id(*l), default_label_color(*l))).collect(),
            defaults: LabelDefaults::default(),
            preset: DEFAULT_LABEL_PRESET.into(),
        }
    }
}

/// The key of a label in [`LabelPrefs::colors`] (`violet`, `iris`, …).
pub fn label_id(l: Label) -> String {
    l.name().to_ascii_lowercase()
}

fn default_label_color(l: Label) -> LabelColor {
    LabelColor { name: l.name().into(), color: hex(l.rgb()) }
}

pub fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// `#rrggbb` (or `rrggbb`) → bytes.
pub fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some([p(0)?, p(2)?, p(4)?])
}

impl LabelPrefs {
    /// The colour of label `l` (the user's, else the built-in one).
    pub fn rgb(&self, l: Label) -> [u8; 3] {
        self.colors.get(&label_id(l)).and_then(|c| parse_hex(&c.color)).unwrap_or_else(|| l.rgb())
    }
    /// The display name of label `l`.
    pub fn name(&self, l: Label) -> String {
        self.colors.get(&label_id(l)).map(|c| c.name.trim()).filter(|n| !n.is_empty()).unwrap_or(l.name()).to_string()
    }
    /// Whether label `l`'s name is one FilmCraft ships (so it is shown translated): its built-in
    /// name, or the name the selected built-in preset gives it ([`is_shipped_label_name`]).
    pub fn is_shipped_name(&self, l: Label) -> bool {
        is_shipped_label_name(l, &self.name(l), &self.preset)
    }
    /// The label a new media item of `kind` gets.
    pub fn for_media(&self, kind: filmcraft_media::MediaKind, has_video: bool, has_audio: bool) -> Label {
        use filmcraft_media::MediaKind as K;
        match kind {
            K::AudioOnly => self.defaults.audio,
            K::Still | K::ImageSequence => self.defaults.still,
            _ if has_video && !has_audio => self.defaults.video,
            _ if !has_video && has_audio => self.defaults.audio,
            _ => self.defaults.movie,
        }
    }
    pub(crate) fn sanitize_labels(&mut self) {
        for l in Label::ALL {
            let c = self.colors.entry(label_id(l)).or_insert_with(|| default_label_color(l));
            if parse_hex(&c.color).is_none() {
                c.color = hex(l.rgb());
            }
            c.name = c.name.chars().take(64).collect();
        }
        self.colors.retain(|k, _| Label::ALL.iter().any(|l| label_id(*l) == *k));
        self.preset = self.preset.chars().take(LABEL_NAME_MAX).collect();
    }
}

/// The label colour preset FilmCraft ships with: the labels' own names and colours.
pub const DEFAULT_LABEL_PRESET: &str = "Default";

/// The folder of label colour presets, beside `preferences.json`.
pub const LABEL_PRESETS_DIR: &str = "Label Presets";

/// Largest label preset file read; a real one is under 2 KiB.
const LABEL_PRESET_MAX_BYTES: u64 = 64 * 1024;

/// Longest preset or label name, in characters.
const LABEL_NAME_MAX: usize = 64;

/// Most files looked at in the presets folder.
const LABEL_PRESETS_MAX: usize = 500;

/// A label colour preset (Settings ▸ Labels ▸ Label Color Presets), shared between editors as a
/// small JSON file: its name and the 16 labels' names and colours, in [`Label::ALL`] order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LabelPreset {
    pub name: String,
    pub labels: Vec<PresetLabel>,
}

/// One label of a [`LabelPreset`]. A file must give both fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresetLabel {
    pub name: String,
    /// `#rrggbb`.
    pub color: String,
}

/// The built-in presets after [`DEFAULT_LABEL_PRESET`]: (name, 16 × (label name, colour)) in
/// [`Label::ALL`] order. "Roles" puts the label defaults (Video, Movie, Audio, Still, Sequence,
/// Dynamic Link, Bin / Captions on labels 0, 1, 2, 3, 5, 6, 7) on matching roles; the Film, Studio
/// and Vivid presets keep those role names, each in a version for a dark and for a light interface:
/// Film in muted print-film tones that don't compete with the picture, Studio in clear mid tones
/// that keep related roles (dialogue, voice-over) in one hue family, Vivid in saturated colours.
const BUILTIN_LABEL_PRESETS: [(&str, [(&str, &str); 16]); 8] = [
    (
        "Bright",
        [
            ("Red", "#e3342f"),
            ("Orange", "#ec7a24"),
            ("Amber", "#f0a82a"),
            ("Yellow", "#e8d422"),
            ("Lime", "#9ed62a"),
            ("Green", "#36c24a"),
            ("Mint", "#2fd69a"),
            ("Cyan", "#24c9dc"),
            ("Sky", "#2fa0ec"),
            ("Blue", "#3d6ff0"),
            ("Indigo", "#5b5cf0"),
            ("Violet", "#8452ec"),
            ("Purple", "#ac46e0"),
            ("Magenta", "#dc3ccc"),
            ("Pink", "#ec4f8e"),
            ("Gray", "#8c8c8c"),
        ],
    ),
    (
        "Roles",
        [
            ("B-Roll", "#5b8fd4"),
            ("Footage", "#36a9c9"),
            ("Dialogue", "#4cb87a"),
            ("Graphics", "#e8913a"),
            ("Interview", "#d9c040"),
            ("Sequence", "#7f9e3c"),
            ("Visual Effects", "#c95bc4"),
            ("Bin", "#8a94a6"),
            ("Titles", "#e86f5c"),
            ("Music", "#8c6fe0"),
            ("Sound Effects", "#e0609a"),
            ("Voice-Over", "#5fd1b5"),
            ("Captions", "#c8b48a"),
            ("Ambience", "#a8754f"),
            ("Color Grade", "#d64545"),
            ("Stock", "#b5d454"),
        ],
    ),
    (
        "Film Dark",
        [
            ("B-Roll", "#5f7990"),
            ("Footage", "#107392"),
            ("Dialogue", "#457744"),
            ("Graphics", "#8e5e38"),
            ("Interview", "#81641a"),
            ("Sequence", "#6f7a59"),
            ("Visual Effects", "#7b607e"),
            ("Bin", "#74747a"),
            ("Titles", "#825f63"),
            ("Music", "#7a6aa8"),
            ("Sound Effects", "#a7617a"),
            ("Voice-Over", "#1c776e"),
            ("Captions", "#7a7568"),
            ("Ambience", "#7b6457"),
            ("Color Grade", "#a6614e"),
            ("Stock", "#7c7930"),
        ],
    ),
    (
        "Film Light",
        [
            ("B-Roll", "#275686"),
            ("Footage", "#247f9f"),
            ("Dialogue", "#24816e"),
            ("Graphics", "#7b590f"),
            ("Interview", "#464600"),
            ("Sequence", "#2c552e"),
            ("Visual Effects", "#4d3163"),
            ("Bin", "#6e7682"),
            ("Titles", "#9c5d3b"),
            ("Music", "#6e5f7f"),
            ("Sound Effects", "#7d3c57"),
            ("Voice-Over", "#1d4645"),
            ("Captions", "#3e3d31"),
            ("Ambience", "#69534c"),
            ("Color Grade", "#9a696f"),
            ("Stock", "#747857"),
        ],
    ),
    (
        "Studio Dark",
        [
            ("B-Roll", "#4578b6"),
            ("Footage", "#027594"),
            ("Dialogue", "#13856d"),
            ("Graphics", "#b8501d"),
            ("Interview", "#937039"),
            ("Sequence", "#2d8027"),
            ("Visual Effects", "#a559a7"),
            ("Bin", "#647787"),
            ("Titles", "#bf5456"),
            ("Music", "#5b5dbf"),
            ("Sound Effects", "#985f7e"),
            ("Voice-Over", "#0b7575"),
            ("Captions", "#797659"),
            ("Ambience", "#8c5e45"),
            ("Color Grade", "#b24064"),
            ("Stock", "#6c6c00"),
        ],
    ),
    (
        "Studio Light",
        [
            ("B-Roll", "#426dc9"),
            ("Footage", "#04647c"),
            ("Dialogue", "#1a6d2e"),
            ("Graphics", "#8b4b00"),
            ("Interview", "#8c6f02"),
            ("Sequence", "#344100"),
            ("Visual Effects", "#652064"),
            ("Bin", "#4d5053"),
            ("Titles", "#642a35"),
            ("Music", "#363590"),
            ("Sound Effects", "#a34994"),
            ("Voice-Over", "#1c796d"),
            ("Captions", "#554429"),
            ("Ambience", "#895e52"),
            ("Color Grade", "#b8576d"),
            ("Stock", "#6f7c40"),
        ],
    ),
    (
        "Vivid Dark",
        [
            ("B-Roll", "#246ed3"),
            ("Footage", "#057aa5"),
            ("Dialogue", "#2a7644"),
            ("Graphics", "#cb4a00"),
            ("Interview", "#7c7300"),
            ("Sequence", "#268828"),
            ("Visual Effects", "#9c5c95"),
            ("Bin", "#5b6e80"),
            ("Titles", "#e00a4a"),
            ("Music", "#774dfe"),
            ("Sound Effects", "#cc348f"),
            ("Voice-Over", "#008668"),
            ("Captions", "#8a7157"),
            ("Ambience", "#975a45"),
            ("Color Grade", "#af4861"),
            ("Stock", "#4f7228"),
        ],
    ),
    (
        "Vivid Light",
        [
            ("B-Roll", "#034ea3"),
            ("Footage", "#0278ac"),
            ("Dialogue", "#56813c"),
            ("Graphics", "#6c2500"),
            ("Interview", "#8d7400"),
            ("Sequence", "#5e6701"),
            ("Visual Effects", "#5c2962"),
            ("Bin", "#515761"),
            ("Titles", "#813242"),
            ("Music", "#7362e6"),
            ("Sound Effects", "#c63288"),
            ("Voice-Over", "#008260"),
            ("Captions", "#513a22"),
            ("Ambience", "#8a5444"),
            ("Color Grade", "#b15c66"),
            ("Stock", "#295f22"),
        ],
    ),
];

/// Whether `name` is a name FilmCraft ships for label `l` while the preset `preset` is selected: its
/// built-in name, or the name that built-in preset gives it ("Music" for label 9 in "Roles"). A
/// shipped name has a translation; a name the user typed is shown as typed (#5569). Only the
/// selected preset counts, so "Music" typed on label 9 under another preset stays as typed.
pub fn is_shipped_label_name(l: Label, name: &str, preset: &str) -> bool {
    name == l.name()
        || Label::ALL
            .iter()
            .position(|x| *x == l)
            .is_some_and(|i| BUILTIN_LABEL_PRESETS.iter().any(|(p, labels)| p.eq_ignore_ascii_case(preset) && labels.get(i).is_some_and(|(n, _)| *n == name)))
}

/// Whether `name` is a built-in preset's (any case): built-ins can't be deleted or replaced.
pub fn is_builtin_label_preset(name: &str) -> bool {
    name.eq_ignore_ascii_case(DEFAULT_LABEL_PRESET) || BUILTIN_LABEL_PRESETS.iter().any(|(n, _)| name.eq_ignore_ascii_case(n))
}

impl LabelPreset {
    /// The built-in preset ([`DEFAULT_LABEL_PRESET`]).
    pub fn builtin() -> Self {
        Self::from_prefs(DEFAULT_LABEL_PRESET, &LabelPrefs::default())
    }

    /// Every built-in preset, [`DEFAULT_LABEL_PRESET`] first.
    pub fn builtins() -> Vec<Self> {
        let more = BUILTIN_LABEL_PRESETS.iter().map(|(name, labels)| Self {
            name: (*name).into(),
            labels: labels.iter().map(|(n, c)| PresetLabel { name: (*n).into(), color: (*c).into() }).collect(),
        });
        std::iter::once(Self::builtin()).chain(more).collect()
    }

    /// `labels`' names and colours as a preset called `name`.
    pub fn from_prefs(name: &str, labels: &LabelPrefs) -> Self {
        let entry = |l: Label| labels.colors.get(&label_id(l)).cloned().unwrap_or_else(|| default_label_color(l));
        Self { name: name.into(), labels: Label::ALL.iter().map(|l| entry(*l)).map(|c| PresetLabel { name: c.name, color: c.color }).collect() }
    }

    /// Whether `labels` has exactly this preset's names and colours.
    pub fn matches(&self, labels: &LabelPrefs) -> bool {
        Self::from_prefs(&self.name, labels) == *self
    }

    /// Give `labels` this preset's names and colours (the label defaults stay) and select it.
    pub fn apply(&self, labels: &mut LabelPrefs) {
        for (l, p) in Label::ALL.iter().zip(&self.labels) {
            labels.colors.insert(label_id(*l), LabelColor { name: p.name.clone(), color: p.color.clone() });
        }
        labels.preset = self.name.clone();
    }

    /// Check a preset file: at most 64 KiB of JSON with a name and exactly 16 labels, each with a
    /// name (trimmed, at most 64 characters) and a `#rrggbb` colour.
    pub fn parse(bytes: &[u8]) -> std::result::Result<Self, String> {
        if bytes.len() as u64 > LABEL_PRESET_MAX_BYTES {
            return Err("the file is too large to be a label color preset".into());
        }
        let mut p: Self = serde_json::from_slice(bytes).map_err(|e| format!("not a label color preset: {e}"))?;
        p.name = p.name.trim().to_string();
        if p.name.is_empty() || p.name.chars().count() > LABEL_NAME_MAX {
            return Err(format!("the preset needs a name of 1 to {LABEL_NAME_MAX} characters"));
        }
        if p.labels.len() != Label::ALL.len() {
            return Err(format!("a label color preset has {} labels; this file has {}", Label::ALL.len(), p.labels.len()));
        }
        for (i, l) in p.labels.iter_mut().enumerate() {
            l.name = l.name.trim().to_string();
            if l.name.chars().count() > LABEL_NAME_MAX {
                return Err(format!("label {}: the name is longer than {LABEL_NAME_MAX} characters", i + 1));
            }
            let rgb = l.color.strip_prefix('#').and(parse_hex(&l.color)).ok_or_else(|| format!("label {}: the color is not like #2f6bdf", i + 1))?;
            l.color = hex(rgb);
        }
        Ok(p)
    }

    /// Read and check a preset file ([`LabelPreset::parse`]).
    pub fn read(path: &Path) -> std::result::Result<Self, String> {
        use std::io::Read as _;
        let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut bytes = Vec::new();
        file.take(LABEL_PRESET_MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&bytes)
    }

    pub fn write(&self, path: &Path) -> std::result::Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        filmcraft_format::atomic_write(path, &bytes).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Save `labels`' names and colours to `path` as a preset named after the file.
    pub fn export(path: &Path, labels: &LabelPrefs) -> std::result::Result<Self, String> {
        let stem = path.file_stem().map(|s| s.to_string_lossy().trim().chars().take(LABEL_NAME_MAX).collect::<String>()).unwrap_or_default();
        let p = Self::from_prefs(if stem.is_empty() { "Labels" } else { &stem }, labels);
        p.write(path)?;
        Ok(p)
    }
}

/// Why a name cannot name a new label colour preset ([`Session::label_preset_name_error`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelPresetNameError {
    /// The name is blank.
    Empty,
    /// A built-in or saved preset has the name, ignoring case.
    Taken,
    /// The name has no letter or digit, or has a control character.
    Invalid,
}

impl LabelPresetNameError {
    /// The error as the dialog's status says it.
    pub fn message(self, name: &str) -> String {
        match self {
            Self::Empty => "a preset needs a name".into(),
            Self::Taken => format!("there is already a preset named “{name}”"),
            Self::Invalid => format!("“{name}” can't name a preset"),
        }
    }
}

/// Why `name` cannot name a new label colour preset beside the presets named `taken` (the built-ins among them): blank,
/// taken (ignoring case), or with no letter or digit to name its file by, or with a control character.
pub fn label_preset_name_error<'a>(name: &str, taken: impl IntoIterator<Item = &'a str>) -> Option<LabelPresetNameError> {
    let name = name.trim();
    if name.is_empty() {
        Some(LabelPresetNameError::Empty)
    } else if taken.into_iter().any(|other| other.trim().eq_ignore_ascii_case(name)) {
        Some(LabelPresetNameError::Taken)
    } else if !name.chars().any(char::is_alphanumeric) || name.chars().any(char::is_control) {
        Some(LabelPresetNameError::Invalid)
    } else {
        None
    }
}

/// The file name (without `.json`) of a preset named `name` in the presets folder: letters, digits, spaces and
/// `-_()`, every other character `_`, so a name never leaves the folder.
fn preset_file_stem(name: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || " -_()".contains(c) { c } else { '_' }).collect();
    safe.trim().to_owned()
}

impl Session {
    /// The label colour presets folder (None without a data directory, e.g. tests and the web).
    pub fn label_presets_dir(&self) -> Option<PathBuf> {
        self.prefs_path.as_deref().and_then(Path::parent).map(|d| d.join(LABEL_PRESETS_DIR))
    }

    /// The built-in presets, then the presets in the folder by name with the file each is in.
    /// Files that fail [`LabelPreset::parse`] and names already taken are left out.
    pub fn label_presets(&self) -> Vec<(LabelPreset, Option<PathBuf>)> {
        let mut found: Vec<(LabelPreset, Option<PathBuf>)> = self
            .label_presets_dir()
            .and_then(|d| std::fs::read_dir(d).ok())
            .into_iter()
            .flatten()
            .flatten()
            .take(LABEL_PRESETS_MAX)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
            .filter_map(|p| LabelPreset::read(&p).ok().map(|preset| (preset, Some(p))))
            .collect();
        found.sort_by_key(|(p, _)| p.name.to_lowercase());
        let mut out: Vec<(LabelPreset, Option<PathBuf>)> = LabelPreset::builtins().into_iter().map(|p| (p, None)).collect();
        for f in found {
            if !out.iter().any(|(p, _)| p.name.eq_ignore_ascii_case(&f.0.name)) {
                out.push(f);
            }
        }
        out
    }

    /// Copy the preset file at `path` into the presets folder, replacing a preset of the same
    /// name, and return it. One named like a built-in preset becomes "`<name>` (imported)".
    pub fn import_label_preset(&self, path: &Path) -> std::result::Result<LabelPreset, String> {
        let mut p = LabelPreset::read(path)?;
        if is_builtin_label_preset(&p.name) {
            p.name = format!("{} (imported)", p.name);
        }
        let dir = self.label_presets_dir().ok_or("there is no presets folder in this session")?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for (old, file) in self.label_presets() {
            if let Some(file) = file.filter(|_| old.name.eq_ignore_ascii_case(&p.name)) {
                std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            }
        }
        p.write(&dir.join(format!("{}.json", preset_file_stem(&p.name))))?;
        Ok(p)
    }

    /// Why `name` cannot name a new label colour preset ([`label_preset_name_error`] against the presets listed now).
    pub fn label_preset_name_error(&self, name: &str) -> Option<LabelPresetNameError> {
        let presets = self.label_presets();
        label_preset_name_error(name, presets.iter().map(|(p, _)| p.name.as_str()))
    }

    /// Save `labels` as a new preset named `name` in the presets folder. A name [`Self::label_preset_name_error`]
    /// refuses is an error, and so is a name whose file another preset already has: no file is replaced, and the
    /// file stays in the folder whatever the name holds (`/`, `..`).
    pub fn save_label_preset(&self, name: &str, labels: &LabelPrefs) -> std::result::Result<LabelPreset, String> {
        let name: String = name.trim().chars().take(LABEL_NAME_MAX).collect();
        if let Some(error) = self.label_preset_name_error(&name) {
            return Err(error.message(&name));
        }
        let dir = self.label_presets_dir().ok_or("there is no presets folder in this session")?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(format!("{}.json", preset_file_stem(&name)));
        if path.exists() {
            return Err(format!("{} already exists; choose another name", path.display()));
        }
        let preset = LabelPreset::from_prefs(&name, labels);
        preset.write(&path)?;
        Ok(preset)
    }

    /// Delete a preset from the presets folder (built-in presets can't be deleted).
    pub fn delete_label_preset(&self, name: &str) -> std::result::Result<(), String> {
        let (_, file) = self.label_presets().into_iter().find(|(p, _)| p.name == name).ok_or_else(|| format!("there is no label color preset “{name}”"))?;
        let file = file.ok_or("built-in presets can't be deleted")?;
        std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))
    }
}
