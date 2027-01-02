//! `file.exportContactSheet`: many frames of a sequence or a clip in one PNG, each with its
//! timecode under it. Every cell holds the picture `file.exportFrame` writes, made smaller and over
//! black, as the monitor shows it.

use std::ops::RangeInclusive;

use filmcraft_geom::Vec2;
use filmcraft_project::{ItemId, Sequence, TrackId};
use filmcraft_render::Image;
use filmcraft_render::sheet::Sheet;
use filmcraft_time::{FrameRate, Tick, format_timecode_frames};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, NamedKeys, always, bad, tick_or_time, tick_or_time_p, track_named};
use crate::keyboard::{FrameExportTarget, edits_on, frame_export_target, write_picture, written_frame};
use crate::media_pool::OfflineMedia;
use crate::{EngineError, Result, Session};

const CMD: &str = "file.exportContactSheet";

const MAX_CELLS: usize = 200;
/// 32 Mi pixels: a sheet of 200 cells at the default width takes less than half of it.
const MAX_SHEET_PIXELS: usize = 32 << 20;
const WIDTHS: RangeInclusive<u64> = 64..=1920;
const COLUMNS: RangeInclusive<u64> = 1..=32;
const FRAMES_PER_SIDE: RangeInclusive<u64> = 1..=24;

pub(crate) fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Export Contact Sheet",
        menu: &[],
        shortcut: None,
        params: r#"{"times":[ticks|time]? | "edits":{"start":ticks|time?,"end":ticks|time?,"tracks":[id|"V1"]?,"framesPerSide":n=1}?,"path":str? (write a PNG there; else returned as pngBase64),"target":"source|program"?,"item":id?,"sequence":id?,"width":px=320,"columns":n=4,"label":"timecode|none"?}"#,
        enabled: always,
        run: export,
        journal: false,
        named: NamedKeys::NONE,
    }]
}

/// One frame of the sheet.
struct Cell {
    frame: FrameExportTarget,
    timecode: String,
    edit: Option<Edit>,
}

/// The edit point a cell shows a side of.
#[derive(Clone, Copy)]
struct Edit {
    at: Tick,
    side: &'static str,
}

/// How the sheet is laid out: `picture` is the size of a frame in it, `label` the height under it.
struct Look {
    columns: usize,
    picture: (usize, usize),
    label: usize,
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let path = path_p(p)?;
    let cells = cells(s, p)?;
    let look = look(p, &cells)?;
    let (sheet, offline) = draw(s, &cells, &look)?;
    let png = filmcraft_export::encode_png(sheet.image.over_black_rgba8(), sheet.image.w as u32, sheet.image.h as u32)
        .map_err(|e| EngineError::Other(e.to_string()))?;
    let mut out = report(&sheet, &cells, &look, &offline);
    match path {
        Some(path) => {
            write_picture(s, &path, &png)?;
            s.toast(format!("Exported contact sheet to {path}"));
            out["path"] = json!(path);
        }
        None => out["pngBase64"] = json!(filmcraft_project::gtemplate::base64_encode(&png)),
    }
    Ok(out)
}

fn path_p(p: &Value) -> Result<Option<String>> {
    let Some(v) = p.get("path") else { return Ok(None) };
    let path = v.as_str().filter(|v| !v.trim().is_empty()).ok_or_else(|| bad(CMD, "path must be a non-empty string"))?;
    Ok(Some(crate::export_tools::expand_home(path)))
}

/// `k` as a whole number within `limits`, or `default` when it is not given.
fn number_p(p: &Value, k: &str, default: u64, limits: RangeInclusive<u64>) -> Result<usize> {
    let n = match p.get(k) {
        None => default,
        Some(v) => v.as_u64().filter(|n| limits.contains(n)).ok_or_else(|| bad(CMD, format!("{k} must be {} to {}", limits.start(), limits.end())))?,
    };
    Ok(n as usize)
}

// ------------------------------------------------------------------ the frames

fn cells(s: &Session, p: &Value) -> Result<Vec<Cell>> {
    let shown = frame_at(s, p, Tick::ZERO)?;
    let clock = Clock::of(s, shown.item);
    let wanted = match (p.get("times"), p.get("edits")) {
        (Some(times), None) => asked_times(times, clock)?,
        (None, Some(_)) if shown.source => return Err(bad(CMD, "edits are those of a sequence: use the program target, or give `times`")),
        (None, Some(edits)) => frames_beside_edits(s.project.sequence(shown.item).ok_or(EngineError::NoSequence)?, edits)?,
        _ => return Err(bad(CMD, "give either `times` or `edits`")),
    };
    let cell = |(time, edit)| frame_at(s, p, time).map(|frame| Cell { timecode: clock.timecode(frame.time), frame, edit });
    wanted.into_iter().map(cell).collect()
}

fn check_count(frames: usize) -> Result<()> {
    if frames > MAX_CELLS { Err(bad(CMD, format!("a sheet has at most {MAX_CELLS} frames"))) } else { Ok(()) }
}

