//! Optional document faces supplied by a web deployment. Listing the manifest must not
//! start a download. The host owns I/O and checks the digest before registering any bytes.
use craft_fonts_build::{ManifestEntry, parse_manifest};
use std::sync::OnceLock;

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{
    Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};

static MANIFEST_PENDING: AtomicBool = AtomicBool::new(false);

/// Called while opening the optional manifest, including when the host returns a 404.
pub fn manifest_pending(pending: bool) {
    MANIFEST_PENDING.store(pending, Ordering::Release);
}

/// The fonts needed by one render, independent of unrelated downloads in the same tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Ready,
    Fallback,
    Loading,
}

pub const FALLBACK_WARNING: &str = "A hosted font could not be loaded. This export uses a fallback font.";

thread_local! {
    static EXPORT: Cell<Option<Status>> = const { Cell::new(None) };
}

struct Capture(Option<Status>);
impl Drop for Capture {
    fn drop(&mut self) {
        EXPORT.with(|s| s.set(self.0));
    }
}

/// Observe face requests made by this export on the web renderer's thread.
/// The next step can redraw the batch before encoding any frames with missing fonts.
pub fn for_export<T>(draw: impl FnOnce() -> T) -> (T, Status) {
    if MANIFEST_PENDING.load(Ordering::Acquire) {
        return (draw(), Status::Loading);
    }
    if HOST.get().is_none() {
        return (draw(), Status::Ready);
    }
    let _capture = Capture(EXPORT.with(|s| s.replace(Some(Status::Ready))));
    let output = draw();
    (output, EXPORT.with(Cell::get).unwrap_or(Status::Ready))
}

fn note(status: Status) {
    EXPORT.with(|s| s.set(s.get().map(|prior| prior.max(status))));
}

/// A cached layout or raster remembers only the faces its own render used.
/// Font generation changes invalidate the entry when a download completes.
pub struct Cached<T> {
    value: T,
    status: Status,
}

impl<T: Clone> Cached<T> {
    pub fn build(draw: impl FnOnce() -> T) -> Self {
        // Do not retain a pending manifest as a dependency. If it is
        // absent there will be no generation change to invalidate it.
        let (value, status) = if HOST.get().is_some() { for_export(draw) } else { (draw(), Status::Ready) };
        Self { value, status }
    }

    /// Report missing faces to the enclosing export or parent cache, even
    /// when no font lookup was needed on this pass.
    pub fn get(&self) -> T {
        if self.status != Status::Ready {
            note(self.status);
        }
        self.value.clone()
    }
}

fn request(host: &'static Manifest, face: &'static Face) {
    if face.unavailable.load(Ordering::Acquire) {
        note(Status::Fallback);
        return;
    }
    let path = face.entry.file.as_str();
    let prior = {
        let mut files = host.files.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(status) = files.get(path) {
            Some(*status)
        } else {
            files.insert(path, Status::Loading);
            None
        }
    };
    note(prior.unwrap_or(Status::Loading));
    if prior.is_none() {
        (host.request)(path, face.digest);
    }
}

/// Complete one download. A collection can have valid faces alongside
/// manifest rows that do not match any face in that file.
pub fn finish(path: &str, names: &[super::FaceNames]) {
    let Some(host) = HOST.get() else { return };
    let mut files = host.files.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(state) = files.get_mut(path) {
        let mut loaded = false;
        for face in host.faces.iter().filter(|f| f.entry.file == path) {
            let found = names.iter().any(|n| matches_face(&face.entry, n));
            face.unavailable.store(!found, Ordering::Release);
            loaded |= found;
        }
        *state = if loaded { Status::Ready } else { Status::Fallback };
        super::GENERATION.fetch_add(1, Ordering::Release);
    }
}

pub const MAX_MANIFEST_BYTES: usize = 512 * 1024;
const MAX_FACES: usize = 512;

struct Face {
    unavailable: AtomicBool,
    entry: ManifestEntry,
    digest: [u8; 32],
}

struct Manifest {
    files: Mutex<HashMap<&'static str, Status>>,
    faces: Vec<Face>,
    families: Vec<String>,
    request: Box<dyn Fn(&'static str, [u8; 32]) + Send + Sync>,
}

static HOST: OnceLock<Manifest> = OnceLock::new();

fn digest(value: &str) -> Result<[u8; 32], String> {
    let mut bytes = [0; 32];
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected a 64-digit SHA-256".into());
    }
    for (byte, pair) in bytes.iter_mut().zip(value.as_bytes().as_chunks::<2>().0) {
        let pair = std::str::from_utf8(pair).map_err(|e| e.to_string())?;
        *byte = u8::from_str_radix(pair, 16).map_err(|e| e.to_string())?;
    }
    Ok(bytes)
}

