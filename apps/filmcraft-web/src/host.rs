//! Host modes: a page that runs FilmCraft (as an `<iframe>`, or in its own document) opens
//! projects in it and stores what it saves instead of the browser downloading. The two transports
//! and every message except `filmcraft:media-needed` (FilmCraft's own extension) are
//! `craft-web-host`'s (storytold/craft-libs), the same contract as the other Craft apps' bridges,
//! with the `filmcraft:` prefix. This module is FilmCraft's part of it.
//!
//! - `?host=parent` (an `<iframe>`, such as a Nextcloud app) talks to the same-origin parent over
//!   `postMessage`; `data-host="page"` on the canvas (the page's own document) uses DOM
//!   `CustomEvent`s on the canvas instead. `?host=parent` wins when both are present. With no
//!   parent, or a parent on another origin, there is no bridge: the normal app with downloads.
//! - `filmcraft:ready` once the app is running and listening; send a file now. FilmCraft reads
//!   bytes, so it says `file: false` and a host sends `bytes`.
//! - `filmcraft:open` (from the host): `{ name, bytes }`. A `.fcproj` opens like a project picked
//!   with File › Open or dropped on the page; any other file imports like a dropped one. Over
//!   [`MAX_OPEN_BYTES`] (512 MiB), or a project over [`PROJECT_OPEN_MAX`] (256 MiB, the whole-file
//!   read), refused before any byte is copied; anything malformed is a message in the app's
//!   status bar, never a crash.
//! - `filmcraft:media-needed` asks the host for missing originals after it opens a project.
//!   Each request names the project and lists file basenames with their project item ids.
//! - `filmcraft:save` (to the host): `{ name, saveAs, bytes }` for every file FilmCraft would
//!   otherwise download — see the `saveAs` rule below.
//! - `filmcraft:dirty` whenever unsaved changes appear or go away (the session's own
//!   unsaved-changes state), `filmcraft:failed` when the app couldn't start.
//!
//! ## The `saveAs` rule
//!
//! Every file the app writes for the user — saved projects, video/frame/audio exports,
//! captions, interchange documents (AAF, OMF, EDL, markers), extracted audio, the schema
//! backup kept beside an upgraded project — is queued from the write hook
//! ([`Saves::install`]) and handed to the file service at the next frame ([`Saves::flush`]), when the
//! frame's commands have settled and the session's state is final, but before a file the host sent
//! opens in that frame. Nothing reaches the
//! browser's download in host mode. `saveAs` says whether the file becomes the document's file
//! — the project the next Save writes ([`is_save_as`], pure and unit-tested):
//!
//! - A write the session adopts as its project path (Save As; also the first Save of an
//!   untitled project, which the UI runs as Save As under a picked name) that the host does
//!   not already have as the document: `true`. From then on, Saves of that document carry its
//!   name with `false`.
//! - A Save of the document under its own name — including one the host opened, and a Save As
//!   back to the file the host already has as the document: `false`.
//! - Everything else — Save a Copy, exports, captions, interchange, extracted audio, the
//!   schema backup: `false`. They are copies; the document's file stays the same.
//!
//! "The document the host has" is what the host can know: the project it opened over this
//! bridge, and every file it received with `saveAs: true`. A project opened inside the app
//! (File › Open) is new to the host, so its first Save goes out with `true`.
//!
//! In host mode the host sends the document to edit, so no demo project opens and nothing from
//! an earlier visit is recovered (no OPFS snapshot, no restored media), saves are handed to the
//! host rather than downloaded, and the host guards leaving the page while changes are
//! unsaved. FilmCraft has no user names that work could be signed with, so there is no
//! `?author=`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use craft::web_host::web::{FileData, Host, Message};
use filmcraft_engine::Session;

use crate::hostmode::is_save_as;

/// The app id in the host messages (`filmcraft:ready`).
const APP: &str = "filmcraft";

