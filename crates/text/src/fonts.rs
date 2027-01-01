//! The font database: bundled fonts (always available, also on the web), the optional
//! [`CRAFT_FONTS`] (present when built with `CRAFT_FONTS_DIR`, also on the web) plus fonts
//! discovered by [`FontSource`]s (system font folders on native platforms).
//!
//! Faces are addressed by [`FaceId`] (an index that never changes for the life of the process).
//! [`resolve`] maps a family + style name (as stored in projects) to a face and the synthetic
//! bold/italic needed when the family lacks that style. Unknown families fall back to Inter.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::SystemTime;

use skrifa::instance::{LocationRef, Size};
use skrifa::{FontRef, MetadataProvider};

use crate::sfnt::{FaceNames, read_faces, read_faces_bytes};

/// Bundled fonts (SIL OFL 1.1; see `assets/fonts/*.attribution` and ATTRIBUTION.md).
pub static INTER_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
pub static INTER_MEDIUM: &[u8] = include_bytes!("../../../assets/fonts/Inter-Medium.ttf");
pub static INTER_SEMIBOLD: &[u8] = include_bytes!("../../../assets/fonts/Inter-SemiBold.ttf");
pub static INTER_BOLD: &[u8] = include_bytes!("../../../assets/fonts/Inter-Bold.ttf");
pub static INTER_ITALIC: &[u8] = include_bytes!("../../../assets/fonts/Inter-Italic.ttf");
pub static JETBRAINS_MONO_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");
pub static NOTO_SERIF_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/NotoSerif-Regular.ttf");

/// A font from the optional craft-fonts build input (empty unless built with `CRAFT_FONTS_DIR`; see
/// `build.rs` and storytold/craft-fonts `docs/integration.md`).
pub struct CraftFont {
    pub family: &'static str,
    pub style: &'static str,
    /// ISO 15924 scripts the font is for, e.g. `"Jpan"`.
    pub scripts: &'static [&'static str],
    pub bytes: &'static [u8],
}

pub use craft_fonts_build::ServedFace;

include!(concat!(env!("OUT_DIR"), "/craft_fonts.rs"));

/// The craft-fonts faces the web build's interface font stack fetches on demand from `fonts/ui/`
/// when text needs them (empty unless built with `CRAFT_FONTS_DIR`).
#[cfg(target_arch = "wasm32")]
pub static SERVED_FONTS: &[ServedFace] = include!(concat!(env!("OUT_DIR"), "/craft_fonts_served.rs"));

#[cfg(test)]
#[path = "../build/served_faces.rs"]
mod served_faces_rules;

#[cfg(test)]
mod craft_wasm_tests {
    use super::*;

    /// The web build embeds BIZ UDPGothic Regular and serves Devanagari, any other Indic faces,
    /// and the other small script fallbacks on demand under `fonts/ui/`.
    /// Skipped without craft-fonts.
    #[test]
    fn web_build_embeds_the_ui_font_and_serves_script_fallbacks() {
        if CRAFT_FONTS.is_empty() {
            eprintln!("skipped: built without craft-fonts");
            return;
        }
        assert!(CRAFT_WASM_FACES.contains(&("BIZ UDPGothic", "Regular")), "{CRAFT_WASM_FACES:?}");
        for (family, style) in CRAFT_WASM_FACES {
            assert!(CRAFT_FONTS.iter().any(|f| f.family == *family && f.style == *style), "{family} {style}");
        }
        assert!(CRAFT_WASM_SERVED_FACES.contains(&("Noto Sans Devanagari", "Regular")), "{CRAFT_WASM_SERVED_FACES:?}");
        #[cfg(not(target_arch = "wasm32"))]
        {
            for (family, style) in CRAFT_WASM_SERVED_FACES {
                assert!(CRAFT_FONTS.iter().any(|f| f.family == *family && f.style == *style), "{family} {style}");
            }
            assert!(CRAFT_FONTS.iter().any(|f| f.family == "Noto Sans Devanagari" && f.scripts.contains(&"Deva")));
        }
        #[cfg(target_arch = "wasm32")]
        {
            for (family, style) in CRAFT_WASM_SERVED_FACES {
                assert!(SERVED_FONTS.iter().any(|f| f.family == *family && f.style == *style), "{family} {style}");
            }
            assert!(SERVED_FONTS.iter().any(|f| f.family == "Noto Sans Devanagari" && f.scripts.contains(&"Deva")));
        }
        for font in CRAFT_FONTS {
            let expected = served_faces_rules::is_served_face(font.family, font.style, font.scripts);
            let actual = CRAFT_WASM_SERVED_FACES.contains(&(font.family, font.style));
            assert_eq!(actual, expected, "{} {}", font.family, font.style);
        }
    }
}

/// The craft-fonts entries for Japanese (`Jpan`), in [`CRAFT_FONTS`] order. Empty when the app was
/// built without craft-fonts.
pub fn craft_japanese() -> impl Iterator<Item = &'static CraftFont> {
    CRAFT_FONTS.iter().filter(|f| f.scripts.contains(&"Jpan"))
}

/// Origin of faces registered from [`CRAFT_FONTS`].
pub const CRAFT_ORIGIN: &str = "craft-fonts";

/// The default family for new text.
pub const DEFAULT_FAMILY: &str = "Inter";

/// Index of a face in the database.
pub type FaceId = usize;

/// Where a face's bytes come from.
#[derive(Clone, Debug)]
pub enum FaceData {
    Static(&'static [u8]),
    Shared(Arc<Vec<u8>>),
    /// A file read on first use.
    File(PathBuf),
}

/// Description of a face offered by a [`FontSource`].
#[derive(Clone, Debug)]
pub struct FaceInfo {
    pub family: String,
    pub style: String,
    pub weight: u16,
    pub italic: bool,
    pub index: u32,
    pub data: FaceData,
    /// "bundled", "system", …
    pub origin: &'static str,
}

impl FaceInfo {
    /// The file the face is read from.
    fn file(&self) -> Option<&PathBuf> {
        match &self.data {
            FaceData::File(path) => Some(path),
            FaceData::Static(_) | FaceData::Shared(_) => None,
        }
    }
}

/// Something that can list fonts (system folders, a web font picker, a project's font folder…).
pub trait FontSource: Send + Sync {
    fn faces(&self) -> Vec<FaceInfo>;
}

/// Scans font folders on disk (reading only name tables). Native only; on the web there are no
/// folders and the scan finds nothing.
pub struct DirectorySource {
    pub dirs: Vec<PathBuf>,
}

impl DirectorySource {
    /// The platform's standard font folders.
    pub fn system() -> Self {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        // Fonts activated through Adobe Fonts (Creative Cloud) live in a CoreSync folder that the
        // OS font manager lists but the standard folders don't hold (#1878); on Windows the files
        // there have no extension.
        if cfg!(target_os = "macos") {
            dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
            if let Some(h) = &home {
                dirs.push(h.join("Library/Fonts"));
                dirs.push(h.join("Library/Application Support/Adobe/CoreSync/plugins/livetype"));
            }
        } else if cfg!(windows) {
            let win = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
            dirs.push(win.join("Fonts"));
            if let Some(l) = std::env::var_os("LOCALAPPDATA") {
                dirs.push(PathBuf::from(l).join("Microsoft\\Windows\\Fonts"));
            }
            if let Some(a) = std::env::var_os("APPDATA") {
                dirs.push(PathBuf::from(a).join("Adobe\\CoreSync\\plugins\\livetype"));
            }
        } else if cfg!(unix) && !cfg!(target_arch = "wasm32") {
            dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
            if let Some(h) = &home {
                dirs.push(h.join(".local/share/fonts"));
                dirs.push(h.join(".fonts"));
            }
        }
        Self { dirs }
    }
}

fn walk(dir: &std::path::Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(file_type) = e.file_type() else { continue };
        // Font discovery is bounded to the configured folders: never follow a symlinked folder
        // into a loop or an unrelated tree. Symlinked font files (NixOS, home-manager, Debian
        // alternatives) still count.
        let is_file = if file_type.is_symlink() { std::fs::metadata(&p).is_ok_and(|m| m.is_file()) } else { file_type.is_file() };
        if file_type.is_dir() {
            if depth < 4 {
                walk(&p, depth + 1, out);
            }
        } else if is_file && is_font_file(&p) {
            out.push(p);
        }
    }
}