fn parse(text: &str) -> Result<Vec<Face>, String> {
    if text.len() > MAX_MANIFEST_BYTES || text.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#')).count() > MAX_FACES {
        return Err("font manifest exceeds size or face limit".into());
    }
    let mut faces: Vec<Face> = Vec::new();
    for entry in parse_manifest(text).map_err(|e| e.to_string())? {
        // Keep requests under this deployment's fonts directory even after URL decoding.
        let file = &entry.file;
        if !file.starts_with("fonts/")
            || file.contains([':', '\\', '?', '#', '%'])
            || file.chars().any(char::is_control)
            || file.split('/').any(|part| matches!(part, "" | "." | ".."))
            || !file.rsplit_once('.').is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc"))
        {
            return Err("expected a relative font path under fonts/".into());
        }
        // Font registration and fallback identify a face by family and
        // style. A second subset with that name would silently disappear.
        if faces.iter().any(|f| f.entry.family.eq_ignore_ascii_case(&entry.family) && f.entry.style.eq_ignore_ascii_case(&entry.style)) {
            return Err(format!("duplicate font face: {} {}", entry.family, entry.style));
        }
        let digest = digest(&entry.sha256)?;
        if faces.iter().any(|f| f.entry.file == *file && f.digest != digest) {
            return Err("conflicting checksums for a font collection".into());
        }
        faces.push(Face { entry, digest, unavailable: AtomicBool::new(false) });
    }
    Ok(faces)
}

/// Install the optional manifest once, invalidating layouts produced while it was in flight.
pub fn install(text: &str, request: impl Fn(&'static str, [u8; 32]) + Send + Sync + 'static) -> Result<(), String> {
    let faces = parse(text)?;
    let mut families: Vec<_> = faces.iter().map(|f| f.entry.family.clone()).collect();
    families.sort();
    families.dedup();
    HOST.set(Manifest { faces, families, files: Mutex::default(), request: Box::new(request) }).map_err(|_| "font manifest already installed")?;
    super::GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
    Ok(())
}

/// Names the shared font pickers can offer before any face has loaded.
pub fn families() -> &'static [String] {
    HOST.get().map_or(&[], |m| m.families.as_slice())
}

/// Styles a title can request even before the picker can inspect the font file.
pub fn styles(family: &str) -> impl Iterator<Item = String> + '_ {
    entries().filter(move |f| f.family.eq_ignore_ascii_case(family)).map(|f| f.style.clone())
}

pub(super) fn entries() -> impl Iterator<Item = &'static ManifestEntry> {
    HOST.get().into_iter().flat_map(|m| m.faces.iter().map(|f| &f.entry))
}

/// Only add faces declared for this particular file and collection index.
pub fn listed(path: &str, face: &super::FaceNames) -> bool {
    entries().any(|f| f.file == path && matches_face(f, face))
}

fn matches_face(f: &ManifestEntry, face: &super::FaceNames) -> bool {
    f.index == face.index && f.family.eq_ignore_ascii_case(&face.family) && f.style.eq_ignore_ascii_case(&face.style)
}

pub(super) fn request_family(family: &str, style: &str) {
    let Some(host) = HOST.get() else { return };
    let (weight, italic) = super::style_wants(style);
    let best = host.faces.iter().filter(|face| face.entry.family.eq_ignore_ascii_case(family)).min_by_key(|face| {
        let (w, i) = super::style_wants(&face.entry.style);
        (!face.entry.style.eq_ignore_ascii_case(style), italic != i, weight.abs_diff(w))
    });
    if let Some(face) = best {
        request(host, face);
    }
}

fn supports(entry: &ManifestEntry, script: &str) -> bool {
    entry.has_script(script)
        || match script {
            "Hani" => entry.is_cjk(),
            "Hira" | "Kana" => entry.has_script("Jpan"),
            "Hang" => entry.has_script("Kore"),
            _ => false,
        }
}

pub(super) fn request_char(c: char, loaded: &[std::sync::Arc<super::Face>]) {
    let Some(host) = HOST.get() else { return };
    // Use the same Unicode script data as shaping, including Persian under Arab.
    let mut buffer = harfrust::UnicodeBuffer::new();
    buffer.add(c, 0);
    buffer.guess_segment_properties();
    let tag = buffer.script().tag().to_string();
    // A subset for the right script may lack this particular character.
    // If it has already been tried, move to the next matching face.
    let mut failed = false;
    let best = host
        .faces
        .iter()
        .filter(|f| supports(&f.entry, &tag))
        .filter(|f| {
            let unavailable = f.unavailable.load(Ordering::Acquire);
            failed |= unavailable;
            !unavailable
        })
        .filter(|f| !loaded.iter().any(|g| g.info.family.eq_ignore_ascii_case(&f.entry.family) && g.info.style.eq_ignore_ascii_case(&f.entry.style)))
        .min_by_key(|f| {
            let (weight, italic) = super::style_wants(&f.entry.style);
            (italic, weight.abs_diff(400))
        });
    if let Some(face) = best {
        request(host, face);
    } else if failed {
        note(Status::Fallback);
    }
}