/// The file name used when an open request carries no usable one: an untitled project — what
/// a host that never names a file still opens (FilmCraft's document is its project file).
const DEFAULT_OPEN_NAME: &str = "Untitled.fcproj";

/// The extension that makes a host's file open like File › Open; anything else imports like a
/// file dropped on the page.
const PROJECT_EXT: &str = ".fcproj";

/// Is this host file a project (open like File › Open) rather than media to import (like a
/// drop)? The app's own drop rule: the name's extension, case-insensitive.
pub fn is_project(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(PROJECT_EXT)
}

/// The largest `filmcraft:open` payload, refused before any byte is copied. FilmCraft has no
/// single open limit (media is read through a chunked cache, projects whole at 256 MiB), so
/// the bridge takes the family's sane default.
const MAX_OPEN_BYTES: u64 = 512 << 20;

/// Whether a payload may be copied: the check runs before any byte is copied.
fn open_size_ok(len: u64) -> bool {
    len <= MAX_OPEN_BYTES
}

/// The largest project read whole, the same bound as `fs::WHOLE_FILE_MAX`. A larger `.fcproj`
/// is refused before its bytes are copied; media up to [`MAX_OPEN_BYTES`] stays a `Blob`.
const PROJECT_OPEN_MAX: u64 = 256 << 20;

/// Whether a project may be copied into the file table and read whole.
fn project_open_ok(len: u64) -> bool {
    len <= PROJECT_OPEN_MAX
}

/// The host bridge in host mode. Cloned into the write hook and the open listener; the state
/// they share is behind `Rc`.
#[derive(Clone)]
pub struct Bridge {
    host: Rc<Host>,
    canvas: web_sys::HtmlCanvasElement,
    saves: Saves,
}

/// A host save whose hand-over failed, kept with its bytes so the next flush can resume it.
#[derive(Clone)]
struct PendingSave {
    path: String,
    bytes: Arc<[u8]>,
    /// When the file was written, in this page's write order: a host open holds only the saves
    /// written before its bytes arrived.
    seq: u64,
}

/// Most bytes of failed hand-overs kept for retry in this page. Past it, the save is logged and
/// dropped so one huge refused export cannot hold memory or block later writes.
const MAX_PENDING_BYTES: usize = 512 << 20;

/// Caption sidecar extensions written next to an export.
const CAPTION_EXTS: [&str; 7] = ["srt", "vtt", "scc", "mcc", "stl", "ttml", "dfxp"];

/// Whether a failed save counts as an export whose caption sidecar waits for it: project files
/// are not media, so a rejected project save must not hold a standalone caption output back.
fn is_media_dependency(path: &str) -> bool {
    !is_project(path) && !file_ext(path).is_some_and(|e| CAPTION_EXTS.contains(&e.as_str()))
}

fn file_ext(path: &str) -> Option<String> {
    std::path::Path::new(path).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
}

/// Drop retained retries for `path` once a newer write to that path was delivered, releasing
/// their share of the pending byte budget.
fn retire_older_saves(retained: &mut VecDeque<PendingSave>, path: &str, pending_bytes: &mut usize) {
    let mut removed = 0usize;
    let name = base_name(path);
    retained.retain(|older| {
        if base_name(&older.path) == name {
            removed = removed.saturating_add(older.bytes.len());
            false
        } else {
            true
        }
    });
    *pending_bytes = pending_bytes.saturating_sub(removed);
}

/// The last component of `path`, the name the host receives for it: two saves with the same
/// name are the same file to the host, whatever folder they were written in.
fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Whether `path` is a caption sidecar next to `media`: the same folder and stem with a caption
/// extension. Such a sidecar stays behind its media while the media waits for retry.
fn is_caption_sidecar_of(path: &str, media: &str) -> bool {
    if !file_ext(path).is_some_and(|e| CAPTION_EXTS.contains(&e.as_str())) {
        return false;
    }
    let (sidecar, media) = (std::path::Path::new(path), std::path::Path::new(media));
    sidecar.parent() == media.parent() && sidecar.file_stem() == media.file_stem()
}

