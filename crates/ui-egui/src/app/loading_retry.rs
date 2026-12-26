//! Commands whose media was still being fetched (the web build): run again on a later frame.

use std::time::Duration;

use craft::ui::dialog::DialogId;
use filmcraft_project::{FileRecord, ItemId, MediaIdentity, MediaRef};
use serde_json::Value;
use web_time::Instant;

use crate::FilmcraftApp;

/// How long a command is tried again before its error is reported as it is.
pub const LOADING_RETRY_TIMEOUT: Duration = Duration::from_secs(30);

/// What to do with a command's final result.
type Then = Box<dyn FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send>;

/// The error answer a waiting request gets when a newer request for the same clip replaces it.
pub(crate) fn replaced_request_status() -> String {
    tl!("Not done: a newer request for the same clip replaced it").to_string()
}

/// The media state of a clip when a retry was queued.
#[derive(Clone)]
struct ItemMediaState {
    media: MediaRef,
    offline: bool,
    proxy: Option<MediaRef>,
    proxy_made_from: Option<FileRecord>,
    identity: Option<MediaIdentity>,
    last_read: Option<FileRecord>,
}

impl PartialEq for ItemMediaState {
    fn eq(&self, other: &Self) -> bool {
        let same_read = match (&self.last_read, &other.last_read) {
            (None, None) => true,
            (Some(a), Some(b)) => a.file == b.file && a.stamp == b.stamp,
            _ => false,
        };
        self.media == other.media
            && self.offline == other.offline
            && self.proxy == other.proxy
            && self.proxy_made_from == other.proxy_made_from
            && self.identity == other.identity
            && same_read
    }
}

/// A command whose media was still loading: run again on a later frame (data arriving repaints).
pub(crate) struct LoadingRetry {
    /// The request's own identifier, which owns its status independently of the status text.
    id: u64,
    command: String,
    params: Value,
    /// The media state of the items the command named when it was queued.
    media: Vec<(u64, Option<ItemMediaState>)>,
    /// Per named item: the media edit generation when the retry was queued, so a later attach or
    /// detach invalidates it even if the media fields return to their earlier values.
    media_edits: Vec<(u64, u64)>,
    /// Per named item: the item lifetime when the retry was queued, so an undo/reimport with the
    /// same id invalidates it even if the media fields match.
    item_lifetimes: Vec<(u64, u64)>,
    /// The Link Media dialog instance this retry belongs to, if any.
    dialog: Option<DialogId>,
    /// When the command stops being tried again.
    deadline: Instant,
    /// The `Session::document_epoch` the command was asked in, for a command that names items of that
    /// document: another project opened meanwhile drops it.
    document: Option<u64>,
    /// The status this command's wait put up, taken down when it is answered.
    status: Option<String>,
    /// The loading error of the last attempt, the answer once the time is up.
    last_error: Option<String>,
    then: Then,
}

/// The items a command names (`item`, `items`), for telling which queued requests a newer one replaces.
fn named_items(params: &Value) -> Vec<u64> {
    let one = params.get("item").and_then(Value::as_u64);
    let many = params.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64);
    one.into_iter().chain(many).collect()
}

impl FilmcraftApp {
    /// Runs `command`. When it fails because media it reads is still loading (the pending flag set
    /// by this run), it runs again on a later frame instead of reporting the error; `then` gets the
    /// final result. Other errors and successes reach `then` at once.
    pub fn execute_when_loaded(&mut self, command: &str, params: Value, then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static) {
        self.queue_loading(None, command, params, false, None, LOADING_RETRY_TIMEOUT, Box::new(then));
    }

    /// [`Self::execute_when_loaded`] for a command that names items of the open document: when another
    /// project is opened while it waits, it is not run, and `then` gets an error.
    pub fn execute_in_document_when_loaded(
        &mut self,
        command: &str,
        params: Value,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) {
        self.queue_loading(None, command, params, true, None, LOADING_RETRY_TIMEOUT, Box::new(then));
    }

    /// [`Self::execute_in_document_when_loaded`] bound to one Link Media dialog instance: the
    /// command runs and delivers its result only while that dialog stays open.
    pub fn execute_in_dialog_when_loaded(
        &mut self,
        ctx: &egui::Context,
        command: &str,
        params: Value,
        dialog: DialogId,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) {
        self.queue_loading(Some(ctx), command, params, true, Some(dialog), LOADING_RETRY_TIMEOUT, Box::new(then));
    }

