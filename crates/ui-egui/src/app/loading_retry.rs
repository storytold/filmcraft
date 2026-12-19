//! Commands whose media was still being fetched (the web build): run again on a later frame.

use std::time::Duration;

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
#[derive(Clone, PartialEq)]
struct ItemMediaState {
    media: MediaRef,
    offline: bool,
    proxy: Option<MediaRef>,
    proxy_made_from: Option<FileRecord>,
    identity: Option<MediaIdentity>,
    last_read: Option<FileRecord>,
}

/// A command whose media was still loading: run again on a later frame (data arriving repaints).
pub(crate) struct LoadingRetry {
    /// The request's own identifier, which owns its status independently of the status text.
    id: u64,
    command: String,
    params: Value,
    /// The media state of the items the command named when it was queued.
    media: Vec<(u64, Option<ItemMediaState>)>,
    /// When the command stops being tried again.
    deadline: Instant,
    /// The `Session::document_epoch` the command was asked in, for a command that names items of that
    /// document: another project opened meanwhile drops it.
    document: Option<u64>,
    /// The status this command's wait put up, taken down when it is answered.
    status: Option<String>,
    /// The loading error of the last attempt, the answer once the time is up.
    last_error: Option<String>,
    /// For a command whose `Ok` result can still be partial: the next request parameters, if
    /// another attempt is needed.
    next: Option<Box<dyn Fn(&Value) -> Option<Value> + Send>>,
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
        self.queue_loading(command, params, false, LOADING_RETRY_TIMEOUT, None, Box::new(then));
    }

    /// [`Self::execute_when_loaded`] for a command that names items of the open document: when another
    /// project is opened while it waits, it is not run, and `then` gets an error.
    pub fn execute_in_document_when_loaded(
        &mut self,
        command: &str,
        params: Value,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) {
        self.queue_loading(command, params, true, LOADING_RETRY_TIMEOUT, None, Box::new(then));
    }

    /// [`Self::execute_in_document_when_loaded`] for a command whose `Ok` result can still contain
    /// partial rows to retry: `next` gets the result and returns the next request's parameters,
    /// or `None` when the result is final.
    pub(crate) fn execute_partial_in_document_when_loaded(
        &mut self,
        command: &str,
        params: Value,
        next: impl Fn(&Value) -> Option<Value> + Send + 'static,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) {
        self.queue_loading(command, params, true, LOADING_RETRY_TIMEOUT, Some(Box::new(next)), Box::new(then));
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

    fn queue_loading(
        &mut self,
        command: &str,
        params: Value,
        in_document: bool,
        timeout: Duration,
        next: Option<Box<dyn Fn(&Value) -> Option<Value> + Send>>,
        then: Then,
    ) {
        let document = in_document.then_some(self.session.document_epoch);
        let media = if in_document { named_items(&params).into_iter().map(|id| (id, self.item_media_state(id))).collect() } else { Vec::new() };
        if in_document {
            let items = named_items(&params);
            if !items.is_empty() {
                // A newer request for the same items replaces an older one still waiting for its media, which then never runs.
                let (replaced, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.loading_retries)
                    .into_iter()
                    .partition(|r| r.document.is_some() && named_items(&r.params).iter().any(|i| items.contains(i)));
                self.loading_retries = kept;
                for r in replaced {
                    self.answer_loading(r, Err(replaced_request_status()));
                }
            }
        }
        let id = self.next_loading_id;
        self.next_loading_id = self.next_loading_id.wrapping_add(1);
        self.run_loading_attempt(LoadingRetry {
            id,
            command: command.to_owned(),
            params,
            deadline: Instant::now() + timeout,
            document,
            media,
            status: None,
            last_error: None,
            next,
            then,
        });
    }

    fn run_loading_attempt(&mut self, mut retry: LoadingRetry) {
        if retry.document.is_some_and(|epoch| epoch != self.session.document_epoch) {
            self.answer_loading(retry, Err(tl!("Nothing attached: another project opened meanwhile").to_string()));
            return;
        }
        if retry.media.iter().any(|(id, state)| self.item_media_state(*id).as_ref() != state.as_ref()) {
            self.answer_loading(retry, Err(tl!("Not done: the clip's media changed while waiting").to_string()));
            return;
        }
        // A retry whose time is up is answered with its last loading error before it runs: it changes nothing.
        if Instant::now() >= retry.deadline
            && let Some(error) = retry.last_error.take()
        {
            self.answer_loading(retry, Err(error));
            return;
        }
        // The pending flag is shared by every read on this thread: this attempt's reads are told
        // apart from another operation's, whose state is put back as it was.
        let earlier = filmcraft_media::pending::save();
        let result = self.session.execute(&retry.command, retry.params.clone()).map_err(|e| e.to_string());
        let deferred = filmcraft_media::pending::take();
        filmcraft_media::pending::restore(earlier);
        match result {
            Err(e) if deferred && e.contains(filmcraft_engine::media_pool::STILL_LOADING) && Instant::now() < retry.deadline => {
                // The first deferral puts up the status. A later one never writes over a newer message,
                // but it reclaims an empty status once the previous owner has cleared it.
                if retry.status.is_none() || (self.status_owner.is_none() && self.ui.status.is_empty()) {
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
            Ok(v) => {
                let next_params = retry.next.as_ref().and_then(|next| next(&v));
                if let Some(next_params) = next_params {
                    retry.params = next_params;
                    retry.last_error = None;
                    self.loading_retries.push(retry);
                } else {
                    self.answer_loading(retry, Ok(v));
                }
            }
            result => self.answer_loading(retry, result),
        }
    }

    /// Gives a command its final result, after taking down the status its wait put up.
    fn answer_loading(&mut self, retry: LoadingRetry, result: Result<Value, String>) {
        if self.status_owner == Some(retry.id) {
            if retry.status.as_ref().is_some_and(|status| *status == self.ui.status) {
                self.ui.status.clear();
            }
            self.status_owner = None;
        }
        (retry.then)(self, result);
    }

    /// Runs the queued retries once each (called every frame next to `poll_native_dialog`).
    pub(crate) fn poll_loading_retries(&mut self, ctx: &egui::Context) {
        if self.loading_retries.is_empty() {
            return;
        }
        for retry in std::mem::take(&mut self.loading_retries) {
            self.run_loading_attempt(retry);
        }
        if !self.loading_retries.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// How many commands wait for their media to load.
    pub fn loading_retries_queued(&self) -> usize {
        self.loading_retries.len()
    }

    /// Imports from the Media Browser, retrying deferred interchange imports on later frames.
    /// Completed paths in a multi-path request are kept; only paths whose error says their media
    /// is still loading are tried again.
    pub(crate) fn import_media_browser(&mut self, mut params: Value) -> Result<Value, String> {
        // Capture a selection-backed request once: retries must import the same selection.
        if params.get("paths").is_none() && params.get("path").is_none() {
            params["paths"] = serde_json::json!(self.session.browser.selection);
        }
        let earlier = filmcraft_media::pending::save();
        let result = self.session.execute("mediaBrowser.import", params.clone()).map_err(|e| e.to_string());
        let deferred = filmcraft_media::pending::take();
        filmcraft_media::pending::restore(earlier);
        match result {
            Err(e) if deferred && e.contains(filmcraft_engine::media_pool::STILL_LOADING) => {
                let deadline = Instant::now() + LOADING_RETRY_TIMEOUT;
                self.retry_media_browser_paths(params, deadline);
                Ok(Value::Null)
            }
            Ok(v) => {
                let deadline = Instant::now() + LOADING_RETRY_TIMEOUT;
                for next in deferred_media_browser_paths(&params, &v).unwrap_or_default() {
                    self.retry_media_browser_paths(next, deadline);
                }
                Ok(v)
            }
            other => other,
        }
    }

    fn retry_media_browser_paths(&mut self, params: Value, deadline: Instant) {
        self.execute_in_document_when_loaded("mediaBrowser.import", params.clone(), move |app, result| match result {
            Ok(v) => {
                let next = deferred_media_browser_paths(&params, &v).unwrap_or_default();
                if !next.is_empty() && Instant::now() < deadline {
                    for next in next {
                        app.retry_media_browser_paths(next, deadline);
                    }
                } else if let Some(errors) = v["errors"].as_array().filter(|e| !e.is_empty()) {
                    app.ui.status = errors.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ");
                }
            }
            Err(e) => app.ui.status = e,
        });
    }
}

/// The paths of a Media Browser import whose errors say their media is still loading, grouped by
/// their destination bin as retry requests that keep the other parameters. Folder children retry
/// into the bin that already holds their folder, without recreating the folder bins.
fn deferred_media_browser_paths(params: &Value, result: &Value) -> Option<Vec<Value>> {
    use std::collections::{BTreeMap, BTreeSet};

    let errors: Vec<&str> = result["errors"].as_array()?.iter().filter_map(Value::as_str).collect();
    let paths: Vec<&str> = params["paths"].as_array()?.iter().filter_map(Value::as_str).collect();
    let folder_bins = result["folderBins"].as_object();
    let base_bin = params["bin"].as_u64();
    let mut failed: BTreeMap<Option<u64>, BTreeSet<String>> = BTreeMap::new();
    for error in errors.iter().filter(|e| e.contains(filmcraft_engine::media_pool::STILL_LOADING)) {
        if let Some(path) = paths.iter().copied().find(|path| error.starts_with(&format!("{path}: "))) {
            failed.entry(base_bin).or_default().insert(path.to_owned());
        } else if let Some(bins) = folder_bins
            && let Some((path, bin)) = bins.iter().find_map(|(path, bin)| error.starts_with(&format!("{path}: ")).then_some((path, bin)))
        {
            let bin = bin.as_u64();
            failed.entry(bin).or_default().insert(path.clone());
        }
    }
    if failed.is_empty() {
        return None;
    }
    Some(
        failed
            .into_iter()
            .map(|(bin, paths)| {
                let mut next = params.clone();
                next["paths"] = serde_json::json!(paths);
                if let Some(bin) = bin {
                    next["bin"] = serde_json::json!(bin);
                }
                next
            })
            .collect(),
    )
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
