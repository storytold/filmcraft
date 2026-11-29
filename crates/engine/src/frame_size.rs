//! Frame size presets (`sequence.frameSizes`, `sequence.setFrameSize`): the sequence picture size
//! for vertical short-form video, portrait, square and landscape deliveries, with the clips left
//! alone, fitted (whole picture visible, bars where the shapes differ) or filled (picture
//! cropped to cover the frame).
//!
//! `sequence.setFrameSize` is a resize through `sequence.settings` and then, for `fit` or `fill`,
//! `clip.fitToFrame` / `clip.fillFrame` on every video clip: two undo steps, each a normal command.

use serde_json::{Value, json};

use crate::commands::{CommandSpec, always, bad, has_seq, str_p, u64_p};
use crate::{Result, Session};

/// A delivery shape. Names describe the shape, not a service.
pub struct FrameSize {
    pub id: &'static str,
    pub label: &'static str,
    pub note: &'static str,
    pub width: u32,
    pub height: u32,
}

pub const PRESETS: [FrameSize; 5] = [
    FrameSize { id: "vertical", label: "Vertical 9:16", note: "Short-form vertical video", width: 1080, height: 1920 },
    FrameSize { id: "portrait", label: "Portrait 4:5", note: "Feed portrait", width: 1080, height: 1350 },
    FrameSize { id: "square", label: "Square 1:1", note: "Square", width: 1080, height: 1080 },
    FrameSize { id: "landscape", label: "Landscape 16:9", note: "Widescreen HD", width: 1920, height: 1080 },
    FrameSize { id: "landscape4k", label: "Landscape 16:9 4K", note: "Widescreen UHD", width: 3840, height: 2160 },
];

/// Smallest and largest picture side the engine accepts here.
const MIN_SIDE: u64 = 16;
const MAX_SIDE: u64 = 16384;

fn list(_: &mut Session, _: &Value) -> Result<Value> {
    Ok(
        json!({"presets": PRESETS.iter().map(|p| json!({"id": p.id, "label": p.label, "note": p.note, "width": p.width, "height": p.height})).collect::<Vec<_>>()}),
    )
}

fn set_frame_size(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "sequence.setFrameSize";
    let (w, h) = match str_p(p, "preset") {
        Some(id) => {
            let f = PRESETS.iter().find(|f| f.id == id).ok_or_else(|| bad(CMD, format!("unknown preset `{id}`")))?;
            (f.width as u64, f.height as u64)
        }
        None => {
            (u64_p(p, "width").ok_or_else(|| bad(CMD, "need `preset` or `width` and `height`"))?, u64_p(p, "height").ok_or_else(|| bad(CMD, "need `height`"))?)
        }
    };
    if !(MIN_SIDE..=MAX_SIDE).contains(&w) || !(MIN_SIDE..=MAX_SIDE).contains(&h) {
        return Err(bad(CMD, format!("width and height must be {MIN_SIDE} to {MAX_SIDE}")));
    }
    let clips = str_p(p, "clips").unwrap_or("keep");
    if !["keep", "fit", "fill"].contains(&clips) {
        return Err(bad(CMD, "`clips` is keep, fit or fill"));
    }
    s.execute("sequence.settings", json!({"width": w, "height": h}))?;
    let mut scaled = 0;
    if clips != "keep" {
        let ids: Vec<u64> = s.active_sequence().map(|q| q.video_tracks.iter().flat_map(|t| t.items.iter().map(|i| i.id.0)).collect()).unwrap_or_default();
        if !ids.is_empty() {
            let cmd = if clips == "fill" { "clip.fillFrame" } else { "clip.fitToFrame" };
            scaled = s.execute(cmd, json!({"clips": ids}))?["clips"].as_u64().unwrap_or(0);
        }
    }
    Ok(json!({"width": w, "height": h, "clips": clips, "scaled": scaled}))
}

pub fn commands() -> Vec<CommandSpec> {
    let spec = |id, label, params, enabled, run, journal| CommandSpec {
        id,
        label,
        menu: &[],
        shortcut: None,
        params,
        enabled,
        run,
        journal,
        named: crate::commands::NamedKeys::NONE,
    };
    vec![
        spec("sequence.frameSizes", "List Frame Sizes", "{}", always, list, false),
        spec(
            "sequence.setFrameSize",
            "Set Frame Size",
            r#"{"preset":"vertical|portrait|square|landscape|landscape4k"?,"width":u32?,"height":u32?,"clips":"keep|fit|fill"?}"#,
            has_seq,
            set_frame_size,
            true,
        ),
    ]
}