    /// Cancel every queued retry bound to `dialog` before the dialog closes, giving each its
    /// final "dialog closed" answer so it cannot run during the close.
    pub(crate) fn cancel_dialog_retries(&mut self, dialog: DialogId) {
        let (cancelled, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.loading_retries).into_iter().partition(|r| r.dialog == Some(dialog));
        self.loading_retries = kept;
        for r in cancelled {
            self.answer_loading(r, Err(tl!("Not done: the dialog closed").to_string()));
        }
    }

    /// Cancel every queued retry for `command`; a newer request of that command supersedes them.
    pub(crate) fn cancel_loading_retries_for_command(&mut self, command: &str) {
        let (cancelled, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.loading_retries).into_iter().partition(|r| r.command == command);
        self.loading_retries = kept;
        for r in cancelled {
            self.answer_loading(r, Err(replaced_request_status()));
        }
    }

    /// Cancel every queued Link Media retry whose dialog is no longer open.
    pub(crate) fn cancel_closed_dialog_retries(&mut self, ctx: &egui::Context) {
        let (cancelled, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.loading_retries)
            .into_iter()
            .partition(|r| r.dialog.is_some_and(|dialog| !crate::panels::media_dialogs::link_dialog_open(ctx, dialog)));
        self.loading_retries = kept;
        for r in cancelled {
            self.answer_loading(r, Err(tl!("Not done: the dialog closed").to_string()));
        }
    }