/// A font file by extension, or an extensionless file that starts with an OpenType / TrueType /
/// collection tag (Adobe Fonts stores its files without an extension on Windows).
fn is_font_file(p: &std::path::Path) -> bool {
    match p.extension().and_then(OsStr::to_str) {
        Some(x) => matches!(x.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"),
        None => {
            let mut tag = [0u8; 4];
            std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut tag)).is_ok()
                && matches!(&tag, [0, 1, 0, 0] | b"OTTO" | b"ttcf" | b"true")
        }
    }
}

#[cfg(all(test, unix))]
mod directory_tests {
    use super::walk;

    #[test]
    fn directory_source_does_not_follow_symlinked_font_trees() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let configured = root.path().join("configured");
        let foreign = root.path().join("foreign");
        std::fs::create_dir_all(&configured).unwrap();
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(configured.join("inside.ttf"), b"").unwrap();
        std::fs::write(foreign.join("outside.ttf"), b"").unwrap();
        symlink(&foreign, configured.join("loop")).unwrap();
        symlink(foreign.join("outside.ttf"), configured.join("linked.ttf")).unwrap();

        let mut found = Vec::new();
        walk(&configured, 0, &mut found);
        found.sort();
        assert_eq!(found, vec![configured.join("inside.ttf"), configured.join("linked.ttf")]);
    }
}

impl DirectorySource {
    fn files(&self) -> BTreeSet<PathBuf> {
        let mut files = Vec::new();
        for d in &self.dirs {
            walk(d, 0, &mut files);
        }
        files.into_iter().collect()
    }
}

impl FontSource for DirectorySource {
    fn faces(&self) -> Vec<FaceInfo> {
        self.files().iter().filter_map(|path| FontFile::read(path)).flat_map(|file| file.faces).collect()
    }
}

/// The size and the date of a file, to notice that it changed.
type Stamp = (u64, Option<SystemTime>);

/// A font file as it was when it was read.
#[derive(Clone)]
struct FontFile {
    stamp: Stamp,
    faces: Vec<FaceInfo>,
}

impl FontFile {
    /// `None` when no font can be read from `path`, such as one that is still being copied.
    fn read(path: &Path) -> Option<Self> {
        let mut file = std::fs::File::open(path).ok()?;
        let stamp = stamp(&file.metadata().ok()?);
        let faces: Vec<FaceInfo> = read_faces(&mut file).into_iter().map(|names| info_from(names, FaceData::File(path.to_path_buf()), "system")).collect();
        (!faces.is_empty()).then_some(Self { stamp, faces })
    }

    fn is_unchanged(&self, path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|metadata| stamp(&metadata) == self.stamp)
    }
}

fn stamp(metadata: &std::fs::Metadata) -> Stamp {
    (metadata.len(), metadata.modified().ok())
}

fn info_from(n: FaceNames, data: FaceData, origin: &'static str) -> FaceInfo {
    FaceInfo { family: n.family, style: n.style, weight: n.weight, italic: n.italic, index: n.index, data, origin }
}

/// A loaded (or loadable) face.
pub struct Face {
    pub id: FaceId,
    pub info: FaceInfo,
    bytes: OnceLock<Option<FaceBytes>>,
    shaper: OnceLock<harfrust::ShaperData>,
}

#[derive(Clone)]
enum FaceBytes {
    Static(&'static [u8]),
    Shared(Arc<Vec<u8>>),
}

impl FaceBytes {
    fn get(&self) -> &[u8] {
        match self {
            FaceBytes::Static(b) => b,
            FaceBytes::Shared(b) => b,
        }
    }
}

/// Vertical metrics at a pixel size (all positive distances, y down from the baseline for the
/// underline and strikethrough positions, which are the top edges of their strokes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub cap_height: f32,
    pub x_height: f32,
    pub underline_pos: f32,
    pub underline_thickness: f32,
    pub strikethrough_pos: f32,
    pub strikethrough_thickness: f32,
}

impl Face {
    fn new(id: FaceId, info: FaceInfo) -> Self {
        Self { id, info, bytes: OnceLock::new(), shaper: OnceLock::new() }
    }

    fn bytes(&self) -> Option<&[u8]> {
        self.bytes
            .get_or_init(|| match &self.info.data {
                FaceData::Static(b) => Some(FaceBytes::Static(b)),
                FaceData::Shared(b) => Some(FaceBytes::Shared(b.clone())),
                FaceData::File(p) => std::fs::read(p).ok().map(|v| FaceBytes::Shared(Arc::new(v))),
            })
            .as_ref()
            .map(FaceBytes::get)
    }
    /// A copy of the font file's bytes (None if it is missing or unreadable).
    pub fn data(&self) -> Option<Vec<u8>> {
        self.bytes().map(<[u8]>::to_vec)
    }
    /// The parsed font (None if the file is missing or unreadable).
    pub fn font(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(self.bytes()?, self.info.index).ok()
    }
    pub(crate) fn shaper_data(&self) -> Option<&harfrust::ShaperData> {
        let f = self.font()?;
        Some(self.shaper.get_or_init(|| harfrust::ShaperData::new(&f)))
    }
    pub fn units_per_em(&self) -> f32 {
        self.font().map(|f| f.metrics(Size::unscaled(), LocationRef::default()).units_per_em as f32).filter(|u| *u > 0.0).unwrap_or(1000.0)
    }
    /// Glyph for a character (None when the face does not cover it).
    pub fn glyph(&self, c: char) -> Option<u32> {
        self.font()?.charmap().map(c).map(|g| g.to_u32()).filter(|g| *g != 0)
    }
    pub fn has_char(&self, c: char) -> bool {
        self.glyph(c).is_some()
    }
    /// Whether the face covers every character of `text`. Unlike [`Face::has_char`], a face whose
    /// file is not loaded yet is read into a temporary buffer that is dropped afterwards, so
    /// probing many system faces does not keep every font file in memory.
    pub fn covers_text(&self, text: &str) -> bool {
        if let (FaceData::File(p), None) = (&self.info.data, self.bytes.get()) {
            let Ok(data) = std::fs::read(p) else { return false };
            let Ok(font) = FontRef::from_index(&data, self.info.index) else { return false };
            let charmap = font.charmap();
            return text.chars().all(|c| charmap.map(c).is_some_and(|g| g.to_u32() != 0));
        }
        text.chars().all(|c| self.has_char(c))
    }
    /// Height of the glyph's vertical origin above its baseline, in pixels.
    /// OpenType VORG takes precedence; TrueType uses the ink top plus vmtx's top bearing.
    pub(crate) fn vertical_origin(&self, gid: u32, px: f32) -> Option<f32> {
        use skrifa::raw::TableProvider;
        let font = self.font()?;
        let glyph = skrifa::GlyphId::new(gid);
        let units = match font.vorg() {
            Ok(table) => f32::from(table.vertical_origin_y(glyph)),
            Err(_) => {
                let bounds = font.glyph_metrics(Size::unscaled(), LocationRef::default()).bounds(glyph)?;
                bounds.y_max + f32::from(font.vmtx().ok()?.side_bearing(glyph)?)
            }
        };
        let origin = units * px / self.units_per_em();
        (origin.is_finite() && origin.abs() < px * 4.0).then_some(origin)
    }

