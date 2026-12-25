//! The top-level parameter keys a command takes, read from its params doc, so a key it doesn't
//! take can be reported instead of silently doing nothing (#4599).

use serde_json::Value;

/// The keys a params doc names, or `None` when the doc isn't only `{..}` objects joined by `|`,
/// optionally followed by a note in parentheses (prose, or an open `…` where a key would start,
/// such as `…settings params`): such a command isn't checked. A key is a quoted name followed by
/// `:` (or `?:`) at the object's top level; `"a|b":` names two, and `"a":x|"b":y` names both. A
/// `…` in a value's place (`"start":…`) stands for the value and keeps the doc checked.
pub fn doc_keys(doc: &str) -> Option<Vec<&str>> {
    let bytes = doc.as_bytes();
    let (mut keys, mut depth, mut objects, mut i) = (Vec::new(), 0usize, 0usize, 0usize);
    while let Some(&c) = bytes.get(i) {
        match c {
            b'"' if depth > 0 => {
                let end = i + 1 + doc.get(i + 1..)?.find('"')?;
                let name = doc.get(i + 1..end)?;
                let after = doc.get(end + 1..)?.trim_start();
                let after = after.strip_prefix('?').unwrap_or(after).trim_start();
                if depth == 1 && after.starts_with(':') && !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'|') {
                    for key in name.split('|').filter(|k| !k.is_empty()) {
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                }
                i = end;
            }
            // a note after the last object: `{..} (what the command does)`
            b'(' if depth == 0 && objects > 0 => return note_closes(doc.get(i..)?).then_some(keys),
            b'{' | b'[' | b'(' => {
                if depth == 0 {
                    if c != b'{' {
                        return None;
                    }
                    objects += 1;
                }
                depth += 1;
            }
            b'}' | b']' | b')' => depth = depth.checked_sub(1)?,
            _ if depth == 0 && c != b'|' && !c.is_ascii_whitespace() => return None,
            _ if depth == 1 && doc.get(i..).is_some_and(|rest| rest.starts_with('…')) && !doc.get(..i)?.trim_end().ends_with(':') => return None,
            _ => {}
        }
        i += 1;
    }
    (depth == 0 && objects > 0).then_some(keys)
}

/// Does `rest`, which starts with `(`, hold one balanced note and nothing after it?
fn note_closes(rest: &str) -> bool {
    let mut depth = 0usize;
    for (i, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return rest.get(i + 1..).is_some_and(|after| after.trim().is_empty());
                }
            }
            _ => {}
        }
    }
    false
}

/// Does a command whose doc names `doc` take `key`? Only the doc's own keys, and `wait`, which
/// frontends add to long commands. Nothing is inferred: a handler that also reads another
/// spelling (`clip` for `clips`, `frame` for `time`) names it in its doc with its own type, as
/// `"clips":[id]?|"clip":id?`.
fn takes(doc: &[&str], key: &str) -> bool {
    key == "wait" || doc.contains(&key)
}

/// The top-level keys of `params` that command `id` doesn't take, by its params doc. Empty for an
/// unknown command, a doc that isn't a plain list of keys, or params that aren't an object.
pub fn unknown_params(id: &str, params: &Value) -> Vec<String> {
    let (Some(spec), Some(obj)) = (crate::commands::find(id), params.as_object()) else { return Vec::new() };
    let Some(doc) = doc_keys(spec.params) else { return Vec::new() };
    obj.keys().filter(|k| !takes(&doc, k)).cloned().collect()
}

/// What a frontend says about [`unknown_params`]: the command still runs, and those keys do
/// nothing. A warning and not an error, because a command could still read a key its doc doesn't
/// name; returning it as an error from `Session::execute` instead is a one-line change.
pub fn unknown_params_warning(id: &str, params: &Value) -> Option<String> {
    let unknown = unknown_params(id, params);
    if unknown.is_empty() {
        return None;
    }
    let doc = crate::commands::find(id).and_then(|s| doc_keys(s.params)).unwrap_or_default();
    let list = unknown.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", ");
    let accepted = if doc.is_empty() { "no parameters".to_string() } else { doc.join(", ") };
    Some(format!("`{id}` ignores unknown parameter{} {list} (it takes {accepted})", if unknown.len() == 1 { "" } else { "s" }))
}
