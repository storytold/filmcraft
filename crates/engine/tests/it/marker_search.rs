//! Project-wide marker search: `markers.find`, `markers.goTo` and Edit ▸ Find's Markers scope
//! reach the markers of every sequence, media item and timeline clip, before and after the
//! project is saved and reopened.

use std::collections::BTreeSet;

use filmcraft_engine::Session;
use filmcraft_project::{ClipId, ItemId, Marker, MarkerId};
use filmcraft_time::Tick;
use serde_json::{Value, json};

struct Fixture {
    a: ItemId,
    b: ItemId,
    bars: ItemId,
    clip: ClipId,
    /// "Fix colour" (comment "too warm", Red) in sequence A.
    fix_colour: u64,
    /// "Music in" (comment "", Green) in sequence A.
    music: u64,
    /// "Pickup" (comment "fix the audio pop", Red) in sequence B.
    pickup: u64,
    /// "Slate" (comment "fix sync", #123456) on the bars media.
    slate: u64,
    /// "Clip note" (a web link marker) on the bars clip in sequence B.
    clip_note: u64,
}

fn added(r: Value) -> u64 {
    r["marker"].as_u64().unwrap_or_else(|| panic!("no marker in {r}"))
}

fn sequence(s: &mut Session, name: &str) -> ItemId {
    s.execute("file.newSequence", json!({"name": name})).unwrap();
    s.state.active_sequence.unwrap()
}

fn fixture(s: &mut Session) -> Fixture {
    let a = sequence(s, "Edit A");
    let fix_colour = added(s.execute("markers.add", json!({"frame": 10, "name": "Fix colour", "comment": "too warm", "color": "Red"})).unwrap());
    let music = added(s.execute("markers.add", json!({"frame": 40, "name": "Music in", "color": "Green"})).unwrap());
    let b = sequence(s, "Edit B");
    let pickup = added(s.execute("markers.add", json!({"frame": 30, "name": "Pickup", "comment": "fix the audio pop", "color": "Red"})).unwrap());
    let bars = ItemId(s.execute("file.newBarsAndTone", json!({"seconds": 10.0})).unwrap()["item"].as_u64().unwrap());
    s.execute("source.open", json!({"item": bars.0})).unwrap();
    let rate = s.project.item(bars).unwrap().frame_rate();
    let slate = added(
        s.execute("markers.add", json!({"target": "source", "time": rate.tick_of(48).0, "name": "Slate", "comment": "fix sync", "color": "#123456"})).unwrap(),
    );
    s.execute("timeline.place", json!({"item": bars.0, "track": "V1", "seconds": 2.0})).unwrap();
    let clip = s.project.sequence(b).unwrap().video_tracks[0].items[0].id;
    // A marker on the clip itself, as interchange import makes them (media time, inside the clip).
    let clip_note = s
        .edit("Add Clip Marker", |p, _| {
            let id = MarkerId(p.alloc_id());
            let (_, it) = p.sequence_mut(b).and_then(|q| q.find_item_mut(clip)).ok_or_else(|| filmcraft_engine::EngineError::Other("no clip".into()))?;
            let start = it.source_in + rate.tick_of(24);
            it.markers.push(Marker {
                url: String::new(),
                author: String::new(),
                custom_color: None,
                id,
                start,
                duration: Tick::ZERO,
                name: "Clip note".into(),
                comment: String::new(),
                kind: filmcraft_project::MarkerKind::WebLink,
                color: filmcraft_project::Label::Blue,
                script: None,
            });
            Ok(id.0)
        })
        .unwrap();
    Fixture { a, b, bars, clip, fix_colour, music, pickup, slate, clip_note }
}

fn found(s: &mut Session, params: Value) -> Vec<Value> {
    s.execute("markers.find", params).unwrap()["markers"].as_array().cloned().unwrap_or_default()
}

fn ids(hits: &[Value]) -> BTreeSet<u64> {
    hits.iter().map(|h| h["marker"].as_u64().unwrap()).collect()
}

fn hit(hits: &[Value], marker: u64) -> Value {
    hits.iter().find(|h| h["marker"] == marker).cloned().unwrap_or_else(|| panic!("marker {marker} not found"))
}

fn go_to(s: &mut Session, h: &Value) -> Value {
    let mut p = h["owner"].clone();
    p["marker"] = h["marker"].clone();
    s.execute("markers.goTo", p).unwrap()
}