    pub fn metrics(&self, px: f32) -> VMetrics {
        let Some(f) = self.font() else {
            return VMetrics {
                ascent: px * 0.8,
                descent: px * 0.2,
                cap_height: px * 0.7,
                x_height: px * 0.5,
                underline_pos: px * 0.1,
                underline_thickness: px * 0.06,
                strikethrough_pos: -px * 0.28,
                strikethrough_thickness: px * 0.06,
                ..Default::default()
            };
        };
        let m = f.metrics(Size::new(px), LocationRef::default());
        let x_height = m.x_height.unwrap_or(m.ascent * 0.5);
        // OS/2 strikeout: offset of the stroke's top above the baseline. Fonts that leave it zero
        // (or put it below the baseline) get a stroke centred on half the x-height.
        let strike_t = m.strikeout.map_or(px * 0.06, |d| d.thickness).max(px * 0.03);
        let strike_top = m.strikeout.map(|d| d.offset).filter(|o| *o > 0.0 && o.is_finite()).unwrap_or(x_height * 0.5 + strike_t * 0.5);
        VMetrics {
            ascent: m.ascent,
            descent: -m.descent,
            line_gap: m.leading,
            cap_height: m.cap_height.unwrap_or(m.ascent * 0.7),
            x_height,
            underline_pos: m.underline.map_or(px * 0.1, |u| -u.offset),
            underline_thickness: m.underline.map_or(px * 0.06, |u| u.thickness.max(px * 0.03)),
            strikethrough_pos: -strike_top,
            strikethrough_thickness: strike_t,
        }
    }
    /// Whether the face's GSUB offers an OpenType feature (e.g. `smcp`).
    pub fn has_feature(&self, tag: &[u8; 4]) -> bool {
        use skrifa::raw::TableProvider;
        let Some(f) = self.font() else { return false };
        let Ok(gsub) = f.gsub() else { return false };
        let Ok(list) = gsub.feature_list() else { return false };
        list.feature_records().iter().any(|r| r.feature_tag().to_be_bytes() == *tag)
    }
}

struct Db {
    faces: Vec<Arc<Face>>,
    /// Faces whose file changed or went away: only text that is already laid out still draws them.
    retired: HashSet<FaceId>,
    /// Known native Bengali families, indexed while reading names. No font files opened here.
    bengali: Vec<Arc<Face>>,
    /// Characters no face in `bengali` covers, so its files are not probed for them again.
    /// Cleared when a face joins `bengali`.
    bengali_misses: HashSet<char>,
    /// Served by [`face`] if no face is registered (the bundled faces always are).
    fallback: Arc<Face>,
    scanned: bool,
}

impl Db {
    fn current(&self) -> impl Iterator<Item = &Arc<Face>> {
        self.faces.iter().filter(|face| !self.retired.contains(&face.id))
    }

    fn add(&mut self, face: Arc<Face>) {
        if is_bengali_system_face(&face.info) {
            self.bengali.push(face.clone());
            self.bengali_misses.clear();
        }
        self.faces.push(face);
    }

    fn retire(&mut self, faces: &[Arc<Face>]) {
        self.retired.extend(faces.iter().map(|face| face.id));
        self.bengali.retain(|face| !self.retired.contains(&face.id));
    }
}

fn db() -> &'static RwLock<Db> {
    static DB: OnceLock<RwLock<Db>> = OnceLock::new();
    DB.get_or_init(|| {
        let info = FaceInfo {
            family: "Inter".into(),
            style: "Regular".into(),
            weight: 400,
            italic: false,
            index: 0,
            data: FaceData::Static(INTER_REGULAR),
            origin: "bundled",
        };
        let fallback = Arc::new(Face::new(0, info));
        let mut db = Db { faces: Vec::new(), retired: HashSet::new(), bengali: Vec::new(), bengali_misses: HashSet::new(), fallback, scanned: false };
        for b in [INTER_REGULAR, INTER_MEDIUM, INTER_SEMIBOLD, INTER_BOLD, INTER_ITALIC, JETBRAINS_MONO_REGULAR, NOTO_SERIF_REGULAR] {
            for n in read_faces_bytes(b) {
                push(&mut db, info_from(n, FaceData::Static(b), "bundled"));
            }
        }
        // after the bundled faces, before anything a FontSource finds (a system copy of the same
        // family + style is then skipped as a duplicate)
        for f in CRAFT_FONTS {
            for n in read_faces_bytes(f.bytes) {
                push(&mut db, info_from(n, FaceData::Static(f.bytes), CRAFT_ORIGIN));
            }
        }
        RwLock::new(db)
    })
}

fn is_bengali_system_face(info: &FaceInfo) -> bool {
    info.origin == "system"
        && ["Noto Sans Bengali", "Noto Serif Bengali", "Nirmala UI", "Vrinda", "Bangla Sangam MN", "Kohinoor Bangla"]
            .iter()
            .any(|family| info.family.eq_ignore_ascii_case(family))
}

fn push(db: &mut Db, info: FaceInfo) -> Arc<Face> {
    let face = Arc::new(Face::new(db.faces.len(), info));
    db.add(face.clone());
    face
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Monotonic counter incremented whenever new font faces are added to the database.
/// Layout and raster caches include this in their keys so newly registered fonts take effect.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Callback invoked when [`fallback_for`] finds no registered face covering a character.
type MissingCharHook = Box<dyn Fn(char) + Send + Sync>;

fn missing_char_hook() -> &'static OnceLock<MissingCharHook> {
    static HOOK: OnceLock<MissingCharHook> = OnceLock::new();
    &HOOK
}

/// Register a callback invoked when [`fallback_for`] finds no registered face covering a character
/// (used by the web build to trigger on-demand downloads of served fallback fonts).
pub fn set_missing_char_hook(hook: impl Fn(char) + Send + Sync + 'static) {
    let _ = missing_char_hook().set(Box::new(hook));
}

