//! The Properties panel edits the selected caption (#1846): an imported SRT caption picked in the
//! timeline shows its text and in/out times there, and editing the text changes the caption.

use crate::support::{Drive, Launch, builder, demo_session, driver};
use serde_json::{Value, json};

driver!(Driver);

impl Driver {
    fn ids(&mut self, prefix: &str) -> Vec<String> {
        self.frames(2);
        let v = self.ok("ui.elements", json!({"prefix": prefix}));
        v.as_array().expect("elements").iter().filter_map(|e| e["id"].as_str().map(str::to_string)).collect()
    }
    fn captions(&mut self) -> Vec<Value> {
        let r = self.exec("captions.list", json!({}));
        r["tracks"][0]["captions"].as_array().expect("captions").clone()
    }
}

#[test]
fn properties_panel_edits_the_selected_caption() {
    let dir = std::env::temp_dir().join(format!("filmcraft-caption-props-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let srt = dir.join("two.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,500\nFirst line\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond line\n").expect("write srt");

    let mut d = Driver::open(demo_session(), builder());
    d.exec("captions.import", json!({"path": srt.to_string_lossy()}));
    let caps = d.captions();
    assert_eq!(caps.len(), 2, "{caps:?}");
    let first = caps[0]["id"].as_u64().expect("caption id");

    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.ok("ui.click", json!({"id": format!("timeline.caption.{first}")}));
    d.frames(3);
    assert_eq!(d.harness.state().session.state.caption_selection.iter().map(|c| c.0).collect::<Vec<_>>(), vec![first]);
    let shown = d.ids("properties.caption.");
    for id in ["properties.caption.text", "properties.caption.in", "properties.caption.out"] {
        assert!(shown.iter().any(|s| s == id), "{id} missing from Properties: {shown:?}");
    }

    // the field holds the caption's text: typing at its end extends it
    d.ok("ui.click", json!({"id": "properties.caption.text"}));
    d.ok("ui.key", json!({"key": "End"}));
    d.ok("ui.type", json!({"text": " edited"}));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    let caps = d.captions();
    assert_eq!(caps[0]["text"], "First line edited", "Escape keeps the typed text: {caps:?}");
    assert_eq!(caps[1]["text"], "Second line", "{caps:?}");
    // Tab leaves the field keeping the text too
    d.ok("ui.click", json!({"id": "properties.caption.text"}));
    d.ok("ui.key", json!({"key": "End"}));
    d.ok("ui.type", json!({"text": " again"}));
    d.ok("ui.key", json!({"key": "Tab"}));
    d.frames(3);
    let caps = d.captions();
    assert_eq!(caps[0]["text"], "First line edited again", "{caps:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn caption_properties_edits_in_and_out_in_the_sequence_display_format() {
    for (display, in_label, out_label) in
        [("timecode", "00:00:02:04", "00:00:03:05"), ("frames", "52", "77"), ("feet35", "3+04", "4+13"), ("feet16", "1+12", "1+37")]
    {
        let mut d = Driver::open(demo_session(), builder());
        d.exec("sequence.settings", json!({"fps": 24, "dropFrame": false, "videoDisplay": display}));
        let rate = d.harness.state().session.sequence_rate();
        let tick = |frame| rate.tick_of(frame).0;
        let id = d.exec("captions.add", json!({"time": tick(24), "durationSeconds": 3, "text": "Title"}))["caption"].as_u64().unwrap();
        d.ok("ui.panel.show", json!({"panel": "Properties"}));
        d.click(&format!("timeline.caption.{id}"));
        let caption_in = "properties.caption.in";
        let caption_out = "properties.caption.out";
        let saved_span = |d: &mut Driver| {
            let captions = d.captions();
            let caption = captions.iter().find(|caption| caption["id"].as_u64() == Some(id)).expect("selected caption");
            (caption["start"].as_i64().unwrap(), caption["end"].as_i64().unwrap())
        };
        let undo_count = |d: &mut Driver| d.exec("history.list", json!({}))["undo"].as_array().unwrap().len();
        let edit = |d: &mut Driver, field: &str, text: &str, key: &str| {
            d.click(field);
            d.ok("ui.key", json!({"key": "A", "command": true}));
            d.ok("ui.type", json!({"text": text}));
            d.ok("ui.key", json!({"key": key}));
            d.frames(3);
        };

        let before = undo_count(&mut d);
        assert_eq!(saved_span(&mut d), (tick(24), tick(96)));
        edit(&mut d, caption_in, in_label, "Enter");
        assert_eq!(saved_span(&mut d), (tick(52), tick(96)), "{display}: In preserves Out");
        edit(&mut d, caption_out, out_label, "Enter");
        assert_eq!(saved_span(&mut d), (tick(52), tick(77)), "{display}: Out preserves In");
        assert_eq!(undo_count(&mut d), before + 2);

        if display == "feet16" {
            edit(&mut d, caption_out, "2+16", "Escape");
            assert_eq!(saved_span(&mut d), (tick(52), tick(77)), "Escape cancels the timing draft");
            assert_eq!(undo_count(&mut d), before + 2);
            edit(&mut d, caption_out, in_label, "Enter");
            assert_eq!(saved_span(&mut d), (tick(52), tick(77)), "an empty range is rejected");
            assert_eq!(undo_count(&mut d), before + 2);
        }

        d.ok("ui.panel.close", json!({"panel": "Properties"}));
        d.ok("ui.panel.show", json!({"panel": "Properties"}));
        d.frames(3);
        for (field, label) in [(caption_in, in_label), (caption_out, out_label)] {
            let elements = d.ok("ui.elements", json!({"prefix": field}));
            let edge = elements.as_array().unwrap().iter().find(|element| element["id"].as_str() == Some(field)).expect("Properties timing field");
            assert_eq!(edge["value"].as_str(), Some(label), "{display}: reopened {field}");
        }

        d.exec("edit.undo", json!({}));
        assert_eq!(saved_span(&mut d), (tick(52), tick(96)), "{display}: first Undo restores only Out");
        d.exec("edit.undo", json!({}));
        assert_eq!(saved_span(&mut d), (tick(24), tick(96)), "{display}: second Undo restores In");
    }
}
