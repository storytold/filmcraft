//! Commands whose media was still being fetched (the web build): run again on a later frame.

use std::time::Duration;

use serde_json::Value;
use web_time::Instant;

use crate::FilmcraftApp;

/// How long a command is tried again before its error is reported as it is.
pub const LOADING_RETRY_TIMEOUT: Duration = Duration::from_secs(30);

/// What to do with a command's final result.
type Then = Box<dyn FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send>;

/// A command whose media was still loading: run again on a later frame (data arriving repaints).
pub(crate) struct LoadingRetry {
    command: String,
    params: Value,
    /// When the command stops being tried again.
    deadline: Instant,
    /// The `Session::document_epoch` the command was asked in, for a command that names items of that
    /// document: another project opened meanwhile drops it.
    document: Option<u64>,
    /// The status this command's wait put up, taken down when it is answered.
    status: Option<String>,
    then: Then,
}

impl FilmcraftApp {
    /// Runs `command`. When it fails because media it reads is still loading (the pending flag set
    /// by this run), it runs again on a later frame instead of reporting the error; `then` gets the
    /// final result. Other errors and successes reach `then` at once.
    pub fn execute_when_loaded(&mut self, command: &str, params: Value, then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static) {
        self.queue_loading(command, params, false, LOADING_RETRY_TIMEOUT, Box::new(then));
    }

    /// [`Self::execute_when_loaded`] for a command that names items of the open document: when another
    /// project is opened while it waits, it is not run, and `then` gets an error.
    pub fn execute_in_document_when_loaded(
        &mut self,
        command: &str,
        params: Value,
        then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static,
    ) {
        self.queue_loading(command, params, true, LOADING_RETRY_TIMEOUT, Box::new(then));
    }

    fn queue_loading(&mut self, command: &str, params: Value, in_document: bool, timeout: Duration, then: Then) {
        let document = in_document.then_some(self.session.document_epoch);
        self.run_loading_attempt(LoadingRetry { command: command.to_owned(), params, deadline: Instant::now() + timeout, document, status: None, then });
    }

    fn run_loading_attempt(&mut self, mut retry: LoadingRetry) {
        if retry.document.is_some_and(|epoch| epoch != self.session.document_epoch) {
            self.answer_loading(retry, Err(tl!("Nothing attached: another project opened meanwhile").to_string()));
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
                retry.status = Some(status);
                self.loading_retries.push(retry);
            }
            result => self.answer_loading(retry, result),
        }
    }

    /// Gives a command its final result, after taking down the status its wait put up.
    fn answer_loading(&mut self, retry: LoadingRetry, result: Result<Value, String>) {
        if retry.status.as_ref().is_some_and(|status| *status == self.ui.status) {
            self.ui.status.clear();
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
        app.poll_loading_retries(&ctx);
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