/// Per-face retry state with exponential backoff for on-demand font fetches.
/// Keeps requests deduplicated while in flight, suppresses re-fetching once loaded,
/// and retries failed faces after `2s, 4s, 8s, ...` capped at `600s`.
#[derive(Debug)]
pub struct FetchRetry<K> {
    states: std::collections::HashMap<K, FetchState>,
}

#[derive(Debug, Clone, Copy)]
enum FetchState {
    InFlight { attempts: u32 },
    Loaded,
    Failed { attempts: u32, retry_at: f64 },
}

impl<K> Default for FetchRetry<K> {
    fn default() -> Self {
        Self { states: std::collections::HashMap::new() }
    }
}

impl<K: Eq + std::hash::Hash> FetchRetry<K> {
    /// Initial retry delay after a failed fetch (seconds).
    pub const RETRY_FIRST_SECS: f64 = 2.0;
    /// Maximum retry delay after repeated failures (seconds).
    pub const RETRY_MAX_SECS: f64 = 600.0;
    const MAX_DOUBLINGS: u32 = 16;

    /// Returns `true` and marks `key` as in flight if it should be fetched at time `now` (seconds).
    /// Returns `false` if already in flight, already loaded, or waiting for its retry backoff.
    pub fn begin(&mut self, key: K, now: f64) -> bool {
        let attempts = match self.states.get(&key) {
            Some(FetchState::InFlight { .. } | FetchState::Loaded) => return false,
            Some(FetchState::Failed { retry_at, .. }) if now < *retry_at => return false,
            Some(FetchState::Failed { attempts, .. }) => *attempts,
            None => 0,
        };
        self.states.insert(key, FetchState::InFlight { attempts });
        true
    }

    /// Mark `key` as successfully loaded so it is not requested again.
    pub fn finish_ok(&mut self, key: K) {
        self.states.insert(key, FetchState::Loaded);
    }

    /// Record a failed fetch for `key` at time `now` (seconds) and return the backoff delay before
    /// the next retry is allowed.
    pub fn finish_err(&mut self, key: K, now: f64) -> f64 {
        let prev = match self.states.get(&key) {
            Some(FetchState::InFlight { attempts } | FetchState::Failed { attempts, .. }) => *attempts,
            _ => 0,
        };
        let attempts = prev.saturating_add(1);
        let exp = i32::try_from(attempts.saturating_sub(1).min(Self::MAX_DOUBLINGS)).unwrap_or(0);
        let delay = (Self::RETRY_FIRST_SECS * 2f64.powi(exp)).min(Self::RETRY_MAX_SECS);
        self.states.insert(key, FetchState::Failed { attempts, retry_at: now + delay });
        delay
    }
}

/// Whether any face in the font file bytes covers every character of `text`.
pub fn bytes_cover_text(bytes: &[u8], text: &str) -> bool {
    for index in 0..64u32 {
        let Ok(font) = FontRef::from_index(bytes, index) else { break };
        let charmap = font.charmap();
        if text.chars().all(|c| charmap.map(c).is_some_and(|g| g.to_u32() != 0)) {
            return true;
        }
    }
    false
}

/// Add faces from a source (skipping family+style pairs already present). Returns how many were
/// added.
pub fn add_source(src: &dyn FontSource) -> usize {
    change_faces(&HashSet::new(), &src.faces()).unwrap_or(0)
}

/// Replaces the faces of the `outdated` files with those of `faces` whose family+style is missing. Returns how many
/// faces came and went, or `None`, with nothing changed, when the successor of a loaded face can't be read.
fn change_faces(outdated: &HashSet<PathBuf>, faces: &[FaceInfo]) -> Option<usize> {
    let mut d = db().write().unwrap_or_else(PoisonError::into_inner);
    let (retired, kept): (Vec<_>, Vec<_>) = d.current().cloned().partition(|face| face.info.file().is_some_and(|file| outdated.contains(file)));
    // only a loaded face stands in for the characters other fonts lack
    let loaded: HashSet<Name> = retired.iter().filter(|face| face.bytes.get().is_some()).map(|face| name(&face.info)).collect();
    let mut present: HashSet<Name> = kept.iter().map(|face| name(&face.info)).collect();
    let mut added = Vec::new();
    for info in faces {
        if !present.insert(name(info)) {
            continue;
        }
        let face = Face::new(d.faces.len() + added.len(), info.clone());
        if loaded.contains(&name(info)) && face.bytes().is_none() {
            return None;
        }
        added.push(Arc::new(face));
    }
    let changes = retired.len() + added.len();
    d.retire(&retired);
    added.into_iter().for_each(|face| d.add(face));
    if changes > 0 {
        GENERATION.fetch_add(1, Ordering::Release);
    }
    Some(changes)
}

/// Family and style, in lowercase.
type Name = (String, String);

fn name(info: &FaceInfo) -> Name {
    (info.family.to_ascii_lowercase(), info.style.to_ascii_lowercase())
}

/// Register a font from memory (e.g. a font file the user picked on the web). Returns its faces.
pub fn add_font_data(data: Vec<u8>) -> Vec<FaceId> {
    let data = Arc::new(data);
    let names = read_faces_bytes(&data);
    let mut d = db().write().unwrap_or_else(PoisonError::into_inner);
    let ids: Vec<FaceId> = names.into_iter().map(|n| push(&mut d, info_from(n, FaceData::Shared(data.clone()), "user")).id).collect();
    if !ids.is_empty() {
        GENERATION.fetch_add(1, Ordering::Release);
    }
    ids
}

/// Scan the system font folders once (native only; a no-op on wasm). Returns the number of faces
/// added by this call.
pub fn scan_system() -> usize {
    let mut files = files_read();
    if system_scanned() {
        return 0;
    }
    let n = if cfg!(target_arch = "wasm32") { 0 } else { update_files(&DirectorySource::system(), &mut files) };
    db().write().unwrap_or_else(PoisonError::into_inner).scanned = true;
    n
}

/// Look for fonts installed, updated or removed since the system font folders were scanned (that first
/// scan, when there was none yet, counts as nothing new). Returns how many faces came and went.
pub fn rescan_system() -> usize {
    if !system_scanned() {
        scan_system();
        return 0;
    }
    if cfg!(target_arch = "wasm32") {
        return 0;
    }
    update_files(&DirectorySource::system(), &mut files_read())
}

/// Brings `known`, the font files of `source` read so far, and their faces up to date. Returns how many faces came
/// and went. When a font in use can't be read in its new file, all stays as it was until the next time.
fn update_files(source: &DirectorySource, known: &mut BTreeMap<PathBuf, FontFile>) -> usize {
    let present = source.files();
    let mut files = known.clone();
    let mut outdated: HashSet<PathBuf> = files.keys().filter(|path| !present.contains(*path) && is_gone(path)).cloned().collect();
    files.retain(|path, _| !outdated.contains(path));
    let mut read_any = false;
    for path in present {
        if files.get(&path).is_some_and(|file| file.is_unchanged(&path)) {
            continue;
        }
        // a file that can't be read stays as it was known, and is tried again next time
        let Some(file) = FontFile::read(&path) else { continue };
        read_any = true;
        if files.insert(path.clone(), file).is_some() {
            outdated.insert(path);
        }
    }
    if !read_any && outdated.is_empty() {
        return 0;
    }
    // all of them: another file may hold a face that went away with its own
    let faces: Vec<FaceInfo> = files.values().flat_map(|file| &file.faces).cloned().collect();
    let Some(changes) = change_faces(&outdated, &faces) else { return 0 };
    *known = files;
    changes
}

