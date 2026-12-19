//! Headless UI tests of the pictures on the Timeline's Edit Audio Between Frames switch. The switch shows the option it
//! is on, so its two options differ in the picture itself and not only in the lit plate. The real `FilmcraftApp` under
//! `egui_kittest` with the demo project; the tests read the shapes the app painted, with no GPU.
//!
//! With `FILMCRAFT_UI_SHOTS=<dir>` the test also renders the UI with wgpu and writes PNGs there.

use crate::support::{AppHarness, Drive, Launch, builder, demo_session, driver, egui_rect, save_shot, with_shots};
use serde_json::json;

/// The switches: the button's id and the command that sets its option.
const SWITCHES: [(&str, &str); 1] = [("timeline.toggle.audioBetweenFrames", "view.editAudioBetweenFrames")];

driver!(Driver);

/// What a picture is made of: each line, outline, word or image painted inside a button, as its points from the button's
/// corner in tenths of a point (an image also names its texture and the part of it shown). No colours and no plates: a
/// lit button differs from an unlit one in those anyway.
type Picture = Vec<String>;

/// The picture painted inside `within` in the last frame.
fn picture(h: &AppHarness, within: egui::Rect) -> Picture {
    fn walk(s: &egui::Shape, within: egui::Rect, out: &mut Picture) {
        let from_corner = |points: &[egui::Pos2]| -> Option<Vec<(i32, i32)>> {
            points
                .iter()
                .all(|p| within.contains(*p))
                .then(|| points.iter().map(|p| (((p.x - within.left()) * 10.0).round() as i32, ((p.y - within.top()) * 10.0).round() as i32)).collect())
        };
        match s {
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, within, out)),
            egui::Shape::LineSegment { points, .. } => out.extend(from_corner(points).map(|points| format!("line {points:?}"))),
            egui::Shape::Path(path) => out.extend(from_corner(&path.points).map(|points| format!("path {points:?}"))),
            egui::Shape::Mesh(mesh) => {
                let points: Vec<egui::Pos2> = mesh.vertices.iter().map(|v| v.pos).collect();
                let shown: Vec<egui::Pos2> = mesh.vertices.iter().map(|v| v.uv).collect();
                out.extend(from_corner(&points).map(|points| format!("image {:?} {shown:?} {points:?}", mesh.texture_id)));
            }
            // a word: where it stands and what it says
            egui::Shape::Text(text) => {
                let rect = text.visual_bounding_rect();
                out.extend(from_corner(&[rect.min, rect.max]).map(|points| format!("text {:?} {points:?}", text.galley.text())));
            }
            egui::Shape::Rect(rect) => {
                if let Some(brush) = &rect.brush {
                    out.extend(
                        from_corner(&[rect.rect.min, rect.rect.max]).map(|points| format!("image {:?} {:?} {points:?}", brush.fill_texture_id, brush.uv)),
                    );
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    h.output().shapes.iter().for_each(|c| walk(&c.shape, within, &mut out));
    out
}

impl Driver {
    fn demo() -> Self {
        let mut d = Self::open(demo_session(), with_shots(builder().with_size(egui::vec2(1600.0, 1100.0)).with_step_dt(1.0 / 60.0)));
        d.frames(3);
        d
    }

    /// The picture on the switch `button` with its option `on`.
    fn shown(&mut self, button: &str, command: &str, on: bool) -> Picture {
        self.exec(command, json!({"on": on}));
        self.frames(3);
        let within = egui_rect(self.expect_rect(button));
        picture(&self.harness, within)
    }
}

/// The switch paints a picture, a different one for each of its two options, and the first one again when the option
/// is set back.
#[test]
fn the_audio_between_frames_switch_shows_the_option_it_is_on() {
    let mut d = Driver::demo();
    for (on, shot) in [(true, "timeline-switches-on.png"), (false, "timeline-switches-off.png")] {
        for (_, command) in SWITCHES {
            d.exec(command, json!({"on": on}));
        }
        save_shot(&mut d, 3, shot);
    }
    for (button, command) in SWITCHES {
        let off = d.shown(button, command, false);
        let on = d.shown(button, command, true);
        assert!(!off.is_empty() && !on.is_empty(), "{button} paints a picture in both options: {off:?} / {on:?}");
        assert_ne!(off, on, "{button} shows a different picture for each option");
        assert_eq!(d.shown(button, command, false), off, "{button} shows the first picture again with the option set back");
    }
}