/// Writes waiting for the file service and the document known to the hosting page.
#[derive(Clone, Default)]
pub struct Saves {
    /// Files written since the last frame: their paths (the bytes stay in the file table,
    /// [`crate::fs::mem_bytes`], so a large export is never copied a second time).
    written: Rc<RefCell<Vec<(String, u64)>>>,
    /// Deliveries whose hand-over failed, retried before newer writes; a caption sidecar
    /// waits behind its own media while unrelated saves proceed.
    pending: Rc<RefCell<VecDeque<PendingSave>>>,
    /// The document file the host knows: the project it opened here, and every file it was
    /// sent with `saveAs: true`.
    host_document: Rc<RefCell<Option<String>>>,
    /// The host's project opens still running, each with the write order its bytes arrived at:
    /// a failed save of that file written before it is not handed over while the open runs. Once
    /// an open of it succeeds, every save of that file written before the project was installed
    /// is dropped, including one the outgoing project wrote while the open was running.
    opens: Rc<RefCell<Vec<HostOpen>>>,
    /// The id the next host open gets.
    next_open: Rc<std::cell::Cell<u64>>,
    /// The next write's place in the write order ([`PendingSave::seq`]).
    next_seq: Rc<std::cell::Cell<u64>>,
}

/// A host open of the project named `name` (the name the host knows it by), whose bytes arrived
/// when the next write was to get place `before` in the write order.
struct HostOpen {
    id: u64,
    name: String,
    before: u64,
}

impl HostOpen {
    /// Whether `save` is a save of this file written before the host's bytes arrived.
    fn covers(&self, save: &PendingSave) -> bool {
        base_name(&save.path) == self.name && save.seq < self.before
    }
}

impl Bridge {
    /// The bridge for this page, or `None` when FilmCraft isn't hosted: no `?host=parent` and no
    /// `data-host="page"` on the canvas, an unframed `?host=parent` page (it stays the normal app
    /// with downloads), or a parent on another origin.
    pub fn connect(canvas: &web_sys::HtmlCanvasElement) -> Option<Self> {
        Some(Self { host: Rc::new(Host::connect(APP, canvas)?), canvas: canvas.clone(), saves: Saves::default() })
    }

    /// Hear the host's files.
    pub fn install(&self) {
        self.listen();
    }

    /// Report changes in the session's dirty state to the host.
    pub fn sync(&self, session: &Session) {
        self.host.post_dirty(session.is_dirty());
    }

    pub fn post_ready(&self) {
        let _ = self.host.post_ready(env!("CARGO_PKG_VERSION"), false);
    }

    /// The app couldn't start (no WebGPU or WebGL2, for example): let the host say so.
    pub fn post_failed(&self, error: &str) {
        let _ = self.host.post_failed(error, None);
    }

    /// The host's project opened: the host has this file as the document, so a Save of it goes
    /// out under its own name (`saveAs: false`).
    fn opened_document(&self, path: &str) {
        *self.saves.host_document.borrow_mut() = Some(path.to_string());
    }