/// Whether `path` was removed; a folder that can't be read for now says nothing about its files.
fn is_gone(path: &Path) -> bool {
    path.try_exists().is_ok_and(|exists| !exists)
}

/// Held for a whole scan: a concurrent caller waits for the complete list instead of returning
/// early and resolving against a half-filled database.
fn files_read() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, FontFile>> {
    static READ: std::sync::Mutex<BTreeMap<PathBuf, FontFile>> = std::sync::Mutex::new(BTreeMap::new());
    READ.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn system_scanned() -> bool {
    db().read().unwrap_or_else(PoisonError::into_inner).scanned
}

/// A face by id (unknown ids give the default face).
// The bundled faces are compiled in (`include_bytes!`) and registered when the database is
// created, so `faces` is never empty; the fallback only covers a corrupt bundle.
pub fn face(id: FaceId) -> Arc<Face> {
    let d = db().read().unwrap_or_else(PoisonError::into_inner);
    d.faces.get(id).or_else(|| d.faces.first()).unwrap_or(&d.fallback).clone()
}

/// All faces (bundled first).
pub fn all_faces() -> Vec<Arc<Face>> {
    db().read().unwrap_or_else(PoisonError::into_inner).current().cloned().collect()
}

/// Families with their style names, sorted by family; styles in weight order.
pub fn families() -> Vec<(String, Vec<String>)> {
    let mut m: std::collections::BTreeMap<String, Vec<(bool, u16, String)>> = Default::default();
    for f in all_faces() {
        let v = m.entry(f.info.family.clone()).or_default();
        if !v.iter().any(|(_, _, s)| s == &f.info.style) {
            v.push((f.info.italic, f.info.weight, f.info.style.clone()));
        }
    }
    m.into_iter()
        .map(|(k, mut v)| {
            v.sort();
            (k, v.into_iter().map(|(_, _, s)| s).collect())
        })
        .collect()
}

/// `families()` for a picker: scans the system fonts first (once), so the list taken on the first
/// opening already holds the installed families.
pub fn picker_families() -> Vec<(String, Vec<String>)> {
    scan_system();
    families()
}

/// The face chosen for a family/style request, plus synthetic emboldening / slant when the family
/// lacks a real bold / italic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Resolved {
    pub face: FaceId,
    pub synth_bold: bool,
    pub synth_italic: bool,
    /// The requested family was not found (Premiere shows such fonts as missing).
    pub missing: bool,
}

fn style_wants(style: &str) -> (u16, bool) {
    let s = style.to_ascii_lowercase().replace([' ', '-'], "");
    let italic = s.contains("italic") || s.contains("oblique");
    let w = if s.contains("thin") || s.contains("hairline") {
        100
    } else if s.contains("extralight") || s.contains("ultralight") {
        200
    } else if s.contains("light") {
        300
    } else if s.contains("medium") {
        500
    } else if s.contains("semibold") || s.contains("demibold") {
        600
    } else if s.contains("extrabold") || s.contains("ultrabold") {
        800
    } else if s.contains("black") || s.contains("heavy") {
        900
    } else if s.contains("bold") {
        700
    } else {
        400
    };
    (w, italic)
}

/// Resolve a family + style name. Family matching is case-insensitive; a style that the family
/// lacks picks the nearest weight and synthesises bold (≥ 600 requested, ≤ 500 found) or italic.
pub fn resolve(family: &str, style: &str) -> Resolved {
    resolve_with(family, style, system_scanned(), || {
        scan_system();
    })
}

fn resolve_with(family: &str, style: &str, scanned: bool, scan: impl FnOnce()) -> Resolved {
    if let Some((r, exact)) = resolve_in(family, style) {
        if exact || scanned || family.is_empty() {
            return r;
        }
        // A bundled family may ship only a subset of weights while the system has more installed.
        scan();
        return resolve_in(family, style).map_or(r, |(r2, _)| r2);
    }
    if !scanned && !family.is_empty() && !family.eq_ignore_ascii_case(DEFAULT_FAMILY) {
        scan();
        if let Some((r, _)) = resolve_in(family, style) {
            return r;
        }
    }
    let mut r = resolve_in(DEFAULT_FAMILY, style).map_or(Resolved { face: 0, synth_bold: false, synth_italic: false, missing: true }, |(r, _)| r);
    r.missing = !family.is_empty() && !family.eq_ignore_ascii_case(DEFAULT_FAMILY);
    r
}

fn resolve_in(family: &str, style: &str) -> Option<(Resolved, bool)> {
    let faces = all_faces();
    let fam: Vec<&Arc<Face>> = faces.iter().filter(|f| f.info.family.eq_ignore_ascii_case(family)).collect();
    if fam.is_empty() {
        return None;
    }
    if let Some(f) = fam.iter().find(|f| f.info.style.eq_ignore_ascii_case(style)) {
        return Some((Resolved { face: f.id, synth_bold: false, synth_italic: false, missing: false }, true));
    }
    let (w, it) = style_wants(style);
    let best = fam.iter().min_by_key(|f| {
        let italic_pen = if f.info.italic == it { 0 } else { 1000 };
        italic_pen + (f.info.weight as i32 - w as i32).unsigned_abs()
    })?;
    let exact = best.info.italic == it && best.info.weight == w;
    Some((Resolved { face: best.id, synth_bold: w >= 600 && best.info.weight <= 500, synth_italic: it && !best.info.italic, missing: false }, exact))
}

/// Whether a family name reads as a serif face (Noto Serif, Shippori Mincho, …), to pick a Mincho
/// fallback for serif text and a Gothic one otherwise.
fn is_serif(family: &str) -> bool {
    let f = family.to_ascii_lowercase();
    (f.contains("serif") && !f.contains("sans")) || f.contains("mincho")
}

/// The listed Bengali system face that covers `c`, nearest in style to `like`.
fn bengali_fallback(c: char, serif: bool, like: &FaceInfo) -> Option<FaceId> {
    // Release the database lock before the file reads.
    let mut candidates = {
        let d = db().read().unwrap_or_else(PoisonError::into_inner);
        if d.bengali_misses.contains(&c) {
            return None;
        }
        d.bengali.clone()
    };
    candidates.sort_by_key(|f| (is_serif(&f.info.family) != serif, f.info.italic != like.italic, f.info.weight.abs_diff(like.weight)));
    let mut buf = [0; 4];
    let text: &str = c.encode_utf8(&mut buf);
    // `covers_text` drops the bytes of a face that lacks `c`; `has_char` then keeps the chosen
    // file loaded, so the next character does not read it again.
    if let Some(f) = candidates.iter().find(|f| f.covers_text(text) && f.has_char(c)) {
        return Some(f.id);
    }
    let mut d = db().write().unwrap_or_else(PoisonError::into_inner);
    // A face registered during the probe has not been asked.
    if d.bengali.iter().all(|face| candidates.iter().any(|asked| asked.id == face.id)) {
        d.bengali_misses.insert(c);
    }
    None
}

