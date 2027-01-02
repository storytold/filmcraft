//! Shot-code schemes and stable allocation. Codes are owned by the editorial team;
//! allocation never rewrites an existing code. Settings are portable JSON files.
use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::bad;
use crate::{Result, Session};

const MAX_SCHEME_BYTES: usize = 65_536;
const MAX_ALLOCATION_BYTES: usize = 16 * 1024 * 1024;
const MAX_SHOTS: usize = 100_000;
const MAX_INVENTORY_BYTES: usize = 16 * 1024 * 1024;

// Bound decoded input before copying or indexing it. Never truncate the
// inventory, since every supplied code participates in collision detection.
fn inventory_fits(count: usize, mut lengths: impl Iterator<Item = Option<usize>>, max_count: usize, max_bytes: usize) -> bool {
    count <= max_count && lengths.try_fold(0usize, |total, length| total.checked_add(length?)).is_some_and(|bytes| bytes <= max_bytes)
}

// Namespace components are ASCII alphanumeric or underscore, joined by hyphens.
// Reserve 20 decimal digits for a u64, a hyphen, JSON quotes and a comma.
// The fixed allowance covers the response object and its field names.
fn allocation_bytes(namespace_len: usize, count: usize) -> Option<usize> {
    let per_code = namespace_len.checked_add(20 + 1 + 3)?;
    64usize.checked_add(namespace_len)?.checked_add(per_code.checked_mul(count)?)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "camelCase")]