    fn item_media_state(&self, id: u64) -> Option<ItemMediaState> {
        self.session.project.items.get(&ItemId(id)).and_then(|i| i.as_media()).map(|m| ItemMediaState {
            media: m.media.clone(),
            offline: m.offline,
            proxy: m.proxy.clone(),
            proxy_made_from: m.proxy_made_from.clone(),
            identity: m.identity,
            last_read: m.last_read.clone(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn queue_loading(
        &mut self,
        ctx: Option<&egui::Context>,
        command: &str,
        params: Value,
        in_document: bool,
        dialog: Option<DialogId>,
        timeout: Duration,
        then: Then,
    ) {
        let document = in_document.then_some(self.session.document_epoch);
        let media = if in_document { named_items(&params).into_iter().map(|id| (id, self.item_media_state(id))).collect() } else { Vec::new() };
        let media_edits =
            if in_document { named_items(&params).into_iter().map(|id| (id, self.session.media_edit_generation(ItemId(id)))).collect() } else { Vec::new() };
        let item_lifetimes =
            if in_document { named_items(&params).into_iter().map(|id| (id, self.session.item_lifetime(ItemId(id)))).collect() } else { Vec::new() };
        let id = self.next_loading_id;
        self.next_loading_id = self.next_loading_id.wrapping_add(1);
        let new_retry = LoadingRetry {
            id,
            command: command.to_owned(),
            params,
            deadline: Instant::now() + timeout,
            document,
            media,
            media_edits,
            item_lifetimes,
            dialog,
            status: None,
            last_error: None,
            then,
        };
        let mut replaced = Vec::new();
        if in_document && new_retry.document.is_some() {
            let items = named_items(&new_retry.params);
            if !items.is_empty() {
                // A newer request for the same items replaces an older one still waiting for its media, which then never runs.
                let (old, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.loading_retries)
                    .into_iter()
                    .partition(|r| r.document.is_some() && r.command == new_retry.command && named_items(&r.params).iter().any(|i| items.contains(i)));
                self.loading_retries = kept;
                replaced = old;
            }
        }
        // Register the replacement before callbacks run, so a callback that submits another request
        // for the same items sees and supersedes it.
        self.loading_retries.push(new_retry);
        for r in replaced {
            self.answer_loading(r, Err(replaced_request_status()));
        }
        if let Some(index) = self.loading_retries.iter().position(|r| r.id == id) {
            let retry = self.loading_retries.remove(index);
            self.run_loading_attempt(retry, ctx);
        }
    }

    /// Why a queued retry can no longer run, without running it.
    fn settled_loading_error(&self, retry: &LoadingRetry, ctx: Option<&egui::Context>) -> Option<String> {
        if retry.document.is_some_and(|epoch| epoch != self.session.document_epoch) {
            return Some(tl!("Nothing attached: another project opened meanwhile").to_string());
        }
        if let (Some(ctx), Some(dialog)) = (ctx, retry.dialog)
            && !crate::panels::media_dialogs::link_dialog_open(ctx, dialog)
        {
            return Some(tl!("Not done: the dialog closed").to_string());
        }
        if let (Some(ctx), Some(dialog)) = (ctx, retry.dialog)
            && let Some(item) = retry.params.get("item").and_then(Value::as_u64)
            && !crate::panels::media_dialogs::link_dialog_allows_item(ctx, dialog, item)
        {
            return Some(tl!("Not done: the clip was left offline").to_string());
        }
        if retry.media.iter().any(|(id, state)| self.item_media_state(*id).as_ref() != state.as_ref())
            || retry.media_edits.iter().any(|(id, edit)| self.session.media_edit_generation(ItemId(*id)) != *edit)
            || retry.item_lifetimes.iter().any(|(id, lifetime)| self.session.item_lifetime(ItemId(*id)) != *lifetime)
        {
            return Some(tl!("Not done: the clip's media changed while waiting").to_string());
        }
        // A retry whose time is up is answered with its last loading error before it runs: it changes nothing.
        if Instant::now() >= retry.deadline {
            return Some(retry.last_error.clone().unwrap_or_else(|| tl!("Not done: the media is still loading").to_string()));
        }
        None
    }

    fn run_loading_attempt(&mut self, mut retry: LoadingRetry, ctx: Option<&egui::Context>) {
        if let Some(error) = self.settled_loading_error(&retry, ctx) {
            self.answer_loading(retry, Err(error));
            return;
        }
        // The pending flag is shared by every read on this thread: this attempt's reads are told
        // apart from another operation's, whose state is put back as it was.
        let earlier = filmcraft_media::pending::save();
        let result = self.session.execute(&retry.command, retry.params.clone()).map_err(|e| e.to_string());
        let deferred = filmcraft_media::pending::take();
        filmcraft_media::pending::restore(earlier);
        if let (Some(ctx), Some(dialog)) = (ctx, retry.dialog)
            && !crate::panels::media_dialogs::link_dialog_open(ctx, dialog)
        {
            self.answer_loading(retry, Err(tl!("Not done: the dialog closed").to_string()));
            return;
        }
        match result {
            Err(e) if deferred && e.contains(filmcraft_engine::media_pool::STILL_LOADING) && Instant::now() < retry.deadline => {
                // The first deferral puts up the status. A later one never writes over a newer message,
                // but it reclaims an empty status once the previous owner has cleared it.
                if retry.status.is_none() || self.ui.status.is_empty() {
                    let name = retry
                        .params
                        .get("path")
                        .and_then(Value::as_str)
                        .and_then(|p| std::path::Path::new(p).file_name())
                        .map(|n| n.to_string_lossy().into_owned());
                    let status = match name {
                        Some(name) => tlf!("Loading {name}…", name),
                        None => tl!("Loading…").to_string(),
                    };
                    self.ui.status = status.clone();
                    self.status_owner = Some(retry.id);
                    retry.status = Some(status);
                }
                // While the wait still owns the status, the status bar's eight-second expiry starts again:
                // `status_text` stamps a message it has not seen.
                if self.status_owner == Some(retry.id) && retry.status.as_deref() == Some(self.ui.status.as_str()) {
                    self.status_seen.0.clear();
                }
                retry.last_error = Some(e);
                self.loading_retries.push(retry);
            }
            result => self.answer_loading(retry, result),
        }
    }

    /// Gives a command its final result, after taking down the status its wait put up.
    fn answer_loading(&mut self, retry: LoadingRetry, result: Result<Value, String>) {
        if self.status_owner == Some(retry.id) && retry.status.as_ref().is_some_and(|status| *status == self.ui.status) {
            self.ui.status.clear();
            self.status_owner = None;
        }
        (retry.then)(self, result);
    }

    /// Runs the queued retries once each (called every frame next to `poll_native_dialog`).
    #[cfg(test)]
    pub(crate) fn poll_loading_retries(&mut self, ctx: &egui::Context) {
        self.poll_loading_retries_matching(ctx, None);
    }

    /// Runs the queued retries not bound to a dialog, in the logic pass. Dialog-bound retries are
    /// settled there when they expired or became invalid, without executing a relink; live ones
    /// still wait for the dialog show pass.
    pub(crate) fn poll_loading_retries_without_dialogs(&mut self, ctx: &egui::Context) {
        let retries = std::mem::take(&mut self.loading_retries);
        let mut kept = Vec::with_capacity(retries.len());
        for retry in retries {
            if retry.dialog.is_some()
                && let Some(error) = self.settled_loading_error(&retry, Some(ctx))
            {
                self.answer_loading(retry, Err(error));
            } else {
                kept.push(retry);
            }
        }
        self.loading_retries.extend(kept);
        self.poll_loading_retries_matching(ctx, Some(false));
    }

    /// Runs the retries bound to a Link Media dialog after the dialog show pass, so a Cancel clicked in
    /// the same frame closes the dialog before its retry can commit.
    pub(crate) fn poll_dialog_loading_retries(&mut self, ctx: &egui::Context) {
        self.poll_loading_retries_matching(ctx, Some(true));
    }

    fn poll_loading_retries_matching(&mut self, ctx: &egui::Context, dialog: Option<bool>) {
        if self.loading_retries.is_empty() {
            return;
        }
        let run_ids: Vec<u64> =
            self.loading_retries.iter().filter(|retry| dialog.is_none_or(|wanted| retry.dialog.is_some() == wanted)).map(|retry| retry.id).collect();
        for id in run_ids {
            let Some(index) = self.loading_retries.iter().position(|retry| retry.id == id) else { continue };
            let retry = self.loading_retries.remove(index);
            self.run_loading_attempt(retry, Some(ctx));
        }
        if !self.loading_retries.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// How many commands wait for their media to load.
    pub fn loading_retries_queued(&self) -> usize {
        self.loading_retries.len()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use filmcraft_engine::{FsServices, Services, Session};
    use filmcraft_media::{ByteReader, SharedReader};
    use serde_json::{Value, json};

    use crate::FilmcraftApp;

    /// The file system, whose first read of a `.wav` file is still loading (the browser fetching it).
    struct LoadingOnce(Arc<AtomicBool>);

    impl Services for LoadingOnce {
        fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
            FsServices.read_file(path)
        }
        fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
            FsServices.write_file(path, data)
        }
        fn reader(&self, path: &str) -> Option<std::io::Result<SharedReader>> {
            let opened = FsServices.reader(path)?;
            Some(opened.map(|r| Arc::new(Defer(r, self.0.clone())) as SharedReader))
        }
    }

    struct Defer(SharedReader, Arc<AtomicBool>);

    impl ByteReader for Defer {
        fn len(&self) -> u64 {
            self.0.len()
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if self.1.swap(false, Ordering::SeqCst) {
                return Err(filmcraft_media::pending::would_block());
            }
            self.0.read_at(offset, buf)
        }
        fn modified(&self) -> Option<std::time::SystemTime> {
            self.0.modified()
        }
    }

    /// A 16-bit mono WAV of `frames` silent samples.
    fn wav(frames: u32) -> Vec<u8> {
        let data = frames * 2;
        let mut b = b"RIFF".to_vec();
        b.extend((36 + data).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend([1, 0, 1, 0]);
        b.extend(48_000u32.to_le_bytes());
        b.extend(96_000u32.to_le_bytes());
        b.extend([2, 0, 16, 0]);
        b.extend(b"data");
        b.extend(data.to_le_bytes());
        b.extend(vec![0; data as usize]);
        b
    }

    #[test]
    fn execute_when_loaded_retries_a_deferred_command() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tone.wav");
        std::fs::write(&file, wav(4_800)).unwrap();
        let ctx = egui::Context::default();
        let mut app = FilmcraftApp::new(Session::new(Arc::new(LoadingOnce(Arc::new(AtomicBool::new(true))))), &ctx);
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let params = json!({"path": file.to_string_lossy()});
        let keep = |answers: &Arc<Mutex<Vec<Result<Value, String>>>>| {
            let answers = answers.clone();
            move |_: &mut FilmcraftApp, r| answers.lock().unwrap().push(r)
        };

        let _ = filmcraft_media::pending::take();
        app.execute_when_loaded("file.mediaPropertiesFile", params.clone(), keep(&answers));
        assert!(answers.lock().unwrap().is_empty(), "the answer waits for the bytes");
        assert_eq!(app.loading_retries_queued(), 1);
        assert!(!filmcraft_media::pending::is_set(), "the flag is the retry's, not left for another operation");

        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let answers_now = answers.lock().unwrap();
        let [Ok(info)] = &answers_now[..] else { panic!("one answer, the file's info: {answers_now:?}") };
        assert_eq!(info["name"], json!("tone.wav"));
        drop(answers_now);

        // a path that is no file is an answer at once, as is any other failure
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        app.execute_when_loaded("file.mediaPropertiesFile", json!({"path": dir.path().join("none.wav").to_string_lossy()}), keep(&answers));
        assert!(matches!(&answers.lock().unwrap()[..], [Err(_)]));
        assert_eq!(app.loading_retries_queued(), 0);
    }

    /// An app whose first read of `tone.wav` is still loading, `flag` set while it is, and that file.
    fn loading_app(dir: &std::path::Path) -> (FilmcraftApp, egui::Context, Arc<AtomicBool>, serde_json::Value) {
        let file = dir.join("tone.wav");
        std::fs::write(&file, wav(4_800)).unwrap();
        let ctx = egui::Context::default();
        let flag = Arc::new(AtomicBool::new(true));
        let app = FilmcraftApp::new(Session::new(Arc::new(LoadingOnce(flag.clone()))), &ctx);
        (app, ctx, flag, json!({"path": file.to_string_lossy()}))
    }

    fn keep(answers: &Arc<Mutex<Vec<Result<Value, String>>>>) -> impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static {
        let answers = answers.clone();
        move |_, r| answers.lock().unwrap().push(r)
    }

    /// A command that names items of the document is not run in another project opened while it waited:
    /// it is answered with an error and reads nothing.
    #[test]
    fn a_retry_queued_before_another_project_opened_does_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        app.execute_in_document_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(app.loading_retries_queued(), 1);
        assert!(app.ui.status.starts_with("Loading"), "{}", app.ui.status);

        flag.store(true, Ordering::SeqCst);
        app.session.document_epoch += 1;
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let answers = answers.lock().unwrap();
        let [Err(e)] = &answers[..] else { panic!("one error: {answers:?}") };
        assert!(e.contains("another project opened"), "{e}");
        assert!(flag.load(Ordering::SeqCst), "the command was not run: the file was not read");
        assert!(app.ui.status.is_empty(), "the wait's status is taken down: {}", app.ui.status);
    }

    /// The wait's status goes when the command is answered, and a command still loading at its deadline
    /// is answered with the error as it is.
    #[test]
    fn the_loading_status_is_taken_down_and_the_wait_ends_at_its_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        app.execute_when_loaded("file.mediaPropertiesFile", params.clone(), keep(&answers));
        assert_eq!(app.ui.status, "Loading tone.wav…");
        app.poll_loading_retries(&ctx);
        assert!(matches!(&answers.lock().unwrap()[..], [Ok(_)]));
        assert!(app.ui.status.is_empty(), "the answer takes the status down: {}", app.ui.status);

        // another message that came meanwhile stays
        flag.store(true, Ordering::SeqCst);
        app.execute_when_loaded("file.mediaPropertiesFile", params.clone(), keep(&answers));
        app.ui.status = "Saved".into();
        flag.store(true, Ordering::SeqCst);
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 1, "still waiting");
        assert_eq!(app.ui.status, "Saved", "a later deferral keeps the newer message");
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        assert_eq!(app.ui.status, "Saved");

        // never loaded: the error is the answer once the time is up, not after a count of frames
        flag.store(true, Ordering::SeqCst);
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        app.execute_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(app.loading_retries_queued(), 1);
        for _ in 0..3 {
            flag.store(true, Ordering::SeqCst);
            app.poll_loading_retries(&ctx);
            assert!(answers.lock().unwrap().is_empty() && app.loading_retries_queued() == 1, "still waiting before the deadline");
        }
        app.loading_retries[0].deadline = web_time::Instant::now();
        flag.store(true, Ordering::SeqCst);
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let answers = answers.lock().unwrap();
        let [Err(e)] = &answers[..] else { panic!("the error as it is: {answers:?}") };
        assert!(e.contains("still loading"), "{e}");
        assert!(app.ui.status.is_empty(), "{}", app.ui.status);
    }

    /// A retry whose time is up is answered with its last loading error before it runs, even when the bytes
    /// are there by now: an expired attach or relink changes nothing.
    #[test]
    fn an_expired_retry_is_answered_before_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, _flag, params) = loading_app(dir.path());
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        app.execute_in_document_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(app.loading_retries_queued(), 1);
        app.loading_retries[0].deadline = web_time::Instant::now();
        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let answers = answers.lock().unwrap();
        let [Err(e)] = &answers[..] else { panic!("the last loading error, not a run: {answers:?}") };
        assert!(e.contains("still loading"), "{e}");
        assert!(app.ui.status.is_empty(), "{}", app.ui.status);
    }

    /// The status bar clears a message eight seconds after it first showed it: a wait that owns the status
    /// starts that time again at each attempt, so "Loading..." stays while the read waits. Other messages go.
    #[test]
    fn the_loading_status_stays_up_past_eight_seconds_while_the_read_waits() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let shown = |app: &mut FilmcraftApp, ctx: &egui::Context, t: f64| {
            let mut text = String::new();
            let mut out = ctx.run_ui(egui::RawInput { time: Some(t), ..Default::default() }, |ui| text = app.status_text(ui));
            out.textures_delta.clear();
            text
        };
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        app.execute_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(shown(&mut app, &ctx, 0.0), "Loading tone.wav…");
        for t in [5.0, 10.0, 15.0, 20.0, 29.0] {
            flag.store(true, Ordering::SeqCst);
            app.poll_loading_retries(&ctx);
            assert_eq!(app.loading_retries_queued(), 1);
            assert_eq!(shown(&mut app, &ctx, t), "Loading tone.wav…", "at {t} s");
        }

        // another message keeps its eight seconds
        app.ui.status = "Saved".into();
        assert_eq!(shown(&mut app, &ctx, 30.0), "Saved");
        let _ = shown(&mut app, &ctx, 39.0);
        assert!(app.ui.status.is_empty(), "{}", app.ui.status);
    }

    /// A proxy attach still waiting for its header does not run after a newer attach to the same clip: the
    /// newer request replaces it, and the newer proxy stays.
    #[test]
    fn a_newer_attach_is_not_replaced_by_an_older_one_still_loading() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let (a, b) = (dir.path().join("a.wav"), dir.path().join("b.wav"));
        std::fs::write(&a, wav(4_800)).unwrap();
        std::fs::write(&b, wav(4_800)).unwrap();
        flag.store(false, Ordering::SeqCst);
        app.session.execute("file.import", json!({"paths": [params["path"]]})).unwrap();
        let item = app.session.project.items.iter().find(|(_, i)| i.as_media().is_some()).map(|(id, _)| id.0).expect("the imported clip");
        let (a_answers, b_answers): (Arc<Mutex<Vec<Result<Value, String>>>>, Arc<Mutex<Vec<Result<Value, String>>>>) = Default::default();
        let _ = filmcraft_media::pending::take();

        flag.store(true, Ordering::SeqCst);
        app.execute_in_document_when_loaded("media.attachProxies", json!({"item": item, "path": a.to_string_lossy()}), keep(&a_answers));
        assert_eq!(app.loading_retries_queued(), 1);
        app.execute_in_document_when_loaded("media.attachProxies", json!({"item": item, "path": b.to_string_lossy()}), keep(&b_answers));
        assert!(matches!(&b_answers.lock().unwrap()[..], [Ok(_)]), "the newer attach applies at once: {:?}", b_answers.lock().unwrap());

        app.poll_loading_retries(&ctx);
        assert_eq!(app.loading_retries_queued(), 0);
        let proxy = app.session.project.items.values().find_map(|i| i.as_media()).and_then(|m| m.proxy.clone());
        let Some(filmcraft_project::MediaRef::File { path }) = proxy else { panic!("a proxy stays attached: {proxy:?}") };
        assert!(path.ends_with("b.wav"), "the newer proxy stays: {path}");
        let a_answers = a_answers.lock().unwrap();
        let [Err(e)] = &a_answers[..] else { panic!("the older request is answered with an error: {a_answers:?}") };
        assert!(e.contains("newer request"), "{e}");
    }

    /// An earlier deferral on the thread is put back whole, the bytes available and the chunk requested too.
    #[test]
    fn a_retry_leaves_an_earlier_deferral_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, ctx, flag, params) = loading_app(dir.path());
        let answers: Arc<Mutex<Vec<Result<Value, String>>>> = Arc::default();
        let _ = filmcraft_media::pending::take();
        let _ = filmcraft_media::pending::would_block_with_request(5, 7);
        app.execute_when_loaded("file.mediaPropertiesFile", params, keep(&answers));
        assert_eq!(app.loading_retries_queued(), 1);
        assert!(!flag.load(Ordering::SeqCst), "the file's read deferred");
        app.poll_loading_retries(&ctx);
        assert!(filmcraft_media::pending::is_set());
        assert_eq!((filmcraft_media::pending::available_bytes(), filmcraft_media::pending::requested_chunk()), (Some(5), Some(7)));
        let _ = filmcraft_media::pending::take();
    }
}