/// A face that covers `c`, preferring `prefer`, else `prefer` itself. Bundled, craft-fonts and
/// already-loaded faces are searched, in that order.
///
/// Except on wasm, a character in the Bengali block, a danda or a double danda also looks among
/// the listed Bengali system families, loaded or not, if no bundled, craft-fonts or other loaded
/// face covers it. That lookup blocks on disk I/O: it may run the one-time system scan and read
/// font files.
pub fn fallback_for(c: char, prefer: FaceId) -> FaceId {
    let p = face(prefer);
    if p.has_char(c) || c.is_control() {
        return prefer;
    }
    let faces = all_faces();
    // prefer a face of the same italic-ness that is bundled (cheap), then anything loaded already
    for f in faces.iter().filter(|f| f.info.origin == "bundled") {
        if f.has_char(c) {
            return f.id;
        }
    }
    // then the craft-fonts faces (Japanese): Mincho for serif text, Gothic otherwise, nearest weight
    let serif = is_serif(&p.info.family);
    let mut craft: Vec<&Arc<Face>> = faces.iter().filter(|f| f.info.origin == CRAFT_ORIGIN).collect();
    craft.sort_by_key(|f| (is_serif(&f.info.family) != serif, f.info.italic != p.info.italic, f.info.weight.abs_diff(p.info.weight)));
    for f in craft {
        if f.has_char(c) {
            return f.id;
        }
    }
    // Bengali text shares the danda and double danda with the Devanagari block.
    let bengali = !cfg!(target_arch = "wasm32") && matches!(c, '\u{0964}' | '\u{0965}' | '\u{0980}'..='\u{09ff}');
    for f in faces.iter().filter(|f| f.info.origin != "bundled" && f.bytes.get().is_some()) {
        // Rank cached Bengali faces together with unopened styles. A prior Regular
        // lookup must not hide an installed Bold face.
        if bengali && is_bengali_system_face(&f.info) {
            continue;
        }
        if f.has_char(c) {
            return f.id;
        }
    }
    if bengali {
        if !system_scanned() {
            scan_system();
        }
        if let Some(id) = bengali_fallback(c, serif, &p.info) {
            return id;
        }
    }
    if let Some(hook) = missing_char_hook().get() {
        hook(c);
    }
    prefer
}