    /// FilmCraft-specific extension to the connected host. Use the same transport
    /// and canvas as the shared bridge, with no cross-origin fallback.
    fn request_media(&self, name: &str, session: &Session) -> Result<(), String> {
        use craft::web_host::Mode;
        use filmcraft_engine::project::MediaRef;
        use serde_json::json;

        let missing = session.offline.missing.iter().filter_map(|&id| {
            let media = session.project.item(id)?.as_media()?;
            let MediaRef::File { path } = &media.media else { return None };
            Some((id.0, path.as_str(), media.offline))
        });
        let (files, incomplete) = crate::hostmode::media_request(missing);
        if files.is_empty() && !incomplete {
            return Ok(());
        }
        // Project ids can exceed the exact integer range of a JS Number.
        let files: Vec<_> = files.into_iter().map(|(id, name)| json!({"item": id.to_string(), "name": name})).collect();
        let mut payload = json!({"name": name, "files": files, "incomplete": incomplete});
        let kind = "filmcraft:media-needed";
        let error = |e| crate::fs::js_failure("sending a media request", &e);
        match self.host.mode() {
            Mode::Parent => {
                let window = web_sys::window().ok_or("no window")?;
                let parent = window.parent().map_err(error)?.ok_or("no parent window")?;
                payload["type"] = json!(kind);
                let message = js_sys::JSON::parse(&payload.to_string()).map_err(error)?;
                parent.post_message(&message, &window.location().origin().map_err(error)?).map_err(error)
            }
            Mode::Page => {
                let init = web_sys::CustomEventInit::new();
                init.set_detail(&js_sys::JSON::parse(&payload.to_string()).map_err(error)?);
                let event = web_sys::CustomEvent::new_with_event_init_dict(kind, &init).map_err(error)?;
                self.canvas.dispatch_event(&event).map(|_| ()).map_err(error)
            }
        }
    }

    /// The save queue shared with the web app.
    pub fn saves(&self) -> Saves {
        self.saves.clone()
    }

    /// Hear `filmcraft:open` and open or import the file like one the user picked or dropped.
    fn listen(&self) {
        let bridge = self.clone();
        self.host.listen(move |message| {
            if let Message::Open { name, data } = message {
                deliver_open(&bridge, name.as_deref(), &data);
            }
        });
    }
}

impl Saves {
    /// The host sent newer bytes for `path`: until the open ends, a failed save of that file
    /// written before now is not handed over, so its older bytes can't land on the newer project.
    /// Returns the open's id for [`Self::settled_host_open`].
    fn superseded_by_host(&self, path: &str) -> u64 {
        let id = self.next_open.get();
        self.next_open.set(id.wrapping_add(1));
        let before = self.next_seq.get();
        self.opens.borrow_mut().push(HostOpen { id, name: base_name(path).to_string(), before });
        id
    }

    /// Host open `id` ended; called in the UI action that installed (or refused) the project.
    /// Opened, every save of that file written before now belongs to an older project: the ones
    /// before the bytes arrived and the ones the outgoing project wrote while the open ran (its
    /// project is replaced only now). They are dropped, retried or not yet handed over, instead
    /// of landing on the project now open. Refused, they stay queued for retry, unless another
    /// open of the same file covers them. Saves written after now are never touched.
    fn settled_host_open(&self, id: u64, opened: bool) {
        let open = {
            let mut opens = self.opens.borrow_mut();
            let Some(at) = opens.iter().position(|o| o.id == id) else { return };
            opens.remove(at)
        };
        if opened {
            let installed = HostOpen { before: self.next_seq.get(), ..open };
            self.pending.borrow_mut().retain(|save| !installed.covers(save));
            self.written.borrow_mut().retain(|(path, seq)| !(base_name(path) == installed.name && *seq < installed.before));
        }
    }

    /// Queue writes for delivery after the session has finished its commands.
    pub fn install(&self) {
        let saves = self.clone();
        crate::fs::set_on_write(move |path, _| saves.wrote(path));
    }

    /// A file the app wrote (saved project, export, …): queued for [`Saves::flush`], and a
    /// repaint in case the write happened outside a frame.
    fn wrote(&self, path: &str) {
        // the write's place in the write order is taken now, not at the next flush: a host open
        // arriving in between must cover it
        let seq = self.next_seq.get();
        self.next_seq.set(seq.wrapping_add(1));
        self.written.borrow_mut().push((path.to_string(), seq));
        crate::repaint();
    }

