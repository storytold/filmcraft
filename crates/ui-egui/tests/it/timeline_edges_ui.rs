//! Headless UI tests of the Timeline's edges: tracks scrolled under the ruler or over the Mix row show a thin line at
//! that edge and only the slightest shade over the clips, and the zoom bar under the Mix row stays compact.

use crate::support::{Drive, Launch, driver};
use egui::{Rect, Shape};
use serde_json::json;

driver!(Driver);

fn rect(d: &mut Driver, id: &str) -> Rect {
    let [x, y, w, h] = d.expect_rect(id).map(|v| v as f32);
    Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

/// The rects of the last frame's shapes that `pick` keeps.
fn painted(d: &Driver, pick: impl Fn(&Shape) -> bool) -> Vec<Rect> {
    d.harness.output().shapes.iter().filter(|c| pick(&c.shape)).map(|c| c.shape.visual_bounding_rect()).collect()
}

/// A gradient from some opacity at one edge to clear, a shade laid over what is under it: its rect, and its strongest
/// opacity.
fn shade(shape: &Shape) -> Option<(Rect, u8)> {
    let Shape::Mesh(mesh) = shape else { return None };
    let alphas = || mesh.vertices.iter().map(|v| v.color.a());
    let strongest = alphas().max().filter(|alpha| *alpha > 0)?;
    (mesh.vertices.len() == 4 && alphas().any(|alpha| alpha == 0)).then(|| (shape.visual_bounding_rect(), strongest))
}

/// The bottom of the last audio row the pane shows: the Mix row starts there.
fn audio_pane_end(d: &mut Driver) -> f32 {
    let rows: Vec<String> = d.ids("timeline.track.A").into_iter().filter(|id| !id["timeline.track.".len()..].contains('.')).collect();
    rows.iter().map(|id| rect(d, id).bottom()).fold(f32::MIN, f32::max)
}

/// The video pane keeps V1 against the divider, so its upper tracks run under the ruler; the audio pane starts at A1,
/// so its lower tracks run over the Mix row. Each such edge shows a thin line across the pane, an edge with nothing
/// past it shows none, and the shade over the clips at a marked edge is short and faint.
#[test]
fn tracks_scrolled_past_a_pane_edge_show_a_thin_line_and_the_slightest_shade() {
    let mut d = Driver::demo();
    // Three more tracks of each kind, so both panes run past their room.
    d.ok("engine.execute", json!({"command": "sequence.addTracks", "params": {"video": 3, "audio": 3}}));
    d.frames(4);
    let tracks = rect(&mut d, "timeline.tracks");
    let (v1, a1) = (rect(&mut d, "timeline.track.V1"), rect(&mut d, "timeline.track.A1"));
    let audio_end = audio_pane_end(&mut d);

    let spans_panes = |r: &Rect| r.left() <= v1.left() + 1.0 && r.right() >= tracks.right() - 1.0;
    let spans = |r: &Rect| r.height() <= 2.0 && spans_panes(r);
    let lines: Vec<Rect> = painted(&d, |s| matches!(s, Shape::Rect(_))).into_iter().filter(spans).collect();
    let at = |y: f32| lines.iter().any(|r| r.top() - 1.0 <= y && y <= r.bottom() + 1.0);
    assert!(at(tracks.top()), "a thin line under the ruler, where tracks scroll under it: {lines:?}");
    assert!(at(audio_end), "a thin line over the Mix row at {audio_end}, where tracks scroll past it: {lines:?}");
    assert!(!at(a1.top()), "no line over A1 at {}: nothing is hidden above it: {lines:?}", a1.top());

    let shades: Vec<(Rect, u8)> = d.harness.output().shapes.iter().filter_map(|c| shade(&c.shape)).filter(|(r, _)| spans_panes(r)).collect();
    for edge in [tracks.top(), audio_end] {
        let at_edge = |r: &Rect| r.top() - 1.0 <= edge && edge <= r.bottom() + 1.0;
        assert!(shades.iter().any(|(r, _)| at_edge(r)), "a shade at the edge {edge}: {shades:?}");
    }
    let slight = |(r, alpha): &(Rect, u8)| r.height() < v1.height() / 6.0 && *alpha < u8::MAX / 3;
    assert!(shades.iter().all(slight), "the shades are short beside a track ({} pt) and faint: {shades:?}", v1.height());
}

/// The zoom bar under the Mix row stays a compact strip: thinner than the Mix row's volume field, and the Mix row and
/// the bar together take less height than one video track.
#[test]
fn the_zoom_bar_under_the_mix_row_stays_compact() {
    let mut d = Driver::demo();
    let bar = rect(&mut d, "timeline.zoomBar.track");
    let mix = rect(&mut d, "timeline.mix.volume");
    let v1 = rect(&mut d, "timeline.track.V1");
    let pane_end = audio_pane_end(&mut d);
    assert!(bar.top() >= mix.bottom(), "the bar lies under the Mix row: bar {bar:?}, Mix {mix:?}");
    assert!(bar.height() < mix.height(), "the bar is thinner than the Mix row's field: bar {bar:?}, Mix {mix:?}");
    let chrome = bar.bottom() - pane_end;
    assert!(chrome < v1.height(), "the Mix row and the bar take {chrome} pt, less than a video track ({})", v1.height());
}
