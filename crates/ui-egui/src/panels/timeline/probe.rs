//! The control channel's timeline queries (`ui.timeline.hit`, `ui.timeline.locate`) over the last
//! shown pass's rows, axis and edge zones, and the runtime's answer to what a press would grab.

use craft::timeline::ui::clips::{CLIP, CLIP_END, CLIP_START};
use craft::timeline::ui::edge_trim;
use craft::timeline::ui::ruler::{SCRUB, WORK_BAR, WORK_END, WORK_START};
use craft::timeline::ui::transition::{TRANSITION, TRANSITION_CUT, TRANSITION_IN, TRANSITION_OUT};
use craft::timeline::ui::{LineOwner, line_part_owner};
use craft::timeline::{ClipEdge, TrimKind};
use craft::ui::runtime::pointer::{press_winner_at, shapes_at};
use egui::Pos2;
use filmcraft_project::ClipId;
use serde_json::{Value, json};

use super::clip_lane::lane_of;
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
/// tool with `mods` starts at a clip's edge (null when it would not trim), or `volume` on a clip's
/// volume line. A transition's span and its cut answer `transition`, with the edge its end zones resize.
/// Before the first shown pass, and off the shown parts and rows, it answers `none`.
pub(crate) fn hit_json(app: &FilmcraftApp, ctx: &egui::Context, pos: Pos2, mods: egui::Modifiers) -> Value {
    let none = json!({"hit": "none"});
    if !app.tl.lays_out(app.session.state.active_sequence) {
        return none;
    }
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
    if let (Some(part), Some(row)) = (winner, row)
        && [TRANSITION, TRANSITION_CUT, TRANSITION_IN, TRANSITION_OUT].contains(&part.key)
        && let Some(id) = part.index
    {
        let edge = if part.key == TRANSITION_IN {
            Some(ClipEdge::In)
        } else if part.key == TRANSITION_OUT {
            Some(ClipEdge::Out)
        } else {
            None
        };
        return json!({"hit": "transition", "track": row.track.0, "transition": id, "edge": edge.map(edge_name)});
    }
    // A press on a clip's line edits what the line shows: the clip's volume or the parameter picked for it.
    let on_line = winner.and_then(|p| match line_part_owner(p.key, p.index?)? {
        LineOwner::Clip(clip) => Some(ClipId(clip.0)),
        _ => None,
    });
    if let Some(clip) = on_line
        && let Some((tid, it)) = seq.find_item(clip)
    {
        let volume = lane_of(&app.ui.timeline, it).is_none_or(|lane| lane.is_volume());
        let kind = if volume { "volume" } else { "keyframes" };
        return json!({"hit": "clip", "track": tid.0, "clip": clip.0, "edge": Value::Null, "kind": kind, "time": time.map(|t| t.0)});
    }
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
    if !app.tl.lays_out(app.session.state.active_sequence) {
        return None;
    }
    let axis = app.tl.axis.as_ref()?;
    let seq = app.session.active_sequence()?;
    let (tid, it) = seq.find_item(ClipId(clip))?;
    let row = app.tl.rows.iter().find(|r| r.track.0 == tid.0)?;
    let left = axis.x_of(it.start, row.lane_left);
    let right = axis.x_of(it.end(), row.lane_left);
    let inset = 2.0_f32.min((right - left) * 0.25);
    let x = match edge {
        Some("in" | "In") => left + inset,
        Some("out" | "Out") => right - inset,
        _ => (left + right) / 2.0,
    };
    Some((x, row.rect.center().y))
}
