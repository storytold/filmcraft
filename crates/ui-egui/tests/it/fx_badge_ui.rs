//! The fx badge of a Timeline clip: letters on a plate of their own, drawn as off while every effect it stands for is
//! switched off.

use crate::support::{Drive, Launch, driver, egui_rect, painted_rects};
use serde_json::json;

driver! {
    Driver;
    fn after_ok(&mut self) {
        self.frames(2);
    }
}

/// What the badge of one clip is painted as.
#[derive(Debug, PartialEq)]
struct Badge {
    /// The opaque plate around the letters, if there is one.
    plate: Option<egui::Color32>,
    /// A line is drawn across the badge.
    struck: bool,
}

fn badge(d: &mut Driver, clip: u64) -> Badge {
    let body = egui_rect(d.element_rect(&format!("timeline.clip.{clip}")).expect("the clip shows"));
    let letters = d
        .harness
        .output()
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "fx" => {
                let r = egui::Rect::from_min_size(t.pos, t.galley.size());
                body.contains(r.center()).then_some(r)
            }
            _ => None,
        })
        .expect("the clip has an fx badge");
    // a plate surrounds the letters and is far narrower than the clip, so it is not the clip's own fill
    let small = |r: egui::Rect| r.expand(1.0).contains_rect(letters) && r.width() < 2.0 * letters.width() + 8.0;
    let plate = painted_rects(&d.harness).into_iter().rfind(|(r, _)| r.fill.is_opaque() && small(r.rect)).map(|(r, _)| r.fill);
    let across = |a: egui::Pos2, b: egui::Pos2| small(egui::Rect::from_two_pos(a, b).expand2(egui::vec2(0.0, 1.0)));
    let struck = d.harness.output().shapes.iter().any(|s| match &s.shape {
        egui::Shape::LineSegment { points: [a, b], .. } => across(*a, *b),
        egui::Shape::Path(p) => matches!(p.points.as_slice(), [a, b] if across(*a, *b)),
        _ => false,
    });
    Badge { plate, struck }
}

#[test]
fn the_fx_badge_has_a_plate_and_shows_when_its_effects_are_switched_off() {
    let mut d = Driver::demo();
    let item = d.harness.state().session.active_sequence().unwrap().video_tracks[0].items[0].clone();
    let clip = item.id.0;
    d.ok("engine.execute", json!({"command": "effects.apply", "params": {"clips": [clip], "effect": "gaussian_blur"}}));
    let on = badge(&mut d, clip);
    assert!(on.plate.is_some(), "the letters stand on a plate of their own: {on:?}");
    assert!(!on.struck, "{on:?}");

    let blur = {
        let q = d.harness.state().session.active_sequence().unwrap();
        q.video_tracks[0].items[0].effects.iter().position(|e| e.effect == "gaussian_blur").unwrap()
    };
    d.ok("engine.execute", json!({"command": "effects.toggleEnabled", "params": {"clip": clip, "index": blur}}));
    let off = badge(&mut d, clip);
    assert!(off.struck, "a badge that is off is struck through: {off:?}");
    assert!(off.plate.is_some(), "it keeps a plate of its own: {off:?}");
    assert_ne!(off.plate, on.plate, "and its plate changes");

    d.ok("engine.execute", json!({"command": "edit.undo", "params": {}}));
    assert_eq!(badge(&mut d, clip), on, "switched on again, as before");
}