/// Whether `bytes` is a font file that maps every character of `sample` to a glyph. The web build
/// checks a language font it fetched before installing it.
pub fn font_bytes_cover(bytes: &[u8], sample: &str) -> bool {
    let Ok(font) = FontRef::from_index(bytes, 0) else { return false };
    let charmap = font.charmap();
    sample.chars().all(|ch| charmap.map(ch).is_some_and(|glyph| glyph.to_u32() != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fetched_font_must_parse_and_cover_its_sample() {
        assert!(!font_bytes_cover(b"not a font", "中文"));
        assert!(!font_bytes_cover(INTER_REGULAR, "中文"));
        assert!(font_bytes_cover(INTER_REGULAR, "FilmCraft"));
    }

    #[test]
    fn bundled_families_and_resolution() {
        let fams = families();
        let inter = fams.iter().find(|(f, _)| f == "Inter").expect("Inter");
        for s in ["Regular", "Medium", "SemiBold", "Bold", "Italic"] {
            assert!(inter.1.iter().any(|x| x == s), "{s} in {:?}", inter.1);
        }
        assert!(fams.iter().any(|(f, _)| f == "Noto Serif"));
        assert!(fams.iter().any(|(f, _)| f == "JetBrains Mono"));
        let b = resolve("inter", "bold");
        assert_eq!(face(b.face).info.style, "Bold");
        assert!(!b.synth_bold);
        // Noto Serif has only Regular: Bold Italic is synthesised
        let s = resolve("Noto Serif", "Bold Italic");
        assert_eq!(face(s.face).info.family, "Noto Serif");
        assert!(s.synth_bold && s.synth_italic);
        // Inter Bold Italic: nearest is Italic (400) → synth bold
        let bi = resolve("Inter", "Bold Italic");
        assert!(face(bi.face).info.italic && bi.synth_bold && !bi.synth_italic);
    }

    #[test]
    fn bundled_family_scans_system_before_synthesising() {
        // Exact bundled match must stay lazy and not scan.
        let mut scanned = false;
        let exact = resolve_with("Inter", "Bold", false, || scanned = true);
        assert!(!scanned);
        assert!(!exact.synth_bold);
        // A missing style on a bundled family scans before falling back to synthetic weights.
        let mut scanned = false;
        let _ = resolve_with("Noto Serif", "Black Italic", false, || scanned = true);
        assert!(scanned);
    }

    #[test]
    fn missing_family_falls_back_to_inter() {
        let r = resolve("No Such Font Family 123", "Regular");
        assert_eq!(face(r.face).info.family, "Inter");
        assert!(r.missing);
    }

    /// Native: the system scan reads name tables only and resolves families installed there.
    #[test]
    fn system_scan_finds_fonts() {
        let t = std::time::Instant::now();
        scan_system(); // (another test may have triggered the scan already)
        let n = all_faces().iter().filter(|f| f.info.origin == "system").count();
        eprintln!("system fonts: {n} faces in {:?}", t.elapsed());
        assert_eq!(scan_system(), 0, "scans once");
        if cfg!(target_os = "macos") {
            assert!(n > 20, "{n}");
            let r = resolve("Helvetica", "Bold");
            assert_eq!(face(r.face).info.family, "Helvetica");
            let l = crate::layout("Helvetica", &crate::TextStyle { family: "Helvetica".into(), size: 30.0, ..Default::default() }, &Default::default());
            assert!(!l.missing_font && l.glyphs.iter().all(|g| g.id != 0));
        }
    }

    /// craft-fonts faces are registered after the bundled ones and serve Japanese characters the
    /// requested face lacks: Gothic for sans text, Mincho for serif text.
    #[test]
    fn japanese_falls_back_to_craft_fonts() {
        let craft: Vec<_> = all_faces().into_iter().filter(|f| f.info.origin == CRAFT_ORIGIN).collect();
        if craft_japanese().next().is_none() {
            eprintln!("SKIPPED: built without craft-fonts (set CRAFT_FONTS_DIR to run)");
            assert!(craft.is_empty());
            return;
        }
        assert!(craft.len() >= craft_japanese().count(), "{} faces", craft.len());
        let bundled = all_faces().iter().take_while(|f| f.info.origin == "bundled").count();
        assert!(craft.iter().all(|f| f.id >= bundled), "craft-fonts faces come after the bundled faces");
        let sans = resolve("Inter", "Regular").face;
        let serif = resolve("Noto Serif", "Regular").face;
        for c in "日本語の文字".chars() {
            let g = face(fallback_for(c, sans));
            assert_eq!(g.info.origin, CRAFT_ORIGIN, "{c}");
            assert!(g.has_char(c) && !is_serif(&g.info.family), "{c}: {}", g.info.family);
            let m = face(fallback_for(c, serif));
            assert!(m.has_char(c) && is_serif(&m.info.family), "{c}: {}", m.info.family);
        }
        // the bold UI face for bold text
        let bold = face(fallback_for('日', resolve("Inter", "Bold").face));
        assert!(bold.info.weight >= 600, "{} {}", bold.info.family, bold.info.style);
        // and laid out with real glyphs (no tofu)
        let l = crate::layout("日本語の文字", &crate::TextStyle { size: 40.0, ..Default::default() }, &Default::default());
        assert_eq!(l.glyphs.len(), 6);
        assert!(l.glyphs.iter().all(|g| g.id != 0), "{:?}", l.glyphs);
    }

    #[test]
    fn metrics_and_coverage() {
        let f = face(resolve("Inter", "Regular").face);
        let m = f.metrics(100.0);
        assert!(m.ascent > 80.0 && m.ascent < 110.0, "{m:?}");
        assert!(m.descent > 10.0 && m.descent < 40.0);
        assert!(m.cap_height > 60.0 && m.cap_height < 80.0);
        assert!(f.has_char('A') && f.has_char('Ж'));
        assert!(!f.has_char('\u{5d0}'), "Inter has no Hebrew");
        assert!(f.has_feature(b"liga") || f.has_feature(b"calt"));
    }

    #[test]
    fn adobe_fonts_folders_are_scanned() {
        // #1878: macOS keeps activated fonts as hidden `.r/.<id>.otf`, Windows as `r/<id>` without an extension
        let root = std::env::temp_dir().join(format!("filmcraft-livetype-{}", std::process::id()));
        for d in [".r", "r"] {
            std::fs::create_dir_all(root.join(d)).expect("temp dir");
        }
        std::fs::write(root.join(".r/.12345.otf"), INTER_REGULAR).expect("write");
        std::fs::write(root.join("r/12346"), INTER_REGULAR).expect("write");
        std::fs::write(root.join("r/12347"), b"not a font").expect("write");
        let faces = DirectorySource { dirs: vec![root.clone()] }.faces();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(faces.iter().filter(|f| f.family == "Inter").count(), 2, "{:?}", faces.iter().map(|f| &f.data).collect::<Vec<_>>());
        // and the system scan includes the whole CoreSync path
        let expected = if cfg!(target_os = "macos") {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join("Library/Application Support/Adobe/CoreSync/plugins/livetype"))
        } else if cfg!(windows) {
            std::env::var_os("APPDATA").map(|a| std::path::PathBuf::from(a).join("Adobe\\CoreSync\\plugins\\livetype"))
        } else {
            None
        };
        if let Some(expected) = expected {
            assert!(DirectorySource::system().dirs.contains(&expected), "{expected:?}");
        }
    }

    /// `INTER_REGULAR` under the family name `family` (5 letters, like Inter).
    fn renamed_inter(family: &str) -> Vec<u8> {
        renamed(INTER_REGULAR, "Inter", family)
    }

    /// `font` with `from` replaced by `to`, of the same length, in its names.
    fn renamed(font: &[u8], from: &str, to: &str) -> Vec<u8> {
        let utf16 = |name: &str| name.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
        let (from, to) = (utf16(from), utf16(to));
        let mut data = font.to_vec();
        for at in 0..data.len() - from.len() {
            if data[at..].starts_with(&from) {
                data[at..at + to.len()].copy_from_slice(&to);
            }
        }
        data
    }

    /// #5083: a font installed after the first scan is found, and text that waited for it is laid out with it.
    #[test]
    fn a_font_installed_after_the_scan_is_used() {
        let root = std::env::temp_dir().join(format!("filmcraft-new-font-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let source = DirectorySource { dirs: vec![root.clone()] };
        let mut read = BTreeMap::new();
        std::fs::write(root.join("old.ttf"), renamed_inter("Oldfn")).expect("write");
        assert_eq!(update_files(&source, &mut read), 1);
        let style = crate::TextStyle { family: "Newfn".into(), ..Default::default() };
        let layout = || crate::layout("Title", &style, &Default::default());
        assert!(resolve("Newfn", "Regular").missing);
        let before = layout();

        std::fs::write(root.join("new.ttf"), renamed_inter("Newfn")).expect("write");
        assert_eq!(update_files(&source, &mut read), 1, "the file already read is left alone");
        let found = resolve("Newfn", "Regular");
        assert!(!found.missing);
        assert_eq!(face(found.face).info.family, "Newfn");
        assert!(!Arc::ptr_eq(&before, &layout()), "the text is laid out again");

        assert_eq!(update_files(&source, &mut read), 0, "nothing new");

        std::fs::rename(root.join("new.ttf"), root.join("moved.ttf")).expect("move");
        assert_eq!(update_files(&source, &mut read), 2, "the font is read from its new file");
        std::fs::rename(root.join("moved.ttf"), root.join("new.ttf")).expect("move");
        assert_eq!(update_files(&source, &mut read), 2, "and back");
        assert!(face(resolve("Newfn", "Regular").face).data().is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An installed file that changes is read again: its new faces are found, and a face it already had is drawn with
    /// its new shapes.
    #[test]
    fn a_font_file_that_changes_is_read_again() {
        let root = std::env::temp_dir().join(format!("filmcraft-changed-font-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let source = DirectorySource { dirs: vec![root.clone()] };
        let mut read = BTreeMap::new();
        let mut install = |data: Vec<u8>| {
            std::fs::write(root.join("font.ttf"), data).expect("write");
            update_files(&source, &mut read)
        };
        let style = crate::TextStyle { family: "Chgfn".into(), style: "Italic".into(), ..Default::default() };
        let glyph = || crate::layout("a", &style, &Default::default()).glyphs[0];
        let draw = |glyph| crate::render::glyph_mask(&glyph, 40.0, 0.0).expect("a drawn glyph").mask.a.clone();

        assert_eq!(install(renamed(INTER_ITALIC, "Inter", "Chgfn")), 1);
        let italic = glyph();
        let shape = draw(italic);
        let upright = renamed(&renamed(INTER_MEDIUM, "Inter", "Chgfn"), "Medium", "Italic");
        assert_eq!(install(upright), 2, "the same family and style, with other shapes");
        let medium = glyph();
        assert_eq!(italic.id, medium.id, "the caches could mix them up");
        assert_ne!(shape, draw(medium));
        assert_ne!(italic.face, medium.face, "text laid out before keeps its own face");
        assert_eq!(families().iter().filter(|(family, _)| family == "Chgfn").count(), 1);

        assert!(face(medium.face).bytes.get().is_some());
        assert_eq!(install(renamed(INTER_ITALIC, "Inter", "Chgfn")), 2);
        assert!(face(resolve("Chgfn", "Italic").face).bytes.get().is_some(), "it still stands in for other fonts");

        assert_eq!(install(INTER_ITALIC[..100].to_vec()), 0, "a file that is still being copied");
        assert!(!resolve("Chgfn", "Italic").missing);

        assert_eq!(install(renamed(INTER_REGULAR, "Inter", "Addfn")), 2, "one face came, one went");
        assert!(!resolve("Addfn", "Regular").missing);
        assert!(resolve("Chgfn", "Italic").missing);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A font in use whose new file can't be read stays, and is replaced once the file can be.
    #[test]
    fn a_font_in_use_stays_until_its_successor_can_be_read() {
        let root = std::env::temp_dir().join(format!("filmcraft-unread-font-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let (old, new) = (root.join("old.ttf"), root.join("new.ttf"));
        std::fs::write(&old, renamed_inter("Usefn")).expect("write");
        let faces = FontFile::read(&old).expect("a font").faces;
        assert_eq!(change_faces(&HashSet::new(), &faces), Some(1));
        let in_use = resolve("Usefn", "Regular").face;
        assert!(face(in_use).data().is_some());

        let outdated = HashSet::from([old.clone()]);
        let moved: Vec<FaceInfo> = faces.into_iter().map(|info| FaceInfo { data: FaceData::File(new.clone()), ..info }).collect();
        assert_eq!(change_faces(&outdated, &moved), None, "the new file can't be read yet");
        assert_eq!(resolve("Usefn", "Regular").face, in_use);

        std::fs::rename(&old, &new).expect("move");
        assert_eq!(change_faces(&outdated, &moved), Some(2));
        let found = resolve("Usefn", "Regular");
        assert!(!found.missing && found.face != in_use && face(found.face).data().is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A font that is removed goes, unless another file has it too.
    #[test]
    fn a_removed_font_goes_with_its_last_file() {
        let root = std::env::temp_dir().join(format!("filmcraft-removed-font-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let source = DirectorySource { dirs: vec![root.clone()] };
        let mut read = BTreeMap::new();
        let (first, second) = (root.join("a.ttf"), root.join("b.ttf"));
        std::fs::write(&first, renamed_inter("Gonfn")).expect("write");
        std::fs::write(&second, renamed_inter("Gonfn")).expect("write");
        assert_eq!(update_files(&source, &mut read), 1);

        std::fs::remove_file(&first).expect("remove");
        assert_eq!(update_files(&source, &mut read), 2);
        let found = resolve("Gonfn", "Regular");
        assert!(!found.missing && face(found.face).data().is_some(), "read from the other file");

        std::fs::remove_file(&second).expect("remove");
        assert_eq!(update_files(&source, &mut read), 1);
        assert!(resolve("Gonfn", "Regular").missing);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Bengali text looks for its font among the installed ones: one that changed or went away is not used any more, and
    /// one that came is.
    #[test]
    fn bengali_text_follows_installed_fonts() {
        // a font with one glyph, for an unassigned character that no other font has
        let words = [0x00010000, 0x00010010, 0, u32::from_be_bytes(*b"cmap"), 0, 28, 40, 1, 0x0003000a, 12, 0x000c0000, 28, 0, 1, 0x9ff, 0x9ff, 1];
        let folder = tempfile::tempdir().expect("temp dir");
        let path = folder.path().join("bengali.ttf");
        std::fs::write(&path, words.into_iter().flat_map(u32::to_be_bytes).collect::<Vec<u8>>()).expect("write");
        let (family, style) = ("Kohinoor Bangla".to_string(), "Fixture".to_string());
        let info = FaceInfo { family, style, weight: 400, italic: false, index: 0, data: FaceData::File(path.clone()), origin: "system" };
        let (installed, file) = ([info], HashSet::from([path]));
        let prefer = resolve("Inter", "Regular").face;
        let found = || fallback_for('\u{9ff}', prefer);

        assert_eq!(found(), prefer);
        assert_eq!(change_faces(&HashSet::new(), &installed), Some(1));
        let first = found();
        assert!(face(first).has_char('\u{9ff}'));
        assert_eq!(change_faces(&file, &installed), Some(2), "the file changed");
        let second = found();
        assert!(second != first && face(second).has_char('\u{9ff}'));
        assert_eq!(change_faces(&file, &[]), Some(1), "removed");
        assert_eq!(found(), prefer);
        assert_eq!(change_faces(&HashSet::new(), &installed), Some(1), "installed again");
        assert!(face(found()).has_char('\u{9ff}'));
    }

    #[test]
    fn covers_text_does_not_keep_file_bytes() {
        let path = std::env::temp_dir().join(format!("filmcraft-covers-text-{}.ttf", std::process::id()));
        std::fs::write(&path, INTER_REGULAR).expect("write temp font");
        let info = FaceInfo {
            family: "Inter".into(),
            style: "Regular".into(),
            weight: 400,
            italic: false,
            index: 0,
            data: FaceData::File(path.clone()),
            origin: "system",
        };
        let f = Face::new(0, info);
        assert!(f.covers_text("A\u{416}"));
        assert!(!f.covers_text("A\u{5d0}"));
        assert!(f.bytes.get().is_none(), "probing coverage must not cache the file");
        assert!(f.data().is_some());
        assert!(f.bytes.get().is_some());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fetch_retry_deduplicates_in_flight_and_backs_off_after_failure() {
        let mut retry = FetchRetry::default();
        let hindi = "fonts/ui/noto-sans-devanagari/NotoSansDevanagari-Regular.ttf";
        let thai = "fonts/ui/noto-sans-thai/NotoSansThai.ttf";

        // Deduplicated while in flight.
        assert!(retry.begin(hindi, 0.0));
        assert!(!retry.begin(hindi, 0.5));
        assert!(retry.begin(thai, 0.5));
        assert!(!retry.begin(thai, 0.6));

        // First failure waits 2s before retry.
        assert_eq!(retry.finish_err(hindi, 1.0), 2.0);
        assert!(!retry.begin(hindi, 2.9));
        assert!(retry.begin(hindi, 3.0));
        assert!(!retry.begin(hindi, 3.1));

        // Recovery succeeds and prevents further fetches.
        retry.finish_ok(hindi);
        assert!(!retry.begin(hindi, 100.0));

        // Thai backs off cleanly (2s, 4s, ... capped at 600s) then recovers.
        assert_eq!(retry.finish_err(thai, 1.0), 2.0);
        assert!(!retry.begin(thai, 2.5));
        assert!(retry.begin(thai, 3.0));
        assert_eq!(retry.finish_err(thai, 3.0), 4.0);
        assert!(!retry.begin(thai, 6.9));
        assert!(retry.begin(thai, 7.0));
        retry.finish_ok(thai);
        assert!(!retry.begin(thai, 1000.0));
    }

    #[test]
    fn adding_a_font_source_bumps_generation_and_invalidates_layout_cache() {
        let before = generation();
        let style = crate::TextStyle { family: "Inter".into(), size: 24.0, ..Default::default() };
        let para = crate::ParagraphStyle::default();
        let first = crate::layout("नमस्ते दुनिया", &style, &para);

        // Register a unique face name so `add_source` adds an entry and bumps `generation()`.
        let unique = format!("TestGenBump-{}", std::process::id());
        struct OneFace(String);
        impl FontSource for OneFace {
            fn faces(&self) -> Vec<FaceInfo> {
                vec![FaceInfo {
                    family: self.0.clone(),
                    style: "Regular".into(),
                    weight: 400,
                    italic: false,
                    index: 0,
                    data: FaceData::Static(INTER_REGULAR),
                    origin: "test",
                }]
            }
        }
        assert_eq!(add_source(&OneFace(unique)), 1);
        assert!(generation() > before, "expected generation to bump after add_source");

        // The unchanged text produces a fresh Arc<Layout> instead of reusing the pre-registration entry.
        let second = crate::layout("नमस्ते दुनिया", &style, &para);
        assert!(!Arc::ptr_eq(&first, &second), "expected layout cache miss after font registration");
    }
}