    /// Hand this frame's written files to the file service. The `saveAs` decision needs the session's
    /// state *after* the frame's commands (a Save As adopts its path only once the write has
    /// happened), so it is made here, not in the write hook, one file at a time against the
    /// host's document as the earlier hand-overs left it.
    pub fn flush(&self, ctx: &egui::Context, session: &Session) {
        let Some(host) = craft::host::Host::try_of_ctx(ctx) else { return };
        let written = std::mem::take(&mut *self.written.borrow_mut());
        let mut queue = std::mem::take(&mut *self.pending.borrow_mut());
        if written.is_empty() && queue.is_empty() {
            return;
        }
        for (path, seq) in written {
            let Some(bytes) = crate::fs::mem_bytes(&path) else {
                log::warn!("host save {path}: the written bytes are gone");
                continue;
            };
            queue.push_back(PendingSave { path, bytes, seq });
        }
        let current = session.path.clone();
        let mut retained: VecDeque<PendingSave> = VecDeque::new();
        let mut failed_media: Vec<String> = Vec::new();
        let mut dropped_media: Vec<String> = Vec::new();
        let mut pending_bytes = 0usize;
        while let Some(save) = queue.pop_front() {
            let path = save.path.clone();
            let bytes = save.bytes.clone();
            let name = craft::web_host::file_name(std::path::Path::new(&path).file_name().and_then(|n| n.to_str()), "document");
            // The host's newer bytes for this file are being opened (also by a listener during
            // this flush): a save written before they arrived waits, neither sent nor dropped.
            if self.opens.borrow().iter().any(|open| open.covers(&save)) {
                pending_bytes = pending_bytes.saturating_add(bytes.len());
                retained.push_back(save);
                continue;
            }
            if dropped_media.iter().any(|media| is_caption_sidecar_of(&path, media)) {
                log::error!("couldn't hand {name} to the host: its media was not kept for retry");
                continue;
            }
            if failed_media.iter().any(|media| is_caption_sidecar_of(&path, media)) {
                if pending_bytes.saturating_add(bytes.len()) <= MAX_PENDING_BYTES {
                    pending_bytes += bytes.len();
                    retained.push_back(save);
                } else {
                    log::error!("host save {name}: not retried, pending save buffer is full");
                }
                continue;
            }
            // Each save is classified against the host's document as it is now, after the
            // previous hand-overs (a failed one changed nothing), and the borrow is dropped before
            // sending: in page mode a host listener reacts to a save synchronously, and may open
            // a file right back.
            let before = self.host_document.borrow().clone();
            let save_as = is_save_as(&path, before.as_deref(), current.as_deref());
            let intent = if save_as { craft::host::WriteIntent::SaveAs } else { craft::host::WriteIntent::Save };
            let delivered = match host.files().write(std::path::Path::new(&path), &bytes, intent) {
                // The host has this file as the document now, unless it opened another one while
                // handling the save; a failed hand-over changes nothing, so a retry is still a Save As.
                Ok(true) if save_as => {
                    let mut document = self.host_document.borrow_mut();
                    if *document == before {
                        *document = Some(path.clone());
                    }
                    true
                }
                Ok(true) => true,
                // `Ok(false)` is a completed browser download, not a refusal: the file was
                // delivered, so it leaves the queue and the host document stays as it was.
                Ok(false) => {
                    log::info!("host handed {name} to a browser download");
                    true
                }
                Err(e) => {
                    log::error!("couldn't hand {name} to the host: {e}");
                    if pending_bytes.saturating_add(bytes.len()) <= MAX_PENDING_BYTES {
                        pending_bytes += bytes.len();
                        retained.push_back(save);
                        if is_media_dependency(&path) {
                            failed_media.push(path.clone());
                        }
                    } else {
                        log::error!("host save {name}: not retried, pending save buffer is full");
                        if is_media_dependency(&path) {
                            dropped_media.push(path.clone());
                        }
                    }
                    false
                }
            };
            if delivered {
                failed_media.retain(|media| media != &path);
                dropped_media.retain(|media| media != &path);
                retire_older_saves(&mut retained, &path, &mut pending_bytes);
            }
        }
        self.pending.borrow_mut().extend(retained);
    }
}