pub enum Middle {
    None,
    Typed { value: String },
    Previous,
    ClipName { prefix: String, suffix: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scheme {
    pub project: String,
    pub episode: Option<String>,
    pub middle: Middle,
    pub padding: u8,
    pub step: u32,
    pub per_scene: bool,
}

fn component(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Scheme {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if !component(&self.project) || self.episode.as_ref().is_some_and(|s| !component(s)) || !(1..=10).contains(&self.padding) || self.step == 0 {
            return Err("invalid project, episode, padding or step".into());
        }
        match &self.middle {
            Middle::Typed { value } if !component(value) => Err("invalid middle component".into()),
            Middle::ClipName { prefix, suffix } if prefix.is_empty() && suffix.is_empty() => Err("clip-name rule needs a prefix or suffix".into()),
            _ => Ok(()),
        }
    }

    /// Resolve the namespace for one shot. Previous means the caller's preceding
    /// resolved middle component in cut order, never a newly generated code.
    pub fn namespace(&self, scene: Option<&str>, previous: Option<&str>, clip: Option<&str>) -> std::result::Result<String, String> {
        self.validate()?;
        let mut parts = vec![self.project.as_str()];
        if let Some(e) = self.episode.as_deref() {
            parts.push(e);
        }
        if self.per_scene {
            parts.push(scene.filter(|s| component(s)).ok_or("scene required")?);
        }
        let middle = match &self.middle {
            Middle::None => None,
            Middle::Typed { value } => Some(value.as_str()),
            Middle::Previous => Some(previous.ok_or("previous middle required")?),
            Middle::ClipName { prefix, suffix } => {
                Some(clip.and_then(|s| s.strip_prefix(prefix.as_str())).and_then(|s| s.strip_suffix(suffix.as_str())).ok_or("clip name does not match rule")?)
            }
        };
        if let Some(m) = middle {
            if !component(m) {
                return Err("invalid middle component".into());
            }
            parts.push(m);
        }
        Ok(parts.join("-"))
    }

    pub fn code(&self, namespace: &str, number: u64) -> String {
        format!("{namespace}-{number:0width$}", width = self.padding as usize)
    }

    /// Allocate in cut order between optional committed neighbours. The caller
    /// supplies every existing code, including codes imported from external lists.
    pub fn allocate(
        &self,
        namespace: &str,
        left: Option<&str>,
        right: Option<&str>,
        used: &[String],
        count: usize,
    ) -> std::result::Result<Vec<String>, String> {
        self.validate()?;
        if namespace.split('-').any(|s| !component(s)) {
            return Err("invalid namespace".into());
        }
        if count > MAX_SHOTS {
            return Err("too many shots".into());
        }
        if allocation_bytes(namespace.len(), count).is_none_or(|bytes| bytes > MAX_ALLOCATION_BYTES) {
            return Err("allocation exceeds the output size limit".into());
        }
        let parse = |s: &str| -> std::result::Result<u64, String> {
            let n = s.strip_prefix(namespace).and_then(|s| s.strip_prefix('-')).and_then(|s| s.parse::<u64>().ok()).ok_or("code outside namespace")?;
            if self.code(namespace, n) != s {
                return Err("noncanonical code".into());
            }
            Ok(n)
        };
        let lo = left.map(parse).transpose()?;
        let hi = right.map(parse).transpose()?;
        if lo.zip(hi).is_some_and(|(a, b)| a >= b) {
            return Err("neighbours out of order".into());
        }
        if !inventory_fits(used.len(), used.iter().map(|s| Some(s.len())), MAX_SHOTS, MAX_INVENTORY_BYTES) {
            return Err("existing-code inventory exceeds the size limit".into());
        }
        let mut occupied = std::collections::BTreeSet::new();
        let mut seen = std::collections::BTreeSet::new();
        for code in used {
            if !seen.insert(code.as_str()) {
                return Err("duplicate existing code".into());
            }
            if code.rsplit_once('-').is_some_and(|(ns, _)| ns == namespace) {
                occupied.insert(parse(code)?);
            }
        }
        // Bounds may be present in used or supplied separately.
        occupied.extend(lo);
        occupied.extend(hi);
        if count == 0 {
            return Ok(Vec::new());
        }
        if let (Some(a), Some(b)) = (lo, hi) {
            // Select evenly spaced ranks among free integers, excluding occupied codes.
            let blocked: Vec<_> = occupied.range((std::ops::Bound::Excluded(a), std::ops::Bound::Excluded(b))).copied().collect();
            let free = b - a - 1 - blocked.len() as u64;
            if free < count as u64 {
                return Err("numbering gap exhausted".into());
            }
            let mut result = Vec::with_capacity(count);
            let mut cursor = a + 1;
            let mut skipped = 0u64;
            let mut blocked = blocked.into_iter().peekable();
            for i in 1..=count {
                let rank = (i as u128 * (free as u128 + 1) / (count as u128 + 1)) as u64;
                let mut n = cursor.checked_add(rank - skipped - 1).ok_or("number overflow")?;
                while blocked.peek().is_some_and(|&v| v <= n) {
                    blocked.next();
                    n = n.checked_add(1).ok_or("number overflow")?;
                }
                result.push(self.code(namespace, n));
                cursor = n + 1;
                skipped = rank;
            }
            return Ok(result);
        }
        let step = self.step as u64;
        let mut out = Vec::with_capacity(count);
        if let Some(b) = hi {
            let mut n = b;
            while out.len() < count {
                n = n.checked_sub(step).ok_or("numbering gap exhausted")?;
                if !occupied.contains(&n) {
                    out.push(self.code(namespace, n));
                }
            }
            out.reverse();
        } else {
            let mut n = lo.unwrap_or(0);
            while out.len() < count {
                n = n.checked_add(step).ok_or("number overflow")?;
                if !occupied.contains(&n) {
                    out.push(self.code(namespace, n));
                }
            }
        }
        Ok(out)
    }
}

// Refuse a write before it can grow the destination beyond the portable limit.
struct LimitedWriter<W> {
    inner: W,
    remaining: usize,
}

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(io::Error::other("scheme exceeds the portable size limit"));
        }
        let written = self.inner.write(bytes)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn limited_writer<W>(inner: W) -> LimitedWriter<W> {
    LimitedWriter { inner, remaining: MAX_SCHEME_BYTES }
}

fn scheme(p: &Value, cmd: &str) -> Result<Scheme> {
    // Check the borrowed input before deserializing any owned strings.
    serde_json::to_writer(limited_writer(io::sink()), p).map_err(|e| bad(cmd, e.to_string()))?;
    let s = Scheme::deserialize(p).map_err(|e| bad(cmd, e.to_string()))?;
    s.validate().map_err(|e| bad(cmd, e))?;
    // Check the exact portable representation without materializing it.
    serde_json::to_writer_pretty(limited_writer(io::sink()), &s).map_err(|e| bad(cmd, e.to_string()))?;
    Ok(s)
}

pub(crate) fn decode(_: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "shotCodes.decodeScheme";
    let text = p["json"].as_str().filter(|s| s.len() <= MAX_SCHEME_BYTES).ok_or_else(|| bad(cmd, "bounded JSON required"))?;
    let value = serde_json::from_str(text).map_err(|e| bad(cmd, e.to_string()))?;
    serde_json::to_value(scheme(&value, cmd)?).map_err(|e| bad(cmd, e.to_string()))
}

pub(crate) fn encode(_: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "shotCodes.encodeScheme";
    let s = scheme(&p["scheme"], cmd)?;
    let mut out = limited_writer(Vec::new());
    serde_json::to_writer_pretty(&mut out, &s).map_err(|e| bad(cmd, e.to_string()))?;
    let value = String::from_utf8(out.inner).map_err(|e| bad(cmd, e.to_string()))?;
    Ok(json!({"json": value}))
}

fn optional_string<'a>(p: &'a Value, key: &str, cmd: &str) -> Result<Option<&'a str>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(bad(cmd, format!("`{key}` must be a string or null"))),
    }
}

