//! Reading the user's own files (preferences, export and effect presets) without losing what this build
//! cannot read.
//!
//! A file can be damaged, or written by a newer build. What is readable in it is used. Before such a
//! file can be saved over, its bytes are kept beside it (`<name>.unreadable`, `.unreadable.1`, …); a
//! file of which no copy can be made is not saved over while the session runs. A file that reads but
//! holds keys this build does not know is kept the same way, without telling the user: an older
//! build's retired settings look like that too.

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// How many candidate values [`readable_part`] tries at most: the files are not trusted.
const MAX_TRIES: usize = 512;
/// The most copies kept of one file.
pub const MAX_COPIES: u32 = 100;

/// A file of the user that could not be read whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadFile {
    pub path: PathBuf,
    /// The copy made of it now. `None`: there is none, so the file is left as it is ([`UnreadFile::guard`]).
    pub copy: Option<PathBuf>,
    reason: String,
}

impl UnreadFile {
    /// A file that is left as it is.
    pub fn left(path: &Path, reason: impl ToString) -> Self {
        let reason = reason.to_string();
        log::warn!("{}: {reason}; left as it is", path.display());
        Self { path: path.to_path_buf(), copy: None, reason }
    }

    /// Whether the file may be saved over: an error for one that has no copy.
    pub fn guard(&self) -> Result<(), String> {
        match self.copy {
            Some(_) => Ok(()),
            None => Err(format!("{} could not be read ({}) and is left as it is; the change is not saved", self.path.display(), self.reason)),
        }
    }
}

impl std::fmt::Display for UnreadFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} could not be read whole ({}) and is ", self.path.display(), self.reason)?;
        match &self.copy {
            Some(copy) => write!(f, "kept as it was in {}", copy.display()),
            None => write!(f, "left as it is"),
        }
    }
}

/// What [`load`]'s reader made of a file's bytes.
pub enum Read<T> {
    Whole(T),
    /// All of it could be read, but a save leaves something out that the file holds. The user need not know.
    Loses(T, String),
    /// Only a part could be read.
    Part(T, String),
    Failed(String),
}

impl<T> Read<T> {
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Read<U> {
        match self {
            Read::Whole(value) => Read::Whole(f(value)),
            Read::Loses(value, why) => Read::Loses(f(value), why),
            Read::Part(value, why) => Read::Part(f(value), why),
            Read::Failed(why) => Read::Failed(why),
        }
    }
}

/// Load the file at `path`, of at most `max` bytes, with `read`; the default when there is none or nothing in it is
/// readable. Also returns the file when it could not be read whole and that is news: a file that already has a copy
/// from an earlier start is not reported again, one that is left as it is ([`UnreadFile::guard`]) is at every start.
pub fn load<T: Default>(path: &Path, max: u64, read: impl FnOnce(&[u8]) -> Read<T>) -> (T, Option<UnreadFile>) {
    let bytes = match read_bytes(path, max) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (T::default(), None),
        Err(e) => return (T::default(), Some(UnreadFile::left(path, e))),
    };
    match read(without_mark(&bytes)) {
        Read::Whole(value) => (value, None),
        // someone who goes back and forth between two builds gets a copy each time: that must not end their saves
        Read::Loses(value, _) if (0..MAX_COPIES).all(|n| copy_path(path, n).symlink_metadata().is_ok()) => (value, None),
        Read::Loses(value, why) => (value, set_aside(path, &bytes, &why).filter(|file| file.copy.is_none())),
        Read::Part(value, why) => (value, set_aside(path, &bytes, &why)),
        Read::Failed(why) => (T::default(), set_aside(path, &bytes, &why)),
    }
}

/// `bytes` without the byte order mark some editors put in front, which no JSON reader takes.
pub fn without_mark(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

fn read_bytes(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max { Err(io::Error::new(io::ErrorKind::InvalidData, format!("larger than {max} bytes"))) } else { Ok(bytes) }
}

/// Where the copy `n` of the file at `path` goes.
fn copy_path(path: &Path, n: u32) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(if n == 0 { format!("{name}.unreadable") } else { format!("{name}.unreadable.{n}") })
}

/// Whether the file `copy` is one of its own that holds `bytes`. A link is none: it can lead to the very file to copy.
/// Nor is the file that `path` itself is a link to: a save replaces that one.
/// On Unix one that others may read is made its owner's alone, as a new copy is, or else is none either.
fn holds(path: &Path, copy: &Path, bytes: &[u8]) -> io::Result<bool> {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    let file = copy.symlink_metadata()?;
    let saved_over = || std::fs::canonicalize(path).is_ok_and(|target| std::fs::canonicalize(copy).is_ok_and(|copy| copy == target));
    let same = file.is_file() && std::fs::read(copy)? == bytes && !saved_over();
    #[cfg(unix)]
    if same && file.permissions().mode() & 0o077 != 0 {
        return Ok(std::fs::set_permissions(copy, std::fs::Permissions::from_mode(0o600)).is_ok());
    }
    Ok(same)
}