/// Handle a `filmcraft:open` payload: checked, then opened or imported like a file the user
/// picked or dropped. `name` is `None` when the host sent none it could clean; the file then takes the default name.
fn deliver_open(bridge: &Bridge, name: Option<&str>, data: &FileData) {
    let FileData::Bytes(array) = data else {
        return rejected_open("FilmCraft reads bytes, not a File".to_string());
    };
    // The data's own length, as a number: a 4 GiB view must not wrap to 0 and pass the check.
    let len = data.size() as u64;
    if !open_size_ok(len) {
        return rejected_open(format!("{len} bytes is over the {} MiB host open limit", MAX_OPEN_BYTES >> 20));
    }
    let name = craft::web_host::file_name(name, DEFAULT_OPEN_NAME);
    if is_project(&name) {
        // A project is read whole, and that read stops at 256 MiB. Refuse a larger one before
        // copying it into the file table, where the open would then fail.
        if !project_open_ok(len) {
            return rejected_open(format!("{len} bytes is over the {} MiB limit for reading a project whole", PROJECT_OPEN_MAX >> 20));
        }
        let bytes = array.to_vec();
        let path = format!("/projects/{name}");
        let saves = bridge.saves();
        let open = saves.superseded_by_host(&path);
        let opened = bridge.clone();
        // Read the missing list in the same action as the open. Another project
        // (possibly a local one) may already be queued for the next action.
        crate::post(move |w, _| {
            let result = crate::import::open_project_bytes(&mut w.app.session, &path, bytes);
            // Settled in the action that installs the project, so a Save the outgoing project
            // writes before then is never retried over it.
            saves.settled_host_open(open, result.is_ok());
            if let Err(e) = result {
                return w.app.status(e);
            }
            opened.opened_document(&path);
            if let Err(e) = opened.request_media(&name, &w.app.session) {
                w.app.status(format!("Project opened, but couldn't request its missing media: {e}"));
            }
        });
    } else {
        // Media registers like a dropped file: a `Blob` over the bytes, never copied whole.
        let Some(blob) = blob_from_bytes(array) else { return rejected_open("couldn't wrap the bytes in a Blob".to_string()) };
        wasm_bindgen_futures::spawn_local(async move { crate::import::import_blob(name, blob).await });
    }
}

/// An open request the app can't act on: said in the app's status bar, never a panic. Takes
/// the reason owned: it reaches the status bar a frame later.
fn rejected_open(why: String) {
    crate::post(move |w, _| w.app.status(format!("the host's file was not opened: {why}")));
}

