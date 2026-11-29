//! File-access roots for the MCP server (`--automation-read-root`, `--automation-write-root`).
//!
//! Every path an agent sends in a command or control-channel call must lie inside the read root
//! (commands that only read: import, open, probe, search, relink) or the write root (every other
//! command that takes a path). A path is found by the parameter's name (`path`, `paths`, `dir`,
//! `folder`, `destination`…) or by its shape (an absolute path or `file:` address under any name).
//! Paths are resolved first (`..`, symbolic links, drive and case differences), so
//! `root/../secret` and a link out of the root are refused.
//!
//! **Not covered:** file access the engine does later on its own, not named in a call: saving a
//! project to the path it was opened from, auto-save, caches and scratch disks, and media a project
//! file refers to. Those need the engine's own file access to go through the roots.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::AutomationError;

/// Commands that only read the paths they are given. Any other command with a path writes (or may
/// write), so its paths must be inside the write root.
const READ_ONLY: &[&str] = &[
    "file.import",
    "file.importAaf",
    "file.importFromMediaBrowser",
    "file.open",
    "file.templates",
    "lut.import",
    "presets.import",
    "export.presets.import",
    "captions.import",
    "media.search",
    "media.relink",
    "media.reconnectFullRes",
    "media.replaceFootage",
    "sequence.addTracks",
    "lumetri.setInputLut",
    "lumetri.setLook",
    "color.spaces",
    "labels.presets",
];

/// Words in a parameter name that make a bare relative string a path.
const PATH_WORDS: &[&str] =
    &["path", "dir", "folder", "file", "output", "dest", "source", "src", "root", "location", "template", "lut", "preview", "captured", "autosave", "cache"];

#[derive(Debug, Clone)]
pub struct Roots {
    read: PathBuf,
    write: PathBuf,
}

fn denied(what: impl std::fmt::Display) -> AutomationError {
    AutomationError::BadRequest(what.to_string())
}

/// `p` with `..` and symbolic links resolved; a path that does not exist yet (an output file)
/// is resolved through its nearest existing parent.
fn resolve(p: &Path) -> Result<PathBuf, String> {
    if !p.is_absolute() {
        return Err("it must be an absolute path".into());
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        match std::fs::canonicalize(&cur) {
            Ok(mut base) => {
                base.extend(tail.iter().rev());
                return Ok(base);
            }
            Err(_) => {
                let name = cur.file_name().ok_or("it has no existing parent folder")?.to_os_string();
                if name == ".." || name == "." {
                    return Err("`..` after a missing folder is not allowed".into());
                }
                tail.push(name);
                cur = cur.parent().ok_or("it has no existing parent folder")?.to_path_buf();
            }
        }
    }
}

fn looks_absolute(s: &str) -> bool {
    let b = s.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/');
    drive || s.starts_with("\\\\") || s.starts_with("file:") || s.starts_with("~/") || s == "~" || (s.starts_with('/') && !s.contains(char::is_whitespace))
}

/// A `..` folder step or a `./` start, under any parameter name (relative, so refused).
fn escapes_up(s: &str) -> bool {
    s.starts_with("./") || s.starts_with(".\\") || s.split(['/', '\\']).count() > 1 && s.split(['/', '\\']).any(|seg| seg == "..")
}

fn path_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    PATH_WORDS.iter().any(|w| k.contains(w))
}

/// A bare word (`program`, `Lower Third`) under a path-like key is a name, not a path.
fn has_path_shape(s: &str) -> bool {
    s.contains(['/', '\\', ':']) || s.contains("..") || Path::new(s).extension().is_some() || s.starts_with('.') || s.starts_with('~')
}

impl Roots {
    /// Both roots must be existing folders.
    pub fn new(read: &str, write: &str) -> Result<Roots, AutomationError> {
        let dir = |label: &str, p: &str| -> Result<PathBuf, AutomationError> {
            let c = std::fs::canonicalize(p).map_err(|e| denied(format!("{label} `{p}`: {e}")))?;
            if c.is_dir() { Ok(c) } else { Err(denied(format!("{label} `{p}` is not a folder"))) }
        };
        Ok(Roots { read: dir("--automation-read-root", read)?, write: dir("--automation-write-root", write)? })
    }

    fn allowed(&self, cmd: &str, p: &Path) -> Result<(), String> {
        let abs = resolve(p)?;
        let read_only = READ_ONLY.contains(&cmd) || cmd.starts_with("mediaBrowser.");
        // writes may also go where reads are allowed only when the roots are the same folder
        let root = if read_only { &self.read } else { &self.write };
        if abs.starts_with(root) { Ok(()) } else { Err(format!("it is outside the {} root", if read_only { "read" } else { "write" })) }
    }

    /// Check every path in `params` of command (or control method) `cmd`.
    pub fn check(&self, cmd: &str, params: &Value) -> Result<(), AutomationError> {
        self.walk(cmd, "", params)
    }