fn asked_times(times: &Value, clock: Clock) -> Result<Vec<(Tick, Option<Edit>)>> {
    let times = times.as_array().filter(|t| !t.is_empty()).ok_or_else(|| bad(CMD, "times must be a list of at least one time"))?;
    check_count(times.len())?;
    let time = |t: &Value| {
        tick_or_time(t, clock.rate, clock.drop_frame).ok_or_else(|| {
            bad(CMD, format!("{t} in times is neither ticks nor a time object like {{\"seconds\": n}}, {{\"frame\": n}} or {{\"timecode\": \"…\"}}"))
        })
    };
    times.iter().map(|t| Ok((time(t)?, None))).collect()
}

/// What `edits` can hold.
const EDITS_FIELDS: [&str; 4] = ["start", "end", "tracks", "framesPerSide"];

/// The last frames before and the first frames after every edit point `edits` asks for. An edit
/// close to the start of the sequence has fewer frames before it, or none.
fn frames_beside_edits(seq: &Sequence, edits: &Value) -> Result<Vec<(Tick, Option<Edit>)>> {
    let Some(fields) = edits.as_object() else {
        return Err(bad(CMD, "edits must be an object: {} for every edit point of the sequence"));
    };
    // `from` / `to`, as sequence.inspect has them, would otherwise give the whole sequence
    if let Some(unknown) = fields.keys().find(|k| !EDITS_FIELDS.contains(&k.as_str())) {
        return Err(bad(CMD, format!("edits has no `{unknown}`: it takes {}", EDITS_FIELDS.join(", "))));
    }
    let rate = seq.settings.frame_rate;
    let per_side = number_p(edits, "framesPerSide", 1, FRAMES_PER_SIDE)? as i64;
    let beside = |at: Tick| {
        let after = first_frame_from(rate, at);
        let side = move |f| if f < after { "before" } else { "after" };
        ((after - per_side).max(0)..after + per_side).map(move |f| (rate.tick_of(f), Some(Edit { at, side: side(f) })))
    };
    // one more than fits is enough to refuse the rest
    let frames: Vec<_> = edit_points(seq, edits)?.into_iter().flat_map(beside).take(MAX_CELLS + 1).collect();
    check_count(frames.len())?;
    Ok(frames)
}

/// The edit points from `start` to `end`, both included, on the given tracks or on all of them.
fn edit_points(seq: &Sequence, edits: &Value) -> Result<Vec<Tick>> {
    let time = |k: &str| tick_or_time_p(edits, k, seq.settings.frame_rate, seq.settings.drop_frame, CMD);
    let (start, end) = (time("start")?.unwrap_or(Tick::ZERO), time("end")?.unwrap_or(Tick(i64::MAX)));
    if end < start {
        return Err(bad(CMD, "end must not be before start"));
    }
    let tracks = tracks_p(seq, edits)?;
    let points: Vec<Tick> = edits_on(seq, tracks.as_deref()).into_iter().filter(|t| (start..=end).contains(t)).collect();
    if points.is_empty() {
        return Err(bad(CMD, "there is no edit point in that range"));
    }
    Ok(points)
}

fn tracks_p(seq: &Sequence, edits: &Value) -> Result<Option<Vec<TrackId>>> {
    let Some(v) = edits.get("tracks") else { return Ok(None) };
    let tracks = v.as_array().ok_or_else(|| bad(CMD, "tracks must be a list"))?;
    tracks.iter().map(|t| track_named(seq, t).ok_or_else(|| bad(CMD, format!("no track {t} in this sequence")))).collect::<Result<_>>().map(Some)
}

/// The first frame that starts at `t` or later.
fn first_frame_from(rate: FrameRate, t: Tick) -> i64 {
    let f = rate.frame_at(t);
    if rate.tick_of(f) < t { f + 1 } else { f }
}

/// The frame `file.exportFrame` would write at `time` of the monitor and item `p` names.
fn frame_at(s: &Session, p: &Value, time: Tick) -> Result<FrameExportTarget> {
    let mut asked = json!({"time": time.0});
    for k in ["target", "item", "sequence"] {
        if let Some(v) = p.get(k) {
            asked[k] = v.clone();
        }
    }
    frame_export_target(s, &asked).map_err(|e| match e {
        EngineError::BadParams { msg, .. } => bad(CMD, msg),
        e => e,
    })
}

/// How the monitor counts frames: a sequence by its settings, a clip by its file's timecode.
#[derive(Clone, Copy)]
struct Clock {
    rate: FrameRate,
    first: i64,
    drop_frame: bool,
}

impl Clock {
    fn of(s: &Session, item: ItemId) -> Clock {
        if let Some(q) = s.project.sequence(item) {
            return Clock { rate: q.settings.frame_rate, first: q.start_timecode, drop_frame: q.settings.drop_frame };
        }
        match s.project.resolve_media(item) {
            Some((_, m, _)) => Clock { rate: m.frame_rate(), first: m.info.start_timecode.unwrap_or(0), drop_frame: m.info.drop_frame_timecode },
            None => Clock { rate: s.project.item_rate(item), first: 0, drop_frame: false },
        }
    }

