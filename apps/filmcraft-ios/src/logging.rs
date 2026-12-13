//! The log: `<data dir>/Logs/filmcraft.log` (the previous run's is kept as `filmcraft.1.log`), and
//! standard error, which Xcode's console shows. Panics are logged with where they happened.

use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

struct FileLogger {
    file: Mutex<Option<std::fs::File>>,
}

impl log::Log for FileLogger {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        m.level() <= log::Level::Info || (m.level() <= log::Level::Debug && m.target().starts_with("filmcraft_ios"))
    }

    fn log(&self, r: &log::Record<'_>) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        let line = format!("{since:.3} {} {}: {}\n", r.level(), r.target(), r.args());
        eprint!("{line}");
        if let Some(f) = self.file.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }

    fn flush(&self) {
        if let Some(f) = self.file.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = f.flush();
        }
    }
}

static LOGGER: OnceLock<FileLogger> = OnceLock::new();

/// Start logging into `dir` (once per process; later calls do nothing).
pub fn init(dir: &Path) {
    if LOGGER.get().is_some() {
        return;
    }
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("filmcraft.log");
    let _ = std::fs::rename(&path, dir.join("filmcraft.1.log"));
    let file = std::fs::File::create(&path).ok();
    let logger = LOGGER.get_or_init(|| FileLogger { file: Mutex::new(file) });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
        log::error!("panic at {at}: {msg}");
        default_hook(info);
    }));
}