/// Keep `bytes`, read from `path`, in a file of their own beside it. `None` when an earlier copy already has them.
pub fn set_aside(path: &Path, bytes: &[u8], why: &str) -> Option<UnreadFile> {
    for n in 0..MAX_COPIES {
        let copy = copy_path(path, n);
        match holds(path, &copy, bytes) {
            Ok(true) => return None,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => continue,
        }
        return Some(match filmcraft_format::atomic_write_new_private(&copy, bytes) {
            Ok(()) => {
                log::warn!("{}: {why}; the file as it was is kept as {}", path.display(), copy.display());
                UnreadFile { path: path.to_path_buf(), copy: Some(copy), reason: why.to_owned() }
            }
            // another window that starts at the same time makes the same copy
            Err(e) => match holds(path, &copy, bytes) {
                Ok(true) => return None,
                Ok(false) => continue,
                Err(_) => UnreadFile::left(path, format!("{why}; copying it to {}: {e}", copy.display())),
            },
        });
    }
    Some(UnreadFile::left(path, format!("{why}; it has too many copies already")))
}

/// [`load`]'s reader for a JSON settings file: every field that `T` can read, the others at their defaults.
pub fn json<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Read<T> {
    match serde_json::from_slice(bytes) {
        Ok(value) => json_value(value),
        Err(e) => Read::Failed(e.to_string()),
    }
}

/// [`json`] of a parsed document.
pub fn json_value<T: DeserializeOwned + Serialize>(value: Value) -> Read<T> {
    if !value.is_object() {
        return Read::Failed("not a JSON object".into());
    }
    let why = match serde_json::from_value(value.clone()) {
        Ok(value_read) => return whole(Some(&value), value_read),
        Err(e) => e.to_string(),
    };
    let mut tries = MAX_TRIES;
    let part = readable_part(value, &mut |v| {
        tries = tries.saturating_sub(1);
        tries > 0 && serde_json::from_value::<T>(v.clone()).is_ok()
    });
    match part.and_then(|part| serde_json::from_value(part).ok()) {
        Some(part) => Read::Part(part, why),
        None => Read::Failed(why),
    }
}

/// `value`, read from `document`, as a file read whole, unless saving it leaves out a key of the document. `None`: the
/// file is no JSON, so what a save leaves out is not known.
pub fn whole<T: Serialize>(document: Option<&Value>, value: T) -> Read<T> {
    let Some(document) = document else { return Read::Loses(value, "this version saves it in another format".into()) };
    match serde_json::to_value(&value).ok().and_then(|saved| dropped_key(document, &saved)) {
        Some(key) => Read::Loses(value, format!("this version does not save `{key}`")),
        None => Read::Whole(value),
    }
}

/// The first key of `written` (as a dotted path) that `saved` does not have. A null says nothing, so it is no loss.
pub fn dropped_key(written: &Value, saved: &Value) -> Option<String> {
    match (written, saved) {
        (Value::Object(fields), Value::Object(now)) => fields.iter().filter(|(_, value)| !value.is_null()).find_map(|(key, value)| match now.get(key) {
            Some(now) => dropped_key(value, now).map(|inner| format!("{key}.{inner}")),
            None => Some(key.clone()),
        }),
        (Value::Array(entries), Value::Array(now)) => entries.iter().enumerate().find_map(|(n, entry)| {
            let inner = now.get(n).map_or_else(|| Some(String::new()), |now| dropped_key(entry, now))?;
            // an entry may have moved
            (!now.contains(entry)).then(|| if inner.is_empty() { n.to_string() } else { format!("{n}.{inner}") })
        }),
        _ => None,
    }
}

/// `v` without the fields and list entries that make it unreadable; `ok` says whether a value reads.
fn readable_part(v: Value, ok: &mut dyn FnMut(&Value) -> bool) -> Option<Value> {
    if ok(&v) {
        return Some(v);
    }
    match v {
        Value::Object(fields) => {
            let mut kept = Map::new();
            if !ok(&Value::Object(kept.clone())) {
                return None;
            }
            for (key, field) in fields {
                let part = readable_part(field, &mut |candidate| {
                    let mut with = kept.clone();
                    with.insert(key.clone(), candidate.clone());
                    ok(&Value::Object(with))
                });
                if let Some(part) = part {
                    kept.insert(key, part);
                }
            }
            Some(Value::Object(kept))
        }
        Value::Array(entries) => {
            let mut kept = Vec::new();
            if !ok(&Value::Array(Vec::new())) {
                return None;
            }
            for entry in entries {
                // each on its own: with the ones before it a long list takes minutes
                kept.extend(readable_part(entry, &mut |candidate| ok(&Value::Array(vec![candidate.clone()]))));
            }
            Some(Value::Array(kept))
        }
        _ => None,
    }
}

/// The entries of the list `key` of `document` that `T` can read.
pub fn entries<T: DeserializeOwned>(document: &Value, key: &str) -> Vec<T> {
    let list = document.get(key).and_then(Value::as_array);
    list.into_iter().flatten().filter_map(|entry| serde_json::from_value(entry.clone()).ok()).collect()
}