/// Searches by name, comment and colour across sequences, the media item and the clip, and goes
/// to each kind of owner.
fn check(s: &mut Session, f: &Fixture) {
    let all = found(s, json!({}));
    assert_eq!(ids(&all), BTreeSet::from([f.fix_colour, f.music, f.pickup, f.slate, f.clip_note]), "no filter lists every marker of the project");

    assert_eq!(ids(&found(s, json!({"text": "FIX"}))), BTreeSet::from([f.fix_colour, f.pickup, f.slate]), "name or comment, any case");
    assert_eq!(ids(&found(s, json!({"text": "fix", "in": "name"}))), BTreeSet::from([f.fix_colour]));
    assert_eq!(ids(&found(s, json!({"text": "fix", "in": "comment"}))), BTreeSet::from([f.pickup, f.slate]));
    assert!(found(s, json!({"text": "FIX", "caseSensitive": true})).is_empty());
    assert_eq!(ids(&found(s, json!({"color": "red"}))), BTreeSet::from([f.fix_colour, f.pickup]), "one colour, both sequences");
    assert_eq!(ids(&found(s, json!({"color": "#123456"}))), BTreeSet::from([f.slate]), "a custom colour matches exactly");
    assert_eq!(ids(&found(s, json!({"text": "fix", "color": "Red", "in": "comment"}))), BTreeSet::from([f.pickup]), "every filter applies");
    assert_eq!(ids(&found(s, json!({"kind": "webLink"}))), BTreeSet::from([f.clip_note]), "one kind");
    // a result's kind is the filter's spelling: passed back, it finds that marker again
    for h in &all {
        assert!(ids(&found(s, json!({"kind": h["kind"]}))).contains(&h["marker"].as_u64().unwrap()), "{h}");
    }
    assert!(s.execute("markers.find", json!({"in": "author"})).is_err());
    assert!(s.execute("markers.find", json!({"color": "no such colour"})).is_err());

    // a sequence marker: its sequence becomes the open one, the playhead on the marker
    let start = |q: ItemId, m: u64, s: &Session| s.project.sequence(q).unwrap().markers.iter().find(|x| x.id.0 == m).unwrap().start;
    for (q, m) in [(f.a, f.fix_colour), (f.b, f.pickup), (f.a, f.music)] {
        go_to(s, &hit(&all, m));
        assert_eq!(s.state.active_sequence, Some(q));
        assert_eq!(s.playhead(), start(q, m, s));
    }

    // a media item's marker: the Source monitor shows the item at the marker
    s.execute("sequence.open", json!({"item": f.a.0})).unwrap();
    if s.state.source_item.is_some() {
        s.execute("source.close", json!({})).unwrap();
    }
    let h = hit(&all, f.slate);
    assert_eq!(h["owner"], json!({"target": "source", "item": f.bars.0}));
    go_to(s, &h);
    let media = s.project.item(f.bars).unwrap().as_media().unwrap();
    assert_eq!(s.state.source_item, Some(f.bars));
    assert_eq!(s.state.source_playhead, media.markers.iter().find(|m| m.id.0 == f.slate).unwrap().start);
    assert_eq!(s.state.active_sequence, Some(f.a), "going to a source marker leaves the Timeline alone");

    // a clip's marker (media time): the sequence opens where the clip shows it
    let h = hit(&all, f.clip_note);
    assert_eq!(h["owner"], json!({"target": "clip", "sequence": f.b.0, "clip": f.clip.0}));
    // the clip is shown by the name of the media it plays
    assert_eq!(h["clipName"], json!(s.project.item(f.bars).unwrap().name), "the clip's name comes with the hit");
    go_to(s, &h);
    let (_, it) = s.project.sequence(f.b).unwrap().find_item(f.clip).unwrap();
    let note = it.markers.iter().find(|m| m.id.0 == f.clip_note).unwrap();
    assert_eq!(s.state.active_sequence, Some(f.b));
    assert!(s.playhead() > it.start && s.playhead() < it.end(), "inside the clip, not at its start");
    assert_eq!(s.playhead() - it.start, note.start - it.source_in, "the clip shows the marker's media frame there");

    // a marker that the owner does not have is refused
    assert!(s.execute("markers.goTo", json!({"target": "program", "sequence": f.b.0, "marker": f.fix_colour})).is_err());
    assert!(s.execute("markers.goTo", json!({"target": "source", "item": f.bars.0, "marker": f.pickup})).is_err());
}

