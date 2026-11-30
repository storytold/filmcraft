//! The menu bar's menus lay their rows out like a native menu's: the label on the left edge, the
//! shortcut on the right one, every row as wide as the level so nothing floats in the middle.

use crate::support::{Drive, Launch, builder, demo_session, driver, with_snapshots};
use serde_json::json;

driver!(Driver);

impl Driver {
    fn demo() -> Self {
        Self::open(demo_session(), with_snapshots(builder()))
    }
}

#[test]
fn menu_rows_fill_the_level_and_put_their_shortcuts_on_the_right_edge() {
    let mut d = Driver::demo();
    d.click("menu.File");
    d.frames(3);
    let v = d.ok("ui.elements", json!({"prefix": "menu.file."}));
    let rows: Vec<_> = v
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| {
            let r = e["rect"].as_array()?;
            if r.len() != 4 {
                return None;
            }
            Some((e["id"].as_str()?.to_owned(), [r[0].as_f64()? as f32, r[1].as_f64()? as f32, r[2].as_f64()? as f32, r[3].as_f64()? as f32]))
        })
        .collect();
    assert!(rows.len() > 3, "the File menu has rows: {rows:?}");
    let left = rows.iter().map(|(_, r)| r[0]).fold(f32::INFINITY, f32::min);
    let right = rows.iter().map(|(_, r)| r[0] + r[2]).fold(f32::NEG_INFINITY, f32::max);
    for (id, r) in &rows {
        assert!((r[0] - left).abs() < 0.5, "{id} starts at the level's left edge: {r:?} vs {left}");
        assert!((r[0] + r[2] - right).abs() < 0.5, "{id} ends at the level's right edge: {r:?} vs {right}");
    }
}