    fn walk(&self, cmd: &str, key: &str, v: &Value) -> Result<(), AutomationError> {
        match v {
            Value::String(s) => {
                let is_path = looks_absolute(s) || escapes_up(s) || (path_key(key) && has_path_shape(s));
                if is_path {
                    let p = s.strip_prefix("file://").or_else(|| s.strip_prefix("file:")).unwrap_or(s);
                    let p = p.strip_prefix('/').filter(|r| r.as_bytes().get(1) == Some(&b':')).unwrap_or(p);
                    self.allowed(cmd, Path::new(p)).map_err(|why| denied(format!("`{cmd}`: path `{s}` is refused: {why}")))?;
                }
                Ok(())
            }
            Value::Array(a) => a.iter().try_for_each(|x| self.walk(cmd, key, x)),
            Value::Object(m) => {
                // a control-channel `engine.execute` / `ui.menu.invoke` carries a command and its own params
                if let (Some(Value::String(inner)), Some(p)) = (m.get("command"), m.get("params")) {
                    self.walk(inner, "", p)?;
                }
                m.iter().filter(|(k, _)| k.as_str() != "params" || !m.contains_key("command")).try_for_each(|(k, x)| self.walk(cmd, k, x))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Dirs {
        _t: tempfile::TempDir,
        read: PathBuf,
        write: PathBuf,
        outside: PathBuf,
    }

    fn dirs() -> (Dirs, Roots) {
        let t = tempfile::tempdir().unwrap();
        let (read, write, outside) = (t.path().join("in"), t.path().join("out"), t.path().join("secret"));
        for d in [&read, &write, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(read.join("a.mp4"), b"x").unwrap();
        std::fs::write(outside.join("key.txt"), b"x").unwrap();
        let r = Roots::new(read.to_str().unwrap(), write.to_str().unwrap()).unwrap();
        (
            Dirs {
                read: std::fs::canonicalize(read).unwrap(),
                write: std::fs::canonicalize(write).unwrap(),
                outside: std::fs::canonicalize(outside).unwrap(),
                _t: t,
            },
            r,
        )
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().to_string()
    }

    #[test]
    fn roots_must_be_existing_folders() {
        assert!(Roots::new("C:/definitely/not/here", ".").is_err());
        let (d, _) = dirs();
        assert!(Roots::new(&s(&d.read.join("a.mp4")), &s(&d.write)).is_err(), "a file is not a folder");
    }

    #[test]
    fn reads_inside_read_root_only() {
        let (d, r) = dirs();
        assert!(r.check("file.import", &json!({"path": s(&d.read.join("a.mp4"))})).is_ok());
        assert!(r.check("file.import", &json!({"paths": [s(&d.read.join("a.mp4")), s(&d.outside.join("key.txt"))]})).is_err());
        assert!(r.check("file.import", &json!({"path": s(&d.write.join("a.mp4"))})).is_err(), "the write folder is not readable by an import");
    }

    #[test]
    fn writes_inside_write_root_only_even_for_a_missing_file() {
        let (d, r) = dirs();
        assert!(r.check("file.exportEdl", &json!({"path": s(&d.write.join("new").join("cut.edl"))})).is_ok());
        assert!(r.check("file.exportEdl", &json!({"path": s(&d.read.join("cut.edl"))})).is_err(), "not into the read folder");
        assert!(r.check("file.exportEdl", &json!({"path": s(&d.outside.join("cut.edl"))})).is_err());
    }

    #[test]
    fn dot_dot_and_relative_paths_are_refused() {
        let (d, r) = dirs();
        let sneaky = format!("{}/../secret/key.txt", s(&d.read).replace('\\', "/"));
        assert!(r.check("file.import", &json!({"path": sneaky})).is_err());
        let sneaky_new = format!("{}/missing/../../secret/x.edl", s(&d.write).replace('\\', "/"));
        assert!(r.check("file.exportEdl", &json!({"path": sneaky_new})).is_err());
        assert!(r.check("file.import", &json!({"path": "a.mp4"})).is_err(), "relative paths depend on the working folder");
        assert!(r.check("file.import", &json!({"path": "../a.mp4"})).is_err());
    }

    #[test]
    fn paths_are_found_by_shape_under_any_name_and_inside_nested_values() {
        let (d, r) = dirs();
        assert!(r.check("lut.export", &json!({"lut": "builtin:x", "something": s(&d.outside.join("k"))})).is_err());
        assert!(r.check("file.projectSettings.scratchDisks", &json!({"captured": s(&d.outside)})).is_err());
        assert!(r.check("export.quick", &json!({"settings": {"destinations": [{"dir": s(&d.outside)}]}})).is_err());
    }

    #[test]
    fn a_climbing_relative_path_is_refused_under_any_name() {
        let (_, r) = dirs();
        assert!(r.check("file.exportEdl", &json!({"foo": "..\\..\\secret.txt"})).is_err());
        assert!(r.check("file.exportEdl", &json!({"x": ["a/../../b"]})).is_err());
        assert!(r.check("captions.add", &json!({"text": "wait... what"})).is_ok());
    }

    #[test]
    fn ordinary_parameters_are_not_mistaken_for_paths() {
        let (_, r) = dirs();
        for (cmd, p) in [
            ("captions.add", json!({"text": "Hello / world", "seconds": 1.5})),
            ("captions.add", json!({"text": "50% off: today"})),
            ("effects.apply", json!({"effect": "Gaussian Blur"})),
            ("audio.voiceover.settings", json!({"source": "Mic 1"})),
            ("timeline.place", json!({"track": "V1", "item": 3})),
            ("graphics.template.apply", json!({"template": "Lower Third"})),
        ] {
            assert!(r.check(cmd, &p).is_ok(), "{cmd} {p}");
        }
    }

    #[test]
    fn control_channel_engine_execute_is_checked_with_its_inner_command() {
        let (d, r) = dirs();
        let call = |dir: &Path| json!({"command": "file.exportEdl", "params": {"path": s(&dir.join("x.edl"))}});
        assert!(r.check("engine.execute", &call(&d.write)).is_ok());
        assert!(r.check("engine.execute", &call(&d.outside)).is_err());
        assert!(r.check("ui.screenshot", &json!({"path": s(&d.outside.join("s.png"))})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_root_is_refused() {
        let (d, r) = dirs();
        std::os::unix::fs::symlink(&d.outside, d.read.join("escape")).unwrap();
        assert!(r.check("file.import", &json!({"path": s(&d.read.join("escape").join("key.txt"))})).is_err());
    }
}