#[test]
fn markers_are_found_and_reached_across_the_project_before_and_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("markers.fcproj");
    let mut s = Session::default();
    let f = fixture(&mut s);
    check(&mut s, &f);
    let before = found(&mut s, json!({}));

    s.execute("file.saveAs", json!({"path": path.to_string_lossy()})).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(found(&mut t, json!({})), before, "the same markers and owners after reopening");
    check(&mut t, &f);
}

#[test]
fn edit_find_in_markers_goes_to_each_match_in_turn() {
    let mut s = Session::default();
    let f = fixture(&mut s);
    let first = s.execute("edit.find", json!({"scope": "markers", "text": "fix"})).unwrap();
    let matches = first["matches"].as_u64().unwrap();
    assert_eq!(matches, 3);
    let mut seen = BTreeSet::from([first["marker"].as_u64().unwrap()]);
    let mut owners = BTreeSet::from([first["owner"].to_string()]);
    for _ in 1..matches {
        let r = s.execute("edit.findNext", json!({})).unwrap();
        seen.insert(r["marker"].as_u64().unwrap());
        owners.insert(r["owner"].to_string());
    }
    assert_eq!(seen, BTreeSet::from([f.fix_colour, f.pickup, f.slate]), "Find Next visits every match once");
    assert!(owners.len() > 2, "the matches are in both sequences and the media item");
    let wrapped = s.execute("edit.findNext", json!({})).unwrap();
    assert_eq!(wrapped["marker"], first["marker"], "and then starts again");

    // a colour alone is a search
    let red = s.execute("edit.find", json!({"scope": "markers", "color": "Red"})).unwrap();
    assert_eq!(red["matches"], 2);
    assert!(s.execute("edit.find", json!({"scope": "markers"})).is_err(), "no text, colour or kind");
    assert!(s.execute("edit.find", json!({"scope": "markers", "text": "fix", "in": "clips"})).is_err());
}

#[test]
fn edit_find_in_markers_refuses_rows_and_operators_it_would_ignore() {
    let mut s = Session::default();
    let f = fixture(&mut s);
    let rows = json!([{"column": "Name", "operator": "contains", "text": "fix"}, {"column": "Name", "operator": "contains", "text": "pop"}]);
    assert!(s.execute("edit.find", json!({"scope": "markers", "rows": rows, "matchAll": true})).is_err(), "two texts, one would be ignored");
    assert!(s.execute("edit.find", json!({"scope": "markers", "operator": "doesNotContain", "text": "fix"})).is_err(), "not a contains search");
    // a second row left empty, as the dialog sends, is still one search
    let rows = json!([{"column": "Name", "operator": "contains", "text": "pickup"}, {"column": "Name", "operator": "contains", "text": ""}]);
    assert_eq!(s.execute("edit.find", json!({"scope": "markers", "rows": rows})).unwrap()["marker"], f.pickup);
}

#[test]
fn find_next_moves_past_a_marker_it_cannot_go_to() {
    let mut s = Session::default();
    let f = fixture(&mut s);
    // a clip marker whose media frame the clip doesn't use (trimmed away), so going to it fails
    let hidden = s
        .edit("Add Clip Marker", |p, _| {
            let id = MarkerId(p.alloc_id());
            let (_, it) = p.sequence_mut(f.b).and_then(|q| q.find_item_mut(f.clip)).ok_or_else(|| filmcraft_engine::EngineError::Other("no clip".into()))?;
            let mut m = it.markers[0].clone();
            m.id = id;
            m.start = it.source_out() + Tick(1);
            m.name = "Fix later".into();
            it.markers.push(m);
            Ok(id.0)
        })
        .unwrap();
    assert!(s.execute("markers.goTo", json!({"target": "clip", "sequence": f.b.0, "clip": f.clip.0, "marker": hidden})).is_err());

    let mut reached = vec![s.execute("edit.find", json!({"scope": "markers", "text": "fix", "in": "name"})).unwrap()["marker"].as_u64().unwrap()];
    let mut failures = 0;
    // two matches: "Fix colour", then the hidden one
    for _ in 0..2 {
        match s.execute("edit.findNext", json!({})) {
            Ok(r) => reached.push(r["marker"].as_u64().unwrap()),
            Err(_) => failures += 1,
        }
    }
    assert_eq!(failures, 1, "the marker that can't be shown fails once, then Find Next moves on");
    assert_eq!(reached, vec![f.fix_colour, f.fix_colour], "and wraps back to the first match");
}