    fn timecode(self, t: Tick) -> String {
        format_timecode_frames(self.rate.frame_at(t).saturating_add(self.first), self.rate, self.drop_frame)
    }
}

// ------------------------------------------------------------------ the picture

fn look(p: &Value, cells: &[Cell]) -> Result<Look> {
    let width = number_p(p, "width", 320, WIDTHS)?;
    let columns = number_p(p, "columns", 4, COLUMNS)?.min(cells.len());
    let labelled = match p.get("label").map(|v| v.as_str().unwrap_or_default()) {
        None | Some("timecode") => true,
        Some("none") => false,
        Some(_) => return Err(bad(CMD, "label must be timecode or none")),
    };
    let look = Look { columns, picture: (width, picture_height(width, cells)), label: if labelled { label_height(width) } else { 0 } };
    let (w, h) = Sheet::size(cells.len(), look.columns, look.cell());
    let fits = u32::try_from(w).ok().zip(u32::try_from(h).ok()).is_some_and(|(w, h)| filmcraft_project::validate_frame_size(w, h).is_ok());
    if !fits || w * h > MAX_SHEET_PIXELS {
        return Err(bad(CMD, format!("a sheet of {w}x{h} pixels is too large: ask for fewer frames or a smaller width")));
    }
    Ok(look)
}

/// The height that keeps the frame's proportions at `width`.
fn picture_height(width: usize, cells: &[Cell]) -> usize {
    let Some(f) = cells.first().map(|c| &c.frame) else { return 1 };
    ((width as f64 * f64::from(f.height) / f64::from(f.width)).round() as usize).max(1)
}

/// The size of the label's text: large enough to read, and the timecode fits the narrowest cell.
fn label_size(width: usize) -> f32 {
    (width as f32 / 18.0).clamp(8.0, 32.0)
}

fn label_height(width: usize) -> usize {
    (label_size(width) * 1.5).ceil() as usize
}

impl Look {
    /// A frame and its label.
    fn cell(&self) -> (usize, usize) {
        (self.picture.0, self.picture.1 + self.label)
    }
}

/// The sheet, and the offline items its frames show the placeholder of.
fn draw(s: &Session, cells: &[Cell], look: &Look) -> Result<(Sheet, Vec<OfflineMedia>)> {
    let provider = s.media.full_res_provider(s.project.clone(), s.services.clone()).recording();
    let mut sheet = Sheet::new(cells.len(), look.columns, look.cell());
    for (k, cell) in cells.iter().enumerate() {
        let picture = written_frame(s, &cell.frame, &provider)?
            .and_then(|frame| resized(&frame, look.picture))
            .ok_or_else(|| bad(CMD, format!("cannot render the frame at {}", cell.timecode)))?;
        sheet.put(k, &picture_with_label(picture, cell, look));
    }
    Ok((sheet, provider.offline_used()))
}

/// `frame` at the size of a cell's picture; `None` when there is no memory for it.
pub(crate) fn resized(frame: &Image, (w, h): (usize, usize)) -> Option<Image> {
    Some(filmcraft_export::resample(frame, w, h)).filter(|picture| !picture.px.is_empty())
}

/// `picture` with the cell's timecode centred under it.
fn picture_with_label(mut picture: Image, cell: &Cell, look: &Look) -> Image {
    if look.label == 0 {
        return picture;
    }
    let (w, h) = look.cell();
    picture.px.resize(w * h * 4, 0.0);
    for px in picture.px[w * look.picture.1 * 4..].as_chunks_mut::<4>().0 {
        *px = Sheet::background();
    }
    picture.h = h;
    let centre = Vec2::new(w as f64 / 2.0, look.picture.1 as f64 + look.label as f64 / 2.0);
    filmcraft_render::graphics::burn_text(&mut picture, &cell.timecode, filmcraft_text::fonts::DEFAULT_FAMILY, centre, label_size(w), 0.0);
    picture
}

// ------------------------------------------------------------------ the result

fn report(sheet: &Sheet, cells: &[Cell], look: &Look, offline: &[OfflineMedia]) -> Value {
    json!({
        "width": sheet.image.w,
        "height": sheet.image.h,
        "columns": look.columns,
        "cell": [look.picture.0, look.picture.1],
        "frames": cells.iter().enumerate().map(|(k, c)| cell_json(c, sheet.origin(k))).collect::<Vec<_>>(),
        "offlineMedia": offline,
    })
}

fn cell_json(cell: &Cell, (x, y): (usize, usize)) -> Value {
    let mut out = json!({"time": cell.frame.time.0, "timecode": cell.timecode, "x": x, "y": y});
    if let Some(edit) = cell.edit {
        out["edit"] = json!(edit.at.0);
        out["side"] = json!(edit.side);
    }
    out
}
