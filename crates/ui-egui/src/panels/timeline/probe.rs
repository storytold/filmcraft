//! The control channel's timeline queries (`ui.timeline.hit`, `ui.timeline.locate`) over the last
//! shown pass's rows, axis and edge zones, and the runtime's answer to what a press would grab.

use craft::timeline::ui::clips::{CLIP, CLIP_END, CLIP_START};
use craft::timeline::ui::edge_trim;
use craft::timeline::ui::ruler::{SCRUB, WORK_BAR, WORK_END, WORK_START};
use craft::timeline::{ClipEdge, TrimKind};
use craft::ui::runtime::pointer::{press_winner_at, shapes_at};
use egui::Pos2;
use filmcraft_project::ClipId;
use serde_json::{Value, json};

use crate::FilmcraftApp;

/// The protocol's name of a trim kind; `None` for the kinds a press at an edge never starts.
fn kind_name(kind: TrimKind) -> Option<&'static str> {
    match kind {
        TrimKind::Trim => Some("trim"),
        TrimKind::Ripple => Some("ripple"),
        TrimKind::Roll => Some("roll"),
        TrimKind::Stretch => Some("rateStretch"),
        TrimKind::Remix => Some("remix"),
        _ => None,
    }
}

fn edge_name(edge: ClipEdge) -> &'static str {
    match edge {
        ClipEdge::In => "In",
        ClipEdge::Out => "Out",
    }
}

/// What the Timeline shows at `pos` for `ui.timeline.hit`: the part the runtime says a press
/// there would win, named in the protocol's kinds, with `kind` the trim a press of the current
/// tool with `mods` starts at a clip's edge (null when it would not trim). Before the first
/// shown pass, and off the shown parts and rows, it answers `none`.
// PLAN: the `transition` and `volume` kinds need the part keys of `TransitionSpans` and of the
// value line, which the framework does not export; until it does, a press on them answers as the
// clip or empty space under it.
pub(crate) fn hit_json(app: &FilmcraftApp, ctx: &egui::Context, pos: Pos2, mods: egui::Modifiers) -> Value {
    let none = json!({"hit": "none"});
    let (Some(axis), Some(zones), Some(seq)) = (app.tl.axis.as_ref(), app.tl.zones.as_ref(), app.session.active_sequence()) else { return none };
    let winner = press_winner_at(ctx, pos).and_then(|(_, part)| part);
    // The protocol has no marker kind: as production's probe, it answers the ruler's part under a marker flag that
    // stands over it, the strongest first (an end of the work area, its bar, the scrub strip).
    let clip_part = |key| key == CLIP || key == CLIP_START || key == CLIP_END;
    let under = || shapes_at(ctx, pos).into_iter().filter_map(|(_, part)| part).collect::<Vec<_>>();
    let winner = match winner {
        Some(part) if !clip_part(part.key) && ![SCRUB, WORK_BAR, WORK_START, WORK_END].contains(&part.key) => {
            let under = under();
            [WORK_START, WORK_END, WORK_BAR, SCRUB].into_iter().find_map(|key| under.iter().copied().find(|p| p.key == key)).or(Some(part))
        }
        other => other,
    };
    if let Some(part) = winner {
        if part.key == SCRUB {
            return json!({"hit": "ruler"});
        }
        if part.key == WORK_BAR {
            return json!({"hit": "workArea", "edge": Value::Null});
        }
        if part.key == WORK_START {
            return json!({"hit": "workArea", "edge": edge_name(ClipEdge::In)});
        }
        if part.key == WORK_END {
            return json!({"hit": "workArea", "edge": edge_name(ClipEdge::Out)});
        }
    }
    // the part of a row inside its pane: one scrolled up under the ruler is not over the point there
    let row = app.tl.rows.iter().find(|r| r.visible.min.y <= pos.y && pos.y < r.visible.max.y && pos.x >= r.lane_left);
    let time = row.map(|r| axis.tick_at(pos.x, r.lane_left));
    let clip = winner.filter(|p| p.key == CLIP || p.key == CLIP_START || p.key == CLIP_END).and_then(|p| Some((p.key, ClipId(p.index?))));
    let Some((key, clip)) = clip else {
        return match (row, time) {
            (Some(row), Some(time)) => json!({"hit": "empty", "track": row.track.0, "time": time.0}),
            _ => none,
        };
    };
    let Some((tid, it)) = seq.find_item(clip) else { return none };
    let Some(track) = seq.track(tid) else { return none };
    let edge = if key == CLIP_START {
        Some(ClipEdge::In)
    } else if key == CLIP_END {
        Some(ClipEdge::Out)
    } else {
        None
    };
    let kind = edge.and_then(|edge| {
        let (at, has_partner) = match edge {
            ClipEdge::In => (it.start, track.items.iter().any(|o| o.id != it.id && o.end() == it.start)),
            ClipEdge::Out => (it.end(), track.items.iter().any(|o| o.id != it.id && o.start == it.end())),
        };
        let left = row.map_or(0.0, |r| r.lane_left);
        let distance = (pos.x - axis.x_of(at, left)).abs();
        // PLAN: assumed `fn timeline_tool(Tool) -> TimelineTool` (timeline-w9, `pub(super)`), the one tool mapping.
        let tool = super::timeline_tool(app.ui.tool);
        let no_modifier = app.session.prefs.trim.selection_tool_roll_ripple;
        edge_trim(tool, mods.command, mods.shift, no_modifier, distance, has_partner, zones)
    });
    json!({
        "hit": "clip",
        "track": tid.0,
        "clip": clip.0,
        "edge": edge.map(edge_name),
        "kind": kind.and_then(kind_name),
        "time": time.map(|t| t.0),
    })
}

/// Screen point of a clip (centre, or its in/out edge).
pub(crate) fn locate(app: &FilmcraftApp, clip: u64, edge: Option<&str>) -> Option<(f32, f32)> {
    let axis = app.tl.axis.as_ref()?;
    // 2 points inside the edge, as production answered
    let inset = 2.0;
    let seq = app.session.active_sequence()?;
    let (tid, it) = seq.find_item(ClipId(clip))?;
    let row = app.tl.rows.iter().find(|r| r.track.0 == tid.0)?;
    let left = row.lane_left;
    let x = match edge {
        Some("in") => axis.x_of(it.start, left) + inset,
        Some("out") => axis.x_of(it.end(), left) - inset,
        _ => (axis.x_of(it.start, left) + axis.x_of(it.end(), left)) / 2.0,
    };
    Some((x, row.rect.center().y))
}
