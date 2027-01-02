//! Carrying an edit into a stored record without losing what the reader doesn't read.
//!
//! A stored record can hold fields this build ignores, and can leave out or spell differently the
//! ones it knows. `merge` applies the change between two typed encodings to the stored JSON, so a
//! value the user didn't touch stays as it was stored. It is best effort: what it can't match up
//! is taken from the edit. Callers check that the result reads back as the edit
//! ([`super::editor`]) and otherwise store the edit itself, as saving a standard project does.
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// `raw` with the change from `old` to `new` applied.
pub(super) fn merge(raw: &Value, old: &Value, new: &Value) -> Value {
    if old == new {
        return raw.clone();
    }
    match (raw, old, new) {
        (Value::Object(raw), Value::Object(old), Value::Object(new)) => Value::Object(merge_fields(raw, old, new)),
        (Value::Array(raw), Value::Array(old), Value::Array(new)) => match (by_id(raw), by_id(old)) {
            (Some(raw), Some(old)) => Value::Array(new.iter().map(|v| merge_element(&raw, &old, v)).collect()),
            _ => Value::Array(new.clone()),
        },
        _ => new.clone(),
    }
}

fn merge_fields(raw: &Map<String, Value>, old: &Map<String, Value>, new: &Map<String, Value>) -> Map<String, Value> {
    let mut merged = Map::new();
    for (key, stored) in raw {
        match (old.get(key), new.get(key)) {
            (Some(old), Some(new)) => merged.insert(key.clone(), merge(stored, old, new)),
            (Some(_), None) => None, // the edit removed it
            (None, new) => merged.insert(key.clone(), new.unwrap_or(stored).clone()),
        };
    }
    for (key, value) in new {
        // A default the record leaves out stays out until it changes.
        if !raw.contains_key(key) && old.get(key) != Some(value) {
            merged.insert(key.clone(), value.clone());
        }
    }
    merged
}

fn merge_element(raw: &BTreeMap<u64, &Value>, old: &BTreeMap<u64, &Value>, new: &Value) -> Value {
    let pair = id(new).and_then(|id| raw.get(&id).zip(old.get(&id)));
    pair.map_or_else(|| new.clone(), |(raw, old)| merge(raw, old, new))
}

fn id(value: &Value) -> Option<u64> {
    value.get("id").and_then(Value::as_u64)
}

/// The elements by id, when every one has an id of its own.
fn by_id(list: &[Value]) -> Option<BTreeMap<u64, &Value>> {
    let map: BTreeMap<_, _> = list.iter().map(|v| Some((id(v)?, v))).collect::<Option<_>>()?;
    (map.len() == list.len()).then_some(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_edit_keeps_what_the_reader_skipped_and_takes_the_rest() {
        let raw = json!({"id":1, "name":"Cut", "ext":7, "legacy":1, "gone":2, "clips":[{"id":3,"ext":[8]},{"id":4,"ext":9}]});
        let old = json!({"id":1, "name":"Cut", "mute":false, "gone":2, "clips":[{"id":3,"len":5},{"id":4,"len":5}]});
        let new = json!({"id":1, "name":"New", "mute":false, "solo":true, "clips":[{"id":4,"len":6},{"id":5,"len":7},{"id":3,"len":5}]});
        assert_eq!(
            merge(&raw, &old, &new),
            json!({"id":1, "name":"New", "ext":7, "legacy":1, "solo":true, "clips":[{"id":4,"len":6,"ext":9},{"id":5,"len":7},{"id":3,"ext":[8]}]})
        );
    }

    #[test]
    fn a_list_whose_elements_cannot_be_told_apart_is_taken_from_the_edit() {
        for (raw, old) in [
            (json!([{"fx":"blur","ext":1},{"fx":"blur"}]), json!([{"fx":"blur"},{"fx":"blur"}])),
            (json!([{"id":1,"ext":1},{"id":1}]), json!([{"id":1},{"id":1}])),
        ] {
            let mut new = old.clone();
            new[0]["on"] = json!(true);
            assert_eq!(merge(&raw, &old, &new), new);
            assert_eq!(merge(&raw, &old, &old), raw, "nothing changed");
        }
    }
}
