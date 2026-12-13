//! Commands whose media was still being fetched (the web build): run again on a later frame.

use std::time::Duration;

use serde_json::Value;

use crate::FilmcraftApp;

/// How many frames' tries a command gets before its error is reported as it is (about half a
/// minute at one try per 50 ms).
pub const LOADING_RETRY_ATTEMPTS: u32 = 600;

/// What to do with a command's final result.
type Then = Box<dyn FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send>;

/// A command whose media was still loading: run again on a later frame (data arriving repaints).
pub(crate) struct LoadingRetry {
    command: String,
    params: Value,
    attempts: u32,
    then: Then,
}

impl FilmcraftApp {
    /// Runs `command`. When it fails because media it reads is still loading (the pending flag set
    /// by this run), it runs again on a later frame instead of reporting the error; `then` gets the
    /// final result. Other errors and successes reach `then` at once.
    pub fn execute_when_loaded(&mut self, command: &str, params: Value, then: impl FnOnce(&mut FilmcraftApp, Result<Value, String>) + Send + 'static) {
        self.run_loading_attempt(LoadingRetry { command: command.to_owned(), params, attempts: 0, then: Box::new(then) });
    }

    fn run_loading_attempt(&mut self, mut retry: LoadingRetry) {
        // The pending flag is shared by every read on this thread: this attempt's reads are told
        // apart from another operation's, whose flag is put back.
        let earlier = filmcraft_media::pending::take();
        let result = self.session.execute(&retry.command, retry.params.clone()).map_err(|e| e.to_string());
        let deferred = filmcraft_media::pending::take();
        if earlier {
            filmcraft_media::pending::mark();
        }
        match result {
            Err(e) if deferred && e.contains(filmcraft_engine::media_pool::STILL_LOADING) && retry.attempts < LOADING_RETRY_ATTEMPTS => {
                retry.attempts += 1;
                let name = retry
                    .params
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(|p| std::path::Path::new(p).file_name())
                    .map(|n| n.to_string_lossy().into_owned());
                self.ui.status = match name {
                    Some(name) => tlf!("Loading {name}…", name),
                    None => tl!("Loading…").to_string(),
                };
                self.loading_retries.push(retry);
            }
            result => (retry.then)(self, result),
        }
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
}
