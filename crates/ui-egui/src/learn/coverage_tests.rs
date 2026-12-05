use std::collections::BTreeSet;

use super::coverage::{covered_by, excluded, inventory};
use super::lesson::{Session, load_all};

#[test]
fn everything_covers_inventory() {
    let inv = inventory();
    let lessons = load_all().unwrap();
    let everything: Vec<_> = lessons.iter().filter(|l| l.session == Session::Everything).collect();
    let mut accounted = covered_by(&everything, &inv);
    let excluded = excluded().unwrap();
    for (id, reason) in &excluded {
        assert!(inv.contains(id), "EXCLUDED.toml lists `{id}`, which is not in the inventory");
        assert!(!reason.trim().is_empty(), "EXCLUDED.toml: `{id}` has no reason");
    }
    accounted.extend(excluded.into_iter().map(|(id, _)| id));
    let missing: BTreeSet<_> = inv.difference(&accounted).collect();
    assert!(
        missing.is_empty(),
        "{} inventory ids are in no Everything lesson and not in EXCLUDED.toml:\n{}",
        missing.len(),
        missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn loader_accepts_no_lessons() {
    assert!(super::lesson::load(&[]).unwrap().is_empty());
}