/// The payload as a `Blob` (media registers like a dropped file): a view over the bytes, no
/// copy on the wasm side — the `Blob` constructor copies into its own store.
fn blob_from_bytes(view: &js_sys::Uint8Array) -> Option<web_sys::Blob> {
    let parts = js_sys::Array::new();
    parts.push(view);
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type("application/octet-stream");
    web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &opts).ok()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;

    use super::{HostOpen, PendingSave, Saves, is_caption_sidecar_of, is_media_dependency, retire_older_saves};

    #[test]
    fn a_delivered_save_retires_older_retries_for_its_path() {
        let mut retained = VecDeque::from([
            PendingSave { path: "/projects/reel.fcproj".to_string(), bytes: Arc::from(&[1u8, 2u8, 3u8][..]), seq: 0 },
            PendingSave { path: "/exports/reel.mov".to_string(), bytes: Arc::from(&[4u8][..]), seq: 1 },
        ]);
        let mut pending_bytes = retained.iter().map(|save| save.bytes.len()).sum();
        retire_older_saves(&mut retained, "/projects/reel.fcproj", &mut pending_bytes);
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].path, "/exports/reel.mov");
        assert_eq!(pending_bytes, 1);
    }

    #[test]
    fn a_delivered_save_retires_older_retries_with_the_name_the_host_receives() {
        let mut retained = VecDeque::from([
            PendingSave { path: "/exports/a/reel.mov".to_string(), bytes: Arc::from(&[1u8, 2u8][..]), seq: 0 },
            PendingSave { path: "/exports/a/reel.srt".to_string(), bytes: Arc::from(&[3u8][..]), seq: 1 },
        ]);
        let mut pending_bytes = retained.iter().map(|save| save.bytes.len()).sum();
        retire_older_saves(&mut retained, "/exports/b/reel.mov", &mut pending_bytes);
        assert_eq!(retained.len(), 1, "the host stores both as reel.mov, so the older one is stale");
        assert_eq!(retained[0].path, "/exports/a/reel.srt");
        assert_eq!(pending_bytes, 1);
    }

    #[test]
    fn a_host_open_covers_only_saves_of_its_file_written_before_its_bytes() {
        let open = HostOpen { id: 0, name: "reel.fcproj".to_string(), before: 5 };
        let save = |path: &str, seq| PendingSave { path: path.to_string(), bytes: Arc::from(&[1u8][..]), seq };
        assert!(open.covers(&save("/projects/reel.fcproj", 4)));
        assert!(open.covers(&save("/projects/old/reel.fcproj", 0)), "the host knows the file by its name");
        assert!(!open.covers(&save("/projects/reel.fcproj", 5)), "a save written after the bytes arrived");
        assert!(!open.covers(&save("/projects/other.fcproj", 1)));
    }

    #[test]
    fn an_opened_host_project_drops_saves_the_outgoing_project_wrote_while_it_opened() {
        let saves = Saves::default();
        let save = |path: &str, seq| PendingSave { path: path.to_string(), bytes: Arc::from(&[1u8][..]), seq };
        let open = saves.superseded_by_host("/projects/reel.fcproj");
        // While the open runs, the outgoing project saves under the same name: one hand-over is
        // refused and retained, one is still waiting for the next flush.
        saves.next_seq.set(3);
        saves.pending.borrow_mut().extend([save("/projects/reel.fcproj", 0), save("/projects/reel.fcproj", 1), save("/exports/reel.mov", 2)]);
        saves.written.borrow_mut().push(("/projects/reel.fcproj".to_string(), 2));
        saves.settled_host_open(open, true);
        let pending: Vec<_> = saves.pending.borrow().iter().map(|s| s.path.clone()).collect();
        assert_eq!(pending, ["/exports/reel.mov"], "no save of the replaced project is retried over the new one");
        assert!(saves.written.borrow().is_empty());
        // A save after the project was installed is the new project's own.
        saves.wrote("/projects/reel.fcproj");
        assert_eq!(saves.written.borrow().len(), 1);
    }

    #[test]
    fn a_refused_host_project_keeps_the_saves_queued() {
        let saves = Saves::default();
        let open = saves.superseded_by_host("/projects/reel.fcproj");
        saves.pending.borrow_mut().push_back(PendingSave { path: "/projects/reel.fcproj".to_string(), bytes: Arc::from(&[1u8][..]), seq: 0 });
        saves.settled_host_open(open, false);
        assert_eq!(saves.pending.borrow().len(), 1);
        assert!(saves.opens.borrow().is_empty());
    }

    #[test]
    fn a_project_save_is_not_a_media_dependency() {
        assert!(!is_media_dependency("/projects/reel.fcproj"));
        assert!(!is_media_dependency("/projects/reel.FCPROJ"));
        assert!(is_media_dependency("/exports/reel.mov"));
        assert!(!is_media_dependency("/exports/reel.srt"), "a caption sidecar is not a dependency itself");
    }

    #[test]
    fn a_caption_sidecar_is_matched_to_its_media() {
        assert!(is_caption_sidecar_of("/exports/reel.srt", "/exports/reel.mov"));
        assert!(is_caption_sidecar_of("/exports/reel.VTT", "/exports/reel.mp4"));
        assert!(!is_caption_sidecar_of("/exports/other.srt", "/exports/reel.mov"));
        assert!(!is_caption_sidecar_of("/exports/reel.srt", "/other/reel.mov"));
        assert!(!is_caption_sidecar_of("/projects/reel.fcproj", "/exports/reel.mov"));
    }
}