pub(crate) fn allocate(_: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "shotCodes.allocate";
    let count = p["count"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&n| n <= MAX_SHOTS)
        .ok_or_else(|| bad(cmd, "count must be an integer within the shot limit"))?;
    let s = scheme(&p["scheme"], cmd)?;
    let scene = optional_string(p, "scene", cmd)?;
    let previous = optional_string(p, "previous", cmd)?;
    let clip = optional_string(p, "clipName", cmd)?;
    let left = optional_string(p, "left", cmd)?;
    let right = optional_string(p, "right", cmd)?;
    let ns = s.namespace(scene, previous, clip).map_err(|e| bad(cmd, e))?;
    let inventory = p["used"].as_array().ok_or_else(|| bad(cmd, "used must be an array of codes"))?;
    if !inventory_fits(inventory.len(), inventory.iter().map(|v| v.as_str().map(str::len)), MAX_SHOTS, MAX_INVENTORY_BYTES) {
        return Err(bad(cmd, "existing-code inventory must contain strings within the entry and byte limits"));
    }
    let used: Vec<String> =
        inventory.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<_>>().ok_or_else(|| bad(cmd, "used must contain strings"))?;
    let codes = s.allocate(&ns, left, right, &used, count).map_err(|e| bad(cmd, e))?;
    Ok(json!({"namespace": ns, "codes": codes}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Scheme {
        Scheme { project: "SHOW".into(), episode: Some("E01".into()), middle: Middle::Previous, padding: 4, step: 10, per_scene: true }
    }

    #[test]
    fn resolves_middle_and_scene_without_guessing() {
        let mut s = example();
        assert_eq!(s.namespace(Some("S2"), Some("A"), None).as_deref(), Ok("SHOW-E01-S2-A"));
        assert!(s.namespace(Some("S2"), None, None).is_err());
        s.middle = Middle::ClipName { prefix: "shot_".into(), suffix: ".mov".into() };
        assert_eq!(s.namespace(Some("S2"), None, Some("shot_B.mov")).as_deref(), Ok("SHOW-E01-S2-B"));
        assert!(s.namespace(Some("S2"), None, Some("other.mov")).is_err());
        s.per_scene = false;
        s.middle = Middle::Typed { value: "A".into() };
        assert_eq!(s.namespace(None, None, None).as_deref(), Ok("SHOW-E01-A"));
    }

    #[test]
    fn inserts_without_renumbering_or_reusing_imported_codes() {
        let s = example();
        let ns = "SHOW-E01";
        let used: Vec<String> = vec!["SHOW-E01-0010".into(), "SHOW-E01-0015".into(), "SHOW-E01-0020".into()];
        let codes = s.allocate(ns, Some(&used[0]), Some(&used[2]), &used, 2).unwrap();
        assert_eq!(codes, ["SHOW-E01-0013", "SHOW-E01-0017"]);
        let mut with_nested = used.clone();
        with_nested.push("SHOW-E01-S2-0010".into());
        assert_eq!(s.allocate(ns, Some(&used[0]), Some(&used[2]), &with_nested, 2).unwrap(), codes);
        assert!(codes.iter().all(|c| !used.contains(c)));
        assert!(codes[0] < codes[1]);
        assert_eq!(s.allocate(ns, Some(&used[0]), Some(&used[2]), &used, 1).unwrap().len(), 1);
        assert!(s.allocate(ns, Some("SHOW-E01-0010"), Some("SHOW-E01-0011"), &[], 1).is_err());
        assert!(s.allocate(ns, None, None, &[used[0].clone(), used[0].clone()], 1).is_err());
        assert_eq!(s.allocate(ns, Some(&used[2]), None, &used, 1).unwrap(), ["SHOW-E01-0030"]);
    }

    #[test]
    fn limited_writer_refuses_over_budget_before_writing() {
        let mut out = LimitedWriter { inner: Vec::new(), remaining: 3 };
        out.write_all(b"ab").unwrap();
        assert!(out.write_all(b"cd").is_err());
        assert_eq!(out.inner, b"ab");
        out.write_all(b"c").unwrap();
        assert_eq!(out.inner, b"abc");
    }

    #[test]
    fn inventory_budget_checks_all_entries_without_truncation() {
        assert!(inventory_fits(2, [Some(2), Some(3)].into_iter(), 2, 5));
        assert!(!inventory_fits(3, [Some(1), Some(1), Some(1)].into_iter(), 2, 5));
        assert!(!inventory_fits(2, [Some(3), Some(3)].into_iter(), 2, 5));
        assert!(!inventory_fits(2, [Some(usize::MAX), Some(1)].into_iter(), 2, usize::MAX));
        assert!(!inventory_fits(1, [None].into_iter(), 2, 5));
    }

    #[test]
    fn allocation_budget_accounts_for_namespace_and_overflow() {
        assert_eq!(allocation_bytes(4, 2), Some(64 + 4 + (4 + 24) * 2));
        assert!(allocation_bytes(usize::MAX, 1).is_none());
        assert!(allocation_bytes(1, usize::MAX).is_none());
        assert!(allocation_bytes(16, 3).is_some_and(|bytes| bytes < MAX_ALLOCATION_BYTES));
        assert!(allocation_bytes(MAX_ALLOCATION_BYTES, 1).is_some_and(|bytes| bytes > MAX_ALLOCATION_BYTES));
    }

    #[test]
    fn registered_scheme_commands_roundtrip() {
        let mut session = Session::default();
        let scheme = serde_json::to_value(example()).unwrap();
        let encoded = session.execute("shotCodes.encodeScheme", json!({"scheme": scheme})).unwrap();
        let decoded = session.execute("shotCodes.decodeScheme", json!({"json": encoded["json"]})).unwrap();
        assert_eq!(decoded, scheme);
        assert!(session.execute("shotCodes.decodeScheme", json!({"json": "{}"})).is_err());
    }

    #[test]
    fn commands_reject_unreadable_scheme_and_nonstring_bounds() {
        let mut session = Session::default();
        let mut s = example();
        s.project = "A".repeat(MAX_SCHEME_BYTES);
        let oversized = serde_json::to_value(&s).unwrap();
        assert!(session.execute("shotCodes.encodeScheme", json!({"scheme": oversized})).is_err());
        let compact = serde_json::to_string(&s).unwrap();
        assert!(session.execute("shotCodes.decodeScheme", json!({"json": compact})).is_err());

        s = example();
        s.per_scene = false;
        s.middle = Middle::None;
        let args = json!({"scheme": s, "used": [], "count": 1, "left": null});
        assert!(session.execute("shotCodes.allocate", args.clone()).is_ok());
        for key in ["left", "right", "scene", "previous", "clipName"] {
            let mut invalid = args.clone();
            invalid[key] = json!(42);
            assert!(session.execute("shotCodes.allocate", invalid).is_err());
        }
    }

    #[test]
    fn settings_roundtrip_and_invalid_options() {
        let mut s = example();
        let bytes = serde_json::to_vec(&s).unwrap();
        let loaded: Scheme = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(loaded.namespace(Some("S"), Some("A"), None).unwrap(), "SHOW-E01-S-A");
        s.step = 0;
        assert!(s.validate().is_err());
        s.step = 10;
        s.padding = 0;
        assert!(s.validate().is_err());
    }
}
