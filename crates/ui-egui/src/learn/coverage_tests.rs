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
    // an id a lesson teaches comes out of EXCLUDED.toml, so the list stays the honest remainder
    let both: Vec<&str> = excluded.iter().map(|(id, _)| id.as_str()).filter(|id| accounted.contains(*id)).collect();
    assert!(
        both.is_empty(),
        "{} ids are covered by a lesson and still listed in EXCLUDED.toml:
{}",
        both.len(),
        both.join(
            "
"
        )
    );
    for l in &everything {
        let unknown: Vec<&String> = l.covers.iter().filter(|id| !inv.contains(*id)).collect();
        assert!(unknown.is_empty(), "{}: `covers` names ids that are not in the inventory: {unknown:?}", l.id);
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

/// Task 11 finished the Everything lessons: EXCLUDED.toml keeps only ids left out on purpose, each
/// with its own reason, never a placeholder that says a lesson is still to come.
#[test]
fn no_exclusion_is_a_pending_placeholder() {
    let pending: Vec<String> =
        excluded().unwrap().into_iter().filter(|(_, reason)| reason.to_ascii_lowercase().contains("pending")).map(|(id, _)| id).collect();
    assert!(pending.is_empty(), "EXCLUDED.toml still marks {} ids as pending a lesson: {pending:?}", pending.len());
}

#[test]
fn loader_accepts_no_lessons() {
    assert!(super::lesson::load(&[]).unwrap().is_empty());
}

#[test]
fn tool_targets_count_as_their_tool() {
    let src = r#"
        id = "t"
        session = "everything"
        title = "t"
        order = 1
        [[step]]
        target = "tools.Razor"
        text = "x"
        done = "next"
        [[step]]
        target = "tools.select.VerticalType"
        text = "x"
        done = "next"
    "#;
    let l = super::lesson::parse("t.toml", src).unwrap();
    let got = covered_by(&[&l], &inventory());
    assert!(got.contains("tool:razor") && got.contains("tool:verticaltype"), "{got:?}");
}
