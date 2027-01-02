//! The command registry. Ids follow Premiere's menu structure; every menu item, panel button,
//! shortcut and timeline gesture maps to exactly one of these.

use std::sync::OnceLock;

use filmcraft_edit as edit;
use filmcraft_edit::{Edge, TrimMode};
use filmcraft_media::Generator;
use filmcraft_media::generators::GeneratorSource;
use filmcraft_media::sequence::ImageSequenceRate;
use filmcraft_project::{
    ClipId, ItemId, ItemKind, Label, Marker, MarkerId, MarkerKind, MediaClip, MediaRef, ParamValue, Project, SequenceSettings, Track, TrackId, TrackKind,
    Transition, TransitionAlign, TransitionId, marked_end, resolve_auto_points,
};
use filmcraft_time::{FrameRate, TICKS_PER_SECOND, Tick, TimeRange, parse_timecode};
use serde_json::{Value, json};

use crate::rolls::RollLimits;
use crate::{EngineError, Result, Session};

type Run = fn(&mut Session, &Value) -> Result<Value>;
type Enabled = fn(&Session) -> std::result::Result<(), String>;

/// Metadata + implementation for one command.
pub struct CommandSpec {
    pub id: &'static str,
    pub label: &'static str,
    /// Menu placement, e.g. `["Sequence"]` or `["File", "New"]`. Empty = not in menus.
    pub menu: &'static [&'static str],
    /// Default shortcut (egui-style names, `Cmd` = ⌘ on macOS / Ctrl elsewhere).
    pub shortcut: Option<&'static str>,
    /// Parameter description (JSON-ish, for agents and the MCP schema).
    pub params: &'static str,
    pub enabled: Enabled,
    pub run: Run,
    /// Record in the journal (false for pure queries).
    pub journal: bool,
    /// The keys through which a caller may name this command's targets instead of selecting them
    /// (see [`Session::execute`]). Set once for the whole registry by [`command_specs`] from the
    /// parameter doc, and checked against what each command really reads by the
    /// `named_targets_are_read_by_the_commands_that_declare_them` test; a command that documents
    /// a key but reads only the selection is listed in `SELECTION_ONLY`.
    pub named: NamedKeys,
}

/// Which target keys a command accepts (#65): `clips` (list of clip ids), `clip` (one clip id),
/// `items` (list of project item ids), `item` (one project item id).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NamedKeys(u8);

impl NamedKeys {
    pub const NONE: NamedKeys = NamedKeys(0);
    pub const CLIPS: NamedKeys = NamedKeys(1);
    pub const CLIP: NamedKeys = NamedKeys(2);
    pub const ITEMS: NamedKeys = NamedKeys(4);
    pub const ITEM: NamedKeys = NamedKeys(8);

    pub fn contains(self, other: NamedKeys) -> bool {
        self.0 & other.0 == other.0
    }
    pub fn is_none(self) -> bool {
        self.0 == 0
    }
    /// The keys the parameter doc of a command declares as ids (`"clips":[id]`, `"item":id`).
    fn from_doc(doc: &str) -> NamedKeys {
        let has = |k: &str| doc.contains(k);
        let mut bits = 0;
        for (bit, doc_form) in [(1, "\"clips\":[id]"), (2, "\"clip\":id"), (4, "\"items\":[id]"), (8, "\"item\":id")] {
            if has(doc_form) {
                bits |= bit;
            }
        }
        NamedKeys(bits)
    }
}

/// Commands whose parameter doc names a target key that their `run` does not read: they act on
/// the selection only, so naming targets must not stand in for one. Empty today; the
/// differential test in `named_targets_tests` fails for a command that belongs here.
const SELECTION_ONLY: &[&str] = &[];

macro_rules! cmd {
    ($id:literal, $label:literal, [$($m:literal),*], $sc:expr, $params:expr, $en:expr, $run:expr) => {
        CommandSpec { id: $id, label: $label, menu: &[$($m),*], shortcut: $sc, params: $params, enabled: $en, run: $run, journal: true, named: NamedKeys::NONE }
    };
}
macro_rules! query {
    ($id:literal, $label:literal, $params:literal, $run:expr) => {
        CommandSpec { id: $id, label: $label, menu: &[], shortcut: None, params: $params, enabled: always, run: $run, journal: false, named: NamedKeys::NONE }
    };
}

pub fn command_specs() -> &'static [CommandSpec] {
    static SPECS: OnceLock<Vec<CommandSpec>> = OnceLock::new();
    SPECS.get_or_init(|| {
        let mut v = build();
        for c in &mut v {
            c.named = if SELECTION_ONLY.contains(&c.id) { NamedKeys::NONE } else { NamedKeys::from_doc(c.params) };
        }
        v
    })
}

pub fn find(id: &str) -> Option<&'static CommandSpec> {
    use std::collections::HashMap;
    // The input hook and the menu bar ask about every command on every pass.
    // Index only the immutable definitions. Enablement still reads the live session.
    static BY_ID: OnceLock<HashMap<&'static str, &'static CommandSpec>> = OnceLock::new();
    let index = BY_ID.get_or_init(|| {
        let specs = command_specs();
        let mut map = HashMap::with_capacity(specs.len());
        for spec in specs {
            map.entry(spec.id).or_insert(spec);
        }
        map
    });
    index.get(id).copied()
}

// ---------- enablement ----------

pub(crate) fn always(_: &Session) -> std::result::Result<(), String> {
    Ok(())
}
fn has_edit_points(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.state.edit_points.is_empty() { Err("no edit points selected".into()) } else { Ok(()) }
}

fn has_saved_path(s: &Session) -> std::result::Result<(), String> {
    if s.path.is_some() { Ok(()) } else { Err("the project has not been saved yet".into()) }
}
fn has_recovery(s: &Session) -> std::result::Result<(), String> {
    if s.recovery_candidates().is_empty() { Err("there are no unsaved changes to recover".into()) } else { Ok(()) }
}

pub(crate) fn has_seq(s: &Session) -> std::result::Result<(), String> {
    s.active_sequence().map(|_| ()).ok_or_else(|| "no sequence is open".into())
}
pub(crate) fn has_selection(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.state.selection.is_empty() { Err("no clips selected".into()) } else { Ok(()) }
}
/// Clips or captions selected (Copy / Cut work on either).
fn has_clips_or_captions(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.state.selection.is_empty() && s.state.caption_selection.is_empty() { Err("no clips or captions selected".into()) } else { Ok(()) }
}
/// Clips or captions selected (Clear / Ripple Delete work on either).
fn has_any_selection(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.state.selection.is_empty() && s.state.caption_selection.is_empty() && s.state.transition_selection.is_empty() && s.state.gap_selection.is_none() {
        Err("nothing selected".into())
    } else if s.state.transition_selection.is_empty() {
        gap_closable(s)
    } else {
        Ok(())
    }
}
/// The selected captions a Clear / Ripple Delete can still take after the clip edit: the ripple of
/// a clip removes the captions of sync-locked caption tracks that lay inside its range, and
/// captions on a locked track stay.
fn deletable_captions(q: &filmcraft_project::Sequence, caps: &[ClipId]) -> Vec<ClipId> {
    caps.iter().copied().filter(|c| q.find_caption(*c).is_some_and(|(t, _)| q.caption_track(t).is_some_and(|t| !t.locked))).collect()
}
/// Delete/Ripple Delete with no explicit clips and both clips and captions selected (Select All).
fn clips_and_captions_selected(s: &Session, p: &Value) -> bool {
    p.get("clips").is_none() && p.get("clip").is_none() && !s.state.selection.is_empty() && !s.state.caption_selection.is_empty()
}
/// Clips, captions or a gap selected (Ripple Delete: a transition has no length of its own to close).
fn has_clip_or_caption_selection(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.state.selection.is_empty() && s.state.caption_selection.is_empty() && s.state.gap_selection.is_none() {
        Err("nothing selected".into())
    } else {
        gap_closable(s)
    }
}
/// When only a gap is selected (Clear and Ripple Delete then close it), why it won't close: a
/// sync-locked track with a clip in the way greys the commands out instead of failing silently (#2960).
fn gap_closable(s: &Session) -> std::result::Result<(), String> {
    let (Some(g), true, true) = (s.state.gap_selection, s.state.selection.is_empty(), s.state.caption_selection.is_empty()) else {
        return Ok(());
    };
    let q = s.active_sequence().ok_or("no sequence is open")?;
    match edit::closable_gap(q, g.track, g.range.start) {
        // a stale selection stays enabled: running it says the gap is gone and drops it
        Ok(_) | Err(edit::EditError::Nothing) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
fn has_source(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    s.state.source_item.map(|_| ()).ok_or_else(|| "no clip in the Source monitor".into())
}
fn can_undo(s: &Session) -> std::result::Result<(), String> {
    if s.history.can_undo() { Ok(()) } else { Err("nothing to undo".into()) }
}
fn can_redo(s: &Session) -> std::result::Result<(), String> {
    if s.history.can_redo() { Ok(()) } else { Err("nothing to redo".into()) }
}
fn has_history(s: &Session) -> std::result::Result<(), String> {
    if s.history.can_undo() || s.history.can_redo() { Ok(()) } else { Err("the history is empty".into()) }
}
fn has_in_out(s: &Session) -> std::result::Result<(), String> {
    let seq = s.active_sequence().ok_or("no sequence is open")?;
    if seq.mark_in.is_some() || seq.mark_out.is_some() { Ok(()) } else { Err("mark an In or Out point first".into()) }
}
fn has_previews(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.previews.count() == 0 { Err("there are no render files".into()) } else { Ok(()) }
}
pub(crate) fn has_project_selection(s: &Session) -> std::result::Result<(), String> {
    if s.state.project_selection.is_empty() { Err("select an item in the Project panel".into()) } else { Ok(()) }
}
fn has_clipboard(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if s.state.clipboard.is_empty() && s.state.caption_clipboard.is_empty() { Err("clipboard is empty".into()) } else { Ok(()) }
}

/// The ids a caller named under `many` (a list) or `one` (a single id), when the command documents
/// that key as ids (`"clips":[id]`, `"item":id`); `None` when it named none.
fn named_ids(spec: &CommandSpec, p: &Value, many: (&str, NamedKeys), one: (&str, NamedKeys)) -> Option<Vec<u64>> {
    let ids: Vec<u64> = if spec.named.contains(many.1)
        && let Some(a) = p.get(many.0).and_then(Value::as_array)
    {
        a.iter().filter_map(Value::as_u64).collect()
    } else if spec.named.contains(one.1) {
        u64_p(p, one.0).into_iter().collect()
    } else {
        Vec::new()
    };
    (!ids.is_empty()).then_some(ids)
}
/// Timeline clips named explicitly in `clips` / `clip` (see [`Session::execute`]): only clips of
/// the active sequence count, so an id of nothing does not stand in for a selection.
pub(crate) fn named_clips(s: &Session, spec: &CommandSpec, p: &Value) -> Option<Vec<ClipId>> {
    let seq = s.active_sequence()?;
    let clips: Vec<ClipId> =
        named_ids(spec, p, ("clips", NamedKeys::CLIPS), ("clip", NamedKeys::CLIP))?.into_iter().map(ClipId).filter(|c| seq.find_item(*c).is_some()).collect();
    (!clips.is_empty()).then_some(clips)
}
/// Why the clips a caller named in `clips` / `clip` stand in for no selection (#591): a clip of
/// another sequence, an id of no clip (a track, a project item…) or a value that is not an id.
/// `None` when the caller named nothing or no sequence is open, so the selection's reason stands.
pub(crate) fn named_clips_missing(s: &Session, spec: &CommandSpec, p: &Value) -> Option<String> {
    s.active_sequence()?;
    let first = if spec.named.contains(NamedKeys::CLIPS)
        && let Some(a) = p.get("clips").and_then(Value::as_array)
    {
        a.first()?
    } else if spec.named.contains(NamedKeys::CLIP) {
        p.get("clip").filter(|v| !v.is_null())?
    } else {
        return None;
    };
    let Some(id) = first.as_u64() else {
        return Some(format!("{first} is not a clip id (clip ids are the `clip` numbers of the items in sequence.inspect)"));
    };
    let elsewhere = s.project.sequences().find(|i| i.as_sequence().is_some_and(|q| q.find_item(ClipId(id)).is_some()));
    Some(match elsewhere {
        Some(i) => format!("clip {id} is in sequence \"{}\", not the active one: open it first with sequence.open {{\"item\":{}}}", i.name, i.id.0),
        None => format!("no clip {id} in the active sequence (clip ids are the `clip` numbers of the items in sequence.inspect)"),
    })
}
/// Project items named explicitly in `items` / `item`, likewise. The Project panel's selection
/// holds bins beside items (one id space, see `project.select`), so a bin named here counts too;
/// the project's own top bin does not, since no command acts on it (#244).
pub(crate) fn named_items(s: &Session, spec: &CommandSpec, p: &Value) -> Option<Vec<ItemId>> {
    let root = s.project.root.id;
    let exists = |i: &ItemId| {
        let b = filmcraft_project::BinId(i.0);
        s.project.item(*i).is_some() || (b != root && s.project.root.find_bin(b).is_some())
    };
    let items: Vec<ItemId> = named_ids(spec, p, ("items", NamedKeys::ITEMS), ("item", NamedKeys::ITEM))?.into_iter().map(ItemId).filter(exists).collect();
    (!items.is_empty()).then_some(items)
}

// ---------- param helpers ----------

pub(crate) fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}
/// The agent settings (`integrations`, Settings ▸ AI Integrations) decide where agents may open and
/// save files, so no command changes them: an agent could otherwise widen its own folders. Only the
/// Settings dialog does ([`Session::set_agent_settings`]).
fn refuse_agent_settings(cmd: &str, key: &str) -> Result<()> {
    if key == "integrations" || key.starts_with("integrations.") {
        return Err(bad(cmd, "the agent settings (`integrations`) are changed only in Settings ▸ AI Integrations, by the person using FilmCraft"));
    }
    // The saved suite theme selection is the theme store's own copy, which only the interface writes.
    if crate::settings::is_last_suite_key(key) {
        return Err(bad(cmd, "the saved theme selection (`appearance.lastSuite`) is written only by the interface; choose a theme with View ▸ Appearance"));
    }
    Ok(())
}
/// A call that only reports, so it is not journaled although its command edits: `sequence.settings`
/// with nothing to change (`null` or `{}`) answers the settings, as `sequence.inspect` does (#1540).
pub(crate) fn reports_only(id: &str, p: &Value) -> bool {
    id == "sequence.settings" && (p.is_null() || p.as_object().is_some_and(|m| m.is_empty()))
}
/// A marker accepts either an unchanged preset label or an exact six-digit sRGB hex color.
pub(crate) fn marker_color_p(p: &Value, cmd: &str) -> Result<Option<(Label, Option<filmcraft_project::HexColor>)>> {
    let v = match p.get("color") {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v,
    };
    if let Some(text) = v.as_str() {
        if let Some(label) = Label::from_color_name(text) {
            return Ok(Some((label, None)));
        }
        if let Some(hex) = filmcraft_project::HexColor::parse(text) {
            return Ok(Some((Label::Green, Some(hex))));
        }
    }
    let names: Vec<&str> = Label::ALL.iter().map(|l| l.name()).chain(Label::COLOR_ALIASES.iter().map(|(name, _)| *name)).collect();
    Err(bad(cmd, format!("unknown marker color {v}; use #RRGGBB or one of: {}", names.join(", "))))
}

/// Missing/null authors preserve the existing value; an empty string explicitly clears it.
/// Reject non-text values, control characters and more than 1024 UTF-8 bytes before editing.
pub(crate) fn marker_author_p(p: &Value, cmd: &str) -> Result<Option<String>> {
    let Some(value) = p.get("author").filter(|v| !v.is_null()) else { return Ok(None) };
    let text = value.as_str().ok_or_else(|| bad(cmd, "author must be text"))?;
    if text.len() > 1024 || text.chars().any(char::is_control) {
        return Err(bad(cmd, "author must be at most 1024 UTF-8 bytes without control characters"));
    }
    Ok(Some(text.to_string()))
}
pub(crate) fn str_p<'a>(p: &'a Value, k: &str) -> Option<&'a str> {
    p.get(k).and_then(Value::as_str)
}
pub(crate) fn f64_p(p: &Value, k: &str) -> Option<f64> {
    p.get(k).and_then(Value::as_f64)
}
/// `fps` as a sequence frame rate; zero or negative rates are refused (all frame maths divides by them).
fn fps_p(p: &Value, cmd: &str) -> Result<Option<FrameRate>> {
    let Some(fps) = f64_p(p, "fps") else { return Ok(None) };
    let r = FrameRate::from_f64(fps);
    if r.num <= 0 || r.frame_duration() <= Tick::ZERO {
        return Err(bad(cmd, format!("fps must be a positive frame rate, got {fps}")));
    }
    Ok(Some(r))
}
pub(crate) fn bool_p(p: &Value, k: &str) -> Option<bool> {
    p.get(k).and_then(Value::as_bool)
}
/// The undo merge key of a command's edits: `derived` (what the command edits) when `merge` is
/// `true`, and `derived` with the gesture's own key when `merge` is a non-empty key, so the updates
/// of one gesture share an undo step and the next gesture starts its own; `None` without `merge`.
pub(crate) fn merge_key_p(p: &Value, derived: impl FnOnce() -> String) -> Option<String> {
    match p.get("merge") {
        Some(Value::String(key)) if !key.is_empty() => Some(format!("{}#{key}", derived())),
        other => other.and_then(Value::as_bool).unwrap_or(false).then(derived),
    }
}
pub(crate) fn u64_p(p: &Value, k: &str) -> Option<u64> {
    p.get(k).and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
}

/// An ID that must be a whole number: `1` and `1.0` are accepted, `1.5` is refused instead of
/// being truncated to a different ID.
pub(crate) fn checked_u64_p(p: &Value, k: &str) -> Option<u64> {
    match p.get(k)? {
        Value::Number(n) => {
            // `u64::MAX as f64` rounds up to 2^64, so the upper bound must be strict: `2^64`
            // saturates to `u64::MAX` instead of being refused.
            n.as_u64().or_else(|| n.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0 && *f >= 0.0 && *f < u64::MAX as f64).map(|f| f as u64))
        }
        _ => None,
    }
}

/// Typed dimensions/counts must not truncate, wrap or silently accept negative/fractional values.
/// Integer-valued floats (`1920.0`, as JSON from many clients) are integers.
pub(crate) fn checked_u32_p(p: &Value, key: &str, cmd: &str) -> Result<Option<u32>> {
    let Some(value) = p.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    let exact = value
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| value.as_f64().filter(|f| f.is_finite() && f.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(f)).map(|f| f as u32));
    exact.map(Some).ok_or_else(|| bad(cmd, format!("`{key}` must be an unsigned 32-bit integer")))
}

/// Parse a time from params: `time` (ticks), `frame`, `seconds` or `timecode`, with `prefix`.
pub(crate) fn time_p(s: &Session, p: &Value, prefix: &str) -> Option<Tick> {
    let rate = s.sequence_rate();
    let df = s.active_sequence().map(|q| q.settings.drop_frame).unwrap_or(false);
    time_p_at(p, prefix, rate, df, s.playhead())
}

/// Same formats as [`time_p`], against an explicit rate (Source monitor, remix duration, …).
pub(crate) fn time_p_at(p: &Value, prefix: &str, rate: FrameRate, drop_frame: bool, current: Tick) -> Option<Tick> {
    let k = |n: &str| if prefix.is_empty() { n.to_string() } else { format!("{prefix}{}{}", n[..1].to_uppercase(), &n[1..]) };
    if let Some(t) = p.get(k("time")).and_then(Value::as_i64) {
        return Some(Tick(t));
    }
    if let Some(f) = p.get(k("frame")).and_then(Value::as_i64) {
        return Some(rate.tick_of(f));
    }
    if let Some(sec) = p.get(k("seconds")).and_then(Value::as_f64) {
        return Some(Tick::from_seconds_f64(sec));
    }
    if let Some(tc) = p.get(k("timecode")).and_then(Value::as_str) {
        return parse_timecode(tc, rate, drop_frame, rate.frame_at(current)).ok().map(|f| rate.tick_of(f));
    }
    None
}

/// In/Out / split time on the Source monitor: explicit `time`/`frame`/`seconds`/`timecode`, else the Source playhead.
pub(crate) fn source_mark_time(s: &Session, p: &Value, item: ItemId) -> Tick {
    let view = crate::clip_ops::source_view(s, item);
    let rate = view.as_ref().map(|v| v.rate).unwrap_or_else(|| s.project.item(item).map(|i| i.frame_rate()).unwrap_or_else(|| s.sequence_rate()));
    let df = s.project.sequence(item).map(|q| q.settings.drop_frame).unwrap_or(false);
    time_p_at(p, "", rate, df, s.state.source_playhead).unwrap_or(s.state.source_playhead)
}

/// Sequence time from params. Times before 0 are unreachable in the GUI and cut off on export.
pub(crate) fn sequence_time_p(s: &Session, p: &Value, prefix: &str, cmd: &str) -> Result<Option<Tick>> {
    let Some(t) = time_p(s, p, prefix) else { return Ok(None) };
    if t < Tick::ZERO {
        return Err(bad(cmd, "time must not be negative"));
    }
    Ok(Some(t))
}

/// A time stored under `key`: integer ticks, or an object in any of the formats [`time_p_at`]
/// reads (`{"frame": n}`, `{"seconds": n}`, `{"timecode": "…"}`, `{"time": ticks}`), against
/// `rate`. `Ok(None)` when the key is absent or null; a value in none of those forms is an error
/// of `cmd`, never silently ignored.
pub(crate) fn tick_or_time_p(p: &Value, key: &str, rate: FrameRate, drop_frame: bool, cmd: &str) -> Result<Option<Tick>> {
    let wrong = || bad(cmd, format!("`{key}` must be ticks or a time object like {{\"seconds\": n}}, {{\"frame\": n}} or {{\"timecode\": \"…\"}}"));
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            if let Some(t) = v.as_i64() {
                return Ok(Some(Tick(t)));
            }
            if !v.is_object() {
                return Err(wrong());
            }
            time_p_at(v, "", rate, drop_frame, Tick::ZERO).map(Some).ok_or_else(wrong)
        }
    }
}

pub(crate) fn clip_p(p: &Value, k: &str) -> Option<ClipId> {
    u64_p(p, k).map(ClipId)
}

/// The value another clip's parameter takes when one clip's changes from `old` to `new` (#4603):
/// a number or point moves by the same amount, so several clips keep their arrangement; a point
/// coordinate whose shift can't be computed (either clip's coordinate is NaN, "auto", or the sum
/// overflows) stays as the other clip had it. Any other kind of value is copied. `None` when the
/// result would not be a finite number of `other`'s kind.
fn shifted_param(old: &ParamValue, new: &ParamValue, other: &ParamValue) -> Option<ParamValue> {
    let shift = |o: f64, n: f64, x: f64| Some(x + (n - o)).filter(|moved| moved.is_finite());
    match (old, new, other) {
        (ParamValue::Float(o), ParamValue::Float(n), ParamValue::Float(x)) => shift(*o, *n, *x).map(ParamValue::Float),
        (ParamValue::Vec2(o), ParamValue::Vec2(n), ParamValue::Vec2(x)) => {
            Some(ParamValue::Vec2(filmcraft_geom::Vec2 { x: shift(o.x, n.x, x.x).unwrap_or(x.x), y: shift(o.y, n.y, x.y).unwrap_or(x.y) }))
        }
        (_, ParamValue::Float(_) | ParamValue::Vec2(_), _) => None,
        _ => (std::mem::discriminant(new) == std::mem::discriminant(other)).then(|| new.clone()),
    }
}

/// The `nth` instance of effect `effect_id` on `it`. Matching companions by `(effect_id, nth)`
/// keeps an indexed `effects.setParam` on the same effect across clips, even when clips hold
/// different effects at the same slot index (#4817).
fn nth_effect<'a>(it: &'a filmcraft_project::TrackItem, effect_id: &str, nth: usize) -> Option<&'a filmcraft_project::EffectInstance> {
    it.effects.iter().filter(|e| e.effect == effect_id).nth(nth)
}

fn nth_effect_mut<'a>(it: &'a mut filmcraft_project::TrackItem, effect_id: &str, nth: usize) -> Option<&'a mut filmcraft_project::EffectInstance> {
    it.effects.iter_mut().filter(|e| e.effect == effect_id).nth(nth)
}

/// The value `pid` of the `nth` instance of `effect_id` on clip `c` in `seq` has at `at` (or the
/// playhead, pinned to the clip), when the clip and that effect instance are there. Used to read a
/// drag's starting values from the project before it began (#4817). A parameter an older instance
/// lacks reads as its definition's default: that is the value the drag's first update inserts, so
/// the snapshot's silence must not be mistaken for "no baseline" and fall back to the already-edited
/// value.
fn effect_param_value_at(
    seq: &filmcraft_project::Sequence,
    c: ClipId,
    effect_id: &str,
    nth: usize,
    pid: &str,
    at: Option<Tick>,
    ph: Tick,
) -> Option<ParamValue> {
    let (_, it) = seq.find_item(c)?;
    effect_param_value_in(it, seq.settings.frame_rate, effect_id, nth, pid, at, ph)
}

/// [`effect_param_value_at`] for a clip already in hand, so a caller with many clips can visit the
/// tracks once instead of searching the sequence for each.
fn effect_param_value_in(
    it: &filmcraft_project::TrackItem,
    rate: filmcraft_time::FrameRate,
    effect_id: &str,
    nth: usize,
    pid: &str,
    at: Option<Tick>,
    ph: Tick,
) -> Option<ParamValue> {
    let mt = it.effect_time_at(at.unwrap_or_else(|| it.playhead_edit_time(ph, rate)));
    let e = nth_effect(it, effect_id, nth)?;
    e.param(pid).map(|p| p.value_at(mt)).or_else(|| e.def().and_then(|d| d.param(pid)).map(|d| d.default.clone()))
}

/// Ultra Key's Setting writes the preset's dependent parameters onto the effect, so the matte the
/// setting names is the one the clip shows (#4817). Custom leaves them as they are.
fn apply_ultra_key_setting(e: &mut filmcraft_project::EffectInstance, pid: &str, v: &ParamValue) {
    if e.effect == "ultra_key"
        && pid == "setting"
        && let ParamValue::Choice(setting) = v
        && let Some(rows) = filmcraft_project::effect::ultra_key_setting(*setting)
    {
        for (id, value) in rows {
            if let Some(p) = e.param_mut(id) {
                p.value = ParamValue::Float(*value);
                p.keyframes.clear();
            } else {
                e.params.insert((*id).to_string(), filmcraft_project::Param::new(ParamValue::Float(*value)));
            }
        }
    }
}

/// Whether an edit at timeline time `t_edit`, with no explicit time `at`, is on the clip's last
/// frame (the playhead on that frame or past the out point). It then stands for the whole frame.
pub(crate) fn on_last_frame(it: &filmcraft_project::TrackItem, at: Option<Tick>, t_edit: Tick, rate: filmcraft_time::FrameRate) -> bool {
    at.is_none() && it.duration > Tick::ZERO && t_edit == it.playhead_edit_time(it.end(), rate)
}

/// On the clip's last frame ([`on_last_frame`]), the media time of the clip's last tick: the other
/// end of the span a key saved there (before the frame mapping, `end - 1`) can sit in. `None`
/// anywhere else.
pub(crate) fn tail_end_time(it: &filmcraft_project::TrackItem, at: Option<Tick>, t_edit: Tick, rate: filmcraft_time::FrameRate) -> Option<Tick> {
    on_last_frame(it, at, t_edit, rate).then(|| it.effect_time_at(it.end() - Tick(1)))
}

/// Before a value edit at `mt` on the clip's last frame: a key of `prm` between `mt` and `tail` (the
/// last frame's start and the clip's last tick, see [`tail_end_time`]) is that frame's key, so it
/// moves to `mt` (keeping its interpolation) and the edit replaces it there instead of adding a
/// second one less than a frame away. The panels read the value at `mt`, so with the key there they
/// show the value that was written, not a blend with the key before it. A key already at `mt` stays.
/// Returns whether a key moved.
pub(crate) fn move_tail_key_to(prm: &mut filmcraft_project::Param, mt: Tick, tail: Option<Tick>) -> bool {
    let Some(tail) = tail else { return false };
    let (lo, hi) = if mt <= tail { (mt, tail) } else { (tail, mt) };
    if let Some(k) = prm.keyframes.iter_mut().filter(|k| (lo..=hi).contains(&k.time)).min_by_key(|k| k.time.0.abs_diff(mt.0))
        && k.time != mt
    {
        // only keys between `lo` and `hi` can be crossed, and the others between them keep their order
        k.time = mt;
        prm.keyframes.sort_by_key(|k| k.time);
        return true;
    }
    false
}

/// What `effects.setParam` does to each clip in `with` (#4603).
struct CompanionEdit<'a> {
    effect_id: &'a str,
    nth: usize,
    pid: &'a str,
    keyframe: bool,
    /// Only an ordinary value edit needs to guard against creating an unintended edge key.
    value_playhead: Option<Tick>,
    /// the value the edit wrote on the named clip
    new: &'a ParamValue,
    /// the named clip's value before the edit (before the drag, for a merged drag)
    old: &'a ParamValue,
}

impl CompanionEdit<'_> {
    /// Move `it`'s parameter by the edit's change at `omt`, the value `baseline` it had before the
    /// drag when known. Nothing is touched unless the whole edit can be made, so a clip that
    /// can't take it keeps its effect switched off too; `Err` says why it was left alone.
    fn apply(
        &self,
        it: &mut filmcraft_project::TrackItem,
        omt: Tick,
        tail: Option<Tick>,
        baseline: Option<ParamValue>,
    ) -> std::result::Result<(), &'static str> {
        let outside = self.value_playhead.is_some_and(|ph| !it.range().contains(ph));
        let oe = nth_effect_mut(it, self.effect_id, self.nth).ok_or("it has no such effect")?;
        let odef = oe.def().and_then(|d| d.param(self.pid)).cloned();
        if self.keyframe && odef.as_ref().is_some_and(|d| !d.animatable) {
            return Err("the parameter cannot be animated");
        }
        let now = match oe.params.get(self.pid) {
            // Pinning to the nearest edge here would turn a flat animation into a ramp (#7352).
            Some(prm) if outside && prm.is_animated() => return Err("the playhead is outside this animated clip"),
            Some(prm) => prm.value_at(omt),
            None => odef.as_ref().ok_or("it has no such parameter")?.default.clone(),
        };
        let shifted = shifted_param(self.old, self.new, &baseline.unwrap_or(now)).ok_or("its value is of another kind or cannot take the change")?;
        let ov = match (odef.as_ref().map(|d| &d.kind), shifted) {
            (Some(filmcraft_project::ParamKind::Float { min, max, .. }), ParamValue::Float(x)) if min <= max => ParamValue::Float(x.clamp(*min, *max)),
            (_, ov) => ov,
        };
        if matches!(self.effect_id, "opacity" | "motion") {
            oe.enabled = true;
        }
        // instances saved before a parameter existed get it from the definition
        if !oe.params.contains_key(self.pid)
            && let Some(d) = &odef
        {
            oe.params.insert(self.pid.to_string(), filmcraft_project::Param::new(d.default.clone()));
        }
        let prm = oe.params.get_mut(self.pid).ok_or("it has no such parameter")?;
        move_tail_key_to(prm, omt, tail);
        if self.keyframe {
            prm.put_keyframe(omt, ov);
        } else {
            prm.set_at(omt, ov);
        }
        apply_ultra_key_setting(oe, self.pid, self.new);
        Ok(())
    }
}

fn resolve_effect_alias(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "ae.adbe drop shadow" | "sombra paralela" | "drop shadow" | "drop_shadow" | "dropshadow" => Some("drop_shadow"),
        "pr.adbe lens distortion" | "distorsión de lente" | "distorsion de lente" | "lens distortion" | "lens_distortion" => Some("lens_distortion"),
        "ae.mettle skybox chromatic aberrations"
        | "aberraciones cromáticas vr"
        | "aberraciones cromaticas vr"
        | "vr chromatic aberrations"
        | "vr_chromatic_aberrations" => Some("vr_chromatic_aberrations"),
        "ae.mettle skybox glow" | "resplandor vr" | "vr glow" | "vr_glow" => Some("vr_glow"),
        "ae.mettle skybox digital glitch" | "vr digital glitch" | "vr_digital_glitch" => Some("vr_digital_glitch"),
        "ae.adbe gaussian blur 2" | "ae.adbe gaussian blur" | "desenfoque gaussiano" | "gaussian blur" | "gaussian_blur" => Some("gaussian_blur"),
        "ae.adbe directional blur" | "desenfoque direccional" | "directional blur" | "directional_blur" => Some("directional_blur"),
        "ae.adbe geometry2" | "ae.adbe geometry" | "transformar" | "transform" => Some("transform"),
        "ae.adbe basic 3d" | "3d básico" | "3d basico" | "basic 3d" | "basic_3d" => Some("basic_3d"),
        "ae.adbe mirror" | "reflejar" | "mirror" => Some("mirror"),
        "ae.adbe wave warp" | "deformación de onda" | "deformacion de onda" | "wave warp" | "wave_warp" => Some("wave_warp"),
        "ae.adbe turbulent displace" | "desplazamiento turbulento" | "turbulent displace" | "turbulent_displace" => Some("turbulent_displace"),
        "ae.adbe tint" | "teñir" | "tenir" | "tint" => Some("tint"),
        "ae.adbe mosaic" | "mosaico" | "mosaic" => Some("mosaic"),
        "ae.adbe roughen edges" | "bordes rugosos" | "roughen edges" | "roughen_edges" => Some("roughen_edges"),
        "ae.adbe linear wipe" | "barrido lineal" | "linear wipe" | "linear_wipe" | "linear_wipe_legacy" => Some("linear_wipe_legacy"),
        "ae.adbe circle" | "círculo" | "circulo" | "circle" => Some("circle"),
        "ae.adbe ultra key" | "incrustación ultra" | "incrustacion ultra" | "ultra key" | "ultra_key" => Some("ultra_key"),
        _ => None,
    }
}

/// Effect by id or display name. Names shared by several definitions ("Invert", "Volume",
/// "Channel Volume") resolve to an applicable (non-intrinsic) effect whose kind matches the
/// target clips' tracks.
fn resolve_effect_name(s: &Session, p: &Value, name: &str) -> Option<&'static filmcraft_project::EffectDef> {
    if let Some(d) = filmcraft_project::find_effect(name) {
        return Some(d);
    }
    if let Some(alias_id) = resolve_effect_alias(name)
        && let Some(d) = filmcraft_project::find_effect(alias_id)
    {
        return Some(d);
    }
    let n = name.to_ascii_lowercase();
    let cands: Vec<_> = filmcraft_project::effect_defs().iter().filter(|e| e.name.to_ascii_lowercase() == n).collect();
    if cands.len() <= 1 {
        return cands.first().copied().or_else(|| filmcraft_project::find_effect(&n));
    }
    let on_audio = s.active_sequence().is_some_and(|q| {
        let clips = clips_p(s, p);
        !clips.is_empty() && clips.iter().all(|c| q.find_item(*c).and_then(|(t, _)| q.track(t)).is_some_and(|t| t.kind == TrackKind::Audio))
    });
    let want = if on_audio { filmcraft_project::EffectKind::Audio } else { filmcraft_project::EffectKind::Video };
    cands.iter().find(|d| !d.intrinsic && d.kind == want).or_else(|| cands.iter().find(|d| !d.intrinsic)).or(cands.first()).copied()
}

pub(crate) fn clips_p(s: &Session, p: &Value) -> Vec<ClipId> {
    match p.get("clips").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(|v| v.as_u64().map(ClipId)).collect(),
        None => clip_p(p, "clip").map(|c| vec![c]).unwrap_or_else(|| s.state.selection.clone()),
    }
}

/// The clips a destructive command was explicitly told to act on, strictly validated.
/// `Ok(None)` only when NEITHER `clip` nor `clips` is present (the caller then falls back to the
/// selection). A key that is present must be valid: `null`, a wrong type, an empty list,
/// non-integer elements, ids of no clip in the active sequence, or both keys together are errors
/// (bad parameters of `cmd`), so a malformed target never silently deletes the selection.
pub(crate) fn target_clips_p(s: &Session, p: &Value, cmd: &str) -> Result<Option<Vec<ClipId>>> {
    let ids: Vec<u64> = match (p.get("clip"), p.get("clips")) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => return Err(bad(cmd, "give either `clip` or `clips`, not both")),
        (Some(c), None) => vec![c.as_u64().ok_or_else(|| bad(cmd, "`clip` must be an integer clip id"))?],
        (None, Some(clips)) => {
            let arr = clips.as_array().ok_or_else(|| bad(cmd, "`clips` must be an array of clip ids"))?;
            if arr.is_empty() {
                return Err(bad(cmd, "`clips` must name at least one clip id"));
            }
            arr.iter().map(|v| v.as_u64().ok_or_else(|| bad(cmd, "`clips` elements must be integer clip ids"))).collect::<Result<_>>()?
        }
    };
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    if let Some(missing) = ids.iter().find(|id| seq.find_item(ClipId(**id)).is_none()) {
        return Err(bad(cmd, format!("no clip {missing} in the active sequence (clip ids are the `clip` numbers of the items in sequence.inspect)")));
    }
    Ok(Some(ids.into_iter().map(ClipId).collect()))
}
/// The project items a destructive command was explicitly told to act on, as [`target_clips_p`]
/// reads clips: `Ok(None)` only when neither `item` nor `items` is present (the caller then falls
/// back to the selection, or to every item it acts on). A key that is present must be readable:
/// `null`, a wrong type, an empty list, non-integer elements, or both keys together are errors, so
/// a malformed target never silently acts on everything. Whether each id names an item is left to
/// the caller.
pub(crate) fn target_items_p(p: &Value, cmd: &str) -> Result<Option<Vec<ItemId>>> {
    let ids: Vec<u64> = match (p.get("item"), p.get("items")) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => return Err(bad(cmd, "give either `item` or `items`, not both")),
        (Some(i), None) => vec![i.as_u64().ok_or_else(|| bad(cmd, "`item` must be an integer item id"))?],
        (None, Some(items)) => {
            let arr = items.as_array().ok_or_else(|| bad(cmd, "`items` must be an array of item ids"))?;
            if arr.is_empty() {
                return Err(bad(cmd, "`items` must name at least one item id"));
            }
            arr.iter().map(|v| v.as_u64().ok_or_else(|| bad(cmd, "`items` elements must be integer item ids"))).collect::<Result<_>>()?
        }
    };
    Ok(Some(ids.into_iter().map(ItemId).collect()))
}
/// The track parameter `k` names: a track id, or "V1" / "A2" (kind and 1-based number).
/// `Ok(None)` when the parameter is absent. Naming a track the active sequence does not have is
/// an error (bad parameters of `cmd`): callers fall back to a default track only when no track
/// was asked for.
pub(crate) fn track_p(s: &Session, p: &Value, k: &str, cmd: &str) -> Result<Option<TrackId>> {
    let v = match p.get(k) {
        None | Some(Value::Null) => return Ok(None),
        Some(v) => v,
    };
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let by_name = |name: &str| {
        let mut rest = name.chars();
        let tracks = match rest.next()? {
            'v' | 'V' => &seq.video_tracks,
            'a' | 'A' => &seq.audio_tracks,
            _ => return None,
        };
        let i: usize = rest.as_str().parse().ok()?;
        tracks.get(i.checked_sub(1)?).map(|t| t.id)
    };
    let found = match v.as_u64() {
        Some(id) => seq.track(TrackId(id)).map(|t| t.id),
        None => v.as_str().and_then(by_name),
    };
    let named = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    found.map(Some).ok_or_else(|| bad(cmd, format!("no track {named} in this sequence (`{k}`)")))
}
pub(crate) fn item_p(p: &Value, k: &str) -> Option<ItemId> {
    u64_p(p, k).map(ItemId)
}

/// `timeline.move`: move the listed clips to (track, time). With Linked Selection on (or
/// `linked: true`) the linked partners of a listed clip that are not listed themselves follow by
/// the same time offset on their own tracks, so picture and sound stay in sync; a partner on a
/// locked track, or one whose position would not change, stays as it is. Nothing moves before the sequence start: when a clip would,
/// every clip of the call lands later by the same amount, so the spacing asked for is kept.
/// `overwritten` lists every clip the move covered without being asked to move it: its length
/// before and after (ticks) and the clips what is left of it now lives on as (none = removed; a
/// clip a moved clip lands inside is split in two). With `copy: true` (Option-drag) the clips stay
/// where they are and copies land at the destinations instead; the copies are selected and listed
/// as `copied`. `captions` (caption ids) move with them by the same offset in the same undo step,
/// and are listed as `captions` when they moved; if they cannot go that far (they would overlap
/// captions that stay, or sit on a locked track) or an entry is not a caption, nothing moves. Not
/// with `copy`, and not with `insert`, which already carries the sync-locked caption tracks.
fn move_clips(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "timeline.move";
    let rate = s.sequence_rate();
    let df = s.active_sequence().is_some_and(|q| q.settings.drop_frame);
    let mut listed: Vec<(ClipId, TrackId, Tick, bool)> = Vec::new();
    for (i, m) in p.get("moves").and_then(Value::as_array).into_iter().flatten().enumerate() {
        // ticks, or a time object at the sequence rate (as `sourceIn` of `timeline.place`)
        let time = tick_or_time_p(m, "time", rate, df, CMD)?;
        let new_track = str_p(m, "track").is_some_and(|t| t.eq_ignore_ascii_case("new"));
        let track = if new_track {
            let clip = clip_p(m, "clip").ok_or_else(|| bad(CMD, "new track needs a clip"))?;
            let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
            let (source, _) = q.find_item(clip).ok_or(edit::EditError::NoItem(clip))?;
            if q.track(source).is_some_and(|t| t.locked) {
                return Err(edit::EditError::Locked.into());
            }
            Some(source)
        } else {
            track_p(s, m, "track", CMD)?
        };
        // an entry the move cannot use is refused, never skipped: skipping it moved the rest of
        // the list, or failed with "need `moves`" when it was the only entry
        let needs = |what: &str| bad(CMD, format!("`moves[{i}]` needs {what}"));
        let clip = clip_p(m, "clip").ok_or_else(|| needs("`clip`"))?;
        let track = track.ok_or_else(|| needs("`track`"))?;
        let time = time.ok_or_else(|| needs("`time`: ticks or a time object like {\"seconds\": n}, {\"frame\": n} or {\"timecode\": \"…\"}"))?;
        listed.push((clip, track, time, new_track));
    }
    if listed.is_empty() {
        return Err(bad(CMD, "need `moves`"));
    }
    // One destination per clip: a clip listed twice would end up on both tracks under one id
    // (#1903). Copies may repeat a source, each copy getting its own id.
    if !bool_p(p, "copy").unwrap_or(false)
        && let Some(dup) = listed.iter().enumerate().find_map(|(i, m)| listed[..i].iter().any(|o| o.0 == m.0).then_some(m.0))
    {
        return Err(bad(CMD, format!("clip {} is listed more than once; a move takes one destination per clip (copies may repeat a source)", dup.0)));
    }
    let follow = bool_p(p, "linked").unwrap_or(s.state.linked_selection);
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    // (clip, destination track, new start, where a partner starts now, new track requested).
    // `time` is any i64: sums use i128 and are checked on the way back.
    let mut plan: Vec<(ClipId, TrackId, i128, Option<i128>, bool)> = Vec::new();
    for &(clip, track, time, new_track) in &listed {
        plan.push((clip, track, i128::from(time.0), None, new_track));
        let Some((_, it)) = q.find_item(clip) else { continue }; // `edit::move_items` reports it
        let Some(link) = it.link.filter(|_| follow) else { continue };
        let offset = i128::from(time.0) - i128::from(it.start.0);
        for t in q.all_tracks().filter(|t| !t.locked) {
            for partner in t.items.iter().filter(|i| i.link == Some(link)) {
                if !listed.iter().any(|m| m.0 == partner.id) && !plan.iter().any(|m| m.0 == partner.id) {
                    plan.push((partner.id, t.id, i128::from(partner.start.0) + offset, Some(i128::from(partner.start.0)), false));
                }
            }
        }
    }
    let late = plan.iter().map(|m| -m.2).max().unwrap_or(0).max(0);
    // `captions` ride along by the first listed clip's offset (shift above included), so subtitles
    // stay on the dialogue they belong to
    let caption_ids = caption_ids_p(p)?;
    if !caption_ids.is_empty() && bool_p(p, "copy").unwrap_or(false) {
        return Err(bad(CMD, "`captions` cannot be combined with `copy`"));
    }
    // an insert already carries the unlocked, sync-locked caption tracks; moving captions as well would shift them twice
    if !caption_ids.is_empty() && bool_p(p, "insert").unwrap_or(false) {
        return Err(bad(CMD, "`captions` cannot be combined with `insert`: an insert already moves sync-locked captions"));
    }
    let caption_delta = match plan.first() {
        Some(&(clip, _, start, ..)) if !caption_ids.is_empty() => {
            let from = q.find_item(clip).map(|(_, it)| i128::from(it.start.0)).ok_or(edit::EditError::NoItem(clip))?;
            Tick(i64::try_from(start + late - from).map_err(|_| bad(CMD, "`time` is out of range"))?)
        }
        _ => Tick::ZERO,
    };
    let mut moves: Vec<(ClipId, TrackId, Tick, bool)> = Vec::with_capacity(plan.len());
    for (clip, track, start, was, new_track) in plan {
        // a partner that ends up where it is does not move (its listed clip only changed track):
        // re-placing it would drop the transitions at its edges
        if was == Some(start + late) {
            continue;
        }
        let start = i64::try_from(start + late).ok().map(Tick).filter(|t| *t <= Tick::MAX).ok_or_else(|| bad(CMD, "`time` is out of range"))?;
        moves.push((clip, track, start, new_track));
    }
    let ins = bool_p(p, "insert").unwrap_or(false);
    let copy = bool_p(p, "copy").unwrap_or(false);
    // every clip on the sequence now: id -> (track, start, end, project item)
    let spots = |s: &Session| -> Vec<(u64, TrackId, Tick, Tick, ItemId)> {
        let q = s.active_sequence();
        q.into_iter().flat_map(|q| q.all_tracks()).flat_map(|t| t.items.iter().map(move |i| (i.id.0, t.id, i.start, i.end(), i.item))).collect()
    };
    let before = spots(s);
    // Allocate destinations in the same transaction as the move: an invalid edit leaves
    // neither empty tracks nor history entries. Each source track keeps its clips together.
    let prepare = |q: &mut filmcraft_project::Sequence, ctx: &mut edit::EditCtx<'_>| -> Result<Vec<(ClipId, TrackId, Tick)>> {
        let sources: Vec<_> = q.all_tracks().filter(|t| moves.iter().any(|m| m.3 && m.1 == t.id)).map(|t| (t.id, t.kind, t.channels)).collect();
        for kind in [TrackKind::Video, TrackKind::Audio] {
            let added = sources.iter().filter(|s| s.1 == kind).count();
            if added > 0 && q.tracks(kind).len().saturating_add(added) > crate::sequence_tools::MAX_TRACKS {
                return Err(bad(CMD, "new tracks exceed the sequence track limit"));
            }
        }
        let mut destinations = Vec::new();
        for (source, kind, channels) in sources {
            let tracks = if kind == TrackKind::Video { &mut q.video_tracks } else { &mut q.audio_tracks };
            let prefix = if kind == TrackKind::Video { "Video" } else { "Audio" };
            let id = TrackId(ctx.alloc());
            let mut track = Track::new(id, kind, format!("{prefix} {}", tracks.len() + 1));
            track.channels = channels;
            tracks.push(track);
            destinations.push((source, id));
        }
        Ok(moves
            .iter()
            .map(|&(clip, track, time, new_track)| {
                // A copy can list the same source again with a different destination.
                let dest = destinations.iter().find(|d| new_track && d.0 == track).map_or(track, |d| d.1);
                (clip, dest, time)
            })
            .collect())
    };
    let copied = if copy {
        let label = if ins { "Copy (Insert)" } else { "Copy" };
        s.edit_sequence(label, |q, ctx, st| {
            let destinations = prepare(q, ctx)?;
            let ids = edit::copy_items(q, &destinations, ins, ctx)?;
            st.selection = ids.clone();
            st.transition_selection.clear();
            Ok(ids)
        })?
    } else {
        s.edit_sequence(if ins { "Move (Insert)" } else { "Move" }, |q, ctx, _| {
            let destinations = prepare(q, ctx)?;
            edit::move_items(q, &destinations, ins, ctx)?;
            // all or nothing: captions that cannot go as far as the clips would drift off their dialogue.
            // The ids are checked (they exist, are not locked) even when the clips do not change time.
            if !caption_ids.is_empty() {
                match edit::captions::move_captions(q, &caption_ids, caption_delta) {
                    Ok(applied) if applied == caption_delta => {}
                    Ok(_) => return Err(bad(CMD, "the captions cannot move as far as the clips (they would overlap other captions)")),
                    Err(edit::EditError::Nothing) if caption_delta == Tick::ZERO => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(())
        })?;
        Vec::new()
    };
    // An overwrite shortens, splits or removes whatever already sits where a clip lands, and a
    // shortened clip may live on under a new id: name each clip the move changed without being
    // asked to, with what is left of it, so the caller hears about it instead of finding out later.
    let after = spots(s);
    let moved = |c: u64| moves.iter().any(|m| m.0.0 == c) && !copy;
    let new = |c: u64| !before.iter().any(|b| b.0 == c) && !copied.iter().any(|k| k.0 == c);
    let mut overwritten = Vec::new();
    for &(c, track, start, end, item) in before.iter().filter(|b| !moved(b.0)) {
        let kept = after.iter().find(|a| a.0 == c);
        if ins || kept.is_some_and(|k| (k.2, k.3) == (start, end)) {
            continue; // untouched (an insert only shifts clips, it never covers one)
        }
        let pieces: Vec<_> =
            after.iter().filter(|a| a.0 == c || (new(a.0) && !moved(a.0) && a.1 == track && a.4 == item && a.2 >= start && a.3 <= end)).collect();
        let now: i64 = pieces.iter().map(|a| (a.3 - a.2).0).sum();
        overwritten.push(json!({"clip": c, "was": (end - start).0, "now": now, "pieces": pieces.iter().map(|a| a.0).collect::<Vec<_>>()}));
    }
    if copy {
        return Ok(json!({"copied": copied.iter().map(|c| c.0).collect::<Vec<_>>(), "overwritten": overwritten}));
    }
    let mut result = json!({"moved": moves.iter().map(|m| m.0.0).collect::<Vec<_>>(), "overwritten": overwritten});
    // only the captions that moved
    if caption_delta != Tick::ZERO {
        result["captions"] = json!(caption_ids.iter().map(|c| c.0).collect::<Vec<_>>());
    }
    Ok(result)
}

/// `captions` of `timeline.move`: absent means none; otherwise an array of caption ids, each kept once.
fn caption_ids_p(p: &Value) -> Result<Vec<ClipId>> {
    let Some(v) = p.get("captions") else { return Ok(Vec::new()) };
    let list = v.as_array().ok_or_else(|| bad("timeline.move", "`captions` must be an array of caption ids"))?;
    let mut seen = std::collections::HashSet::new();
    let mut ids = Vec::with_capacity(list.len().min(1024));
    for entry in list {
        let id = entry.as_u64().ok_or_else(|| bad("timeline.move", "`captions` entries must be caption ids"))?;
        if seen.insert(id) {
            ids.push(ClipId(id));
        }
    }
    Ok(ids)
}

/// Slip clips together: the media delta of each clip is scaled down by the same factor so that the
/// most constrained clip (media end or start) still moves, and no linked partner slips further.
pub(crate) fn slip_together(q: &mut filmcraft_project::Sequence, ctx: &mut edit::EditCtx<'_>, deltas: &[(ClipId, Tick)]) -> Result<()> {
    let mut scale = 1.0_f64;
    let mut any = false;
    for (c, d) in deltas {
        if d.0 == 0 {
            continue;
        }
        match edit::slip(&mut q.clone(), *c, *d, ctx) {
            Err(edit::EditError::Locked) => continue,
            Err(e) => return Err(e.into()),
            Ok(x) => {
                any = true;
                // unsigned: `abs` of i64::MIN (a hostile `delta`) overflows
                scale = scale.min(x.0.unsigned_abs() as f64 / d.0.unsigned_abs() as f64);
            }
        }
    }
    if !any && deltas.iter().any(|(_, d)| d.0 != 0) {
        return Err(edit::EditError::Locked.into());
    }
    for (c, d) in deltas {
        let dd = if scale < 1.0 { Tick((d.0 as f64 * scale).round() as i64) } else { *d };
        match edit::slip(q, *c, dd, ctx) {
            Err(edit::EditError::Locked) => continue,
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
    }
    Ok(())
}

/// `timeline.slip`'s edit: `clips` (a clip and its linked partners) slipped by one media delta,
/// clamped together so picture and sound stay in sync (#529). The Slip Monitor runs this same
/// function on a copy of the sequence ([`crate::slip::preview`]), so the drag shows what the
/// release commits.
pub(crate) fn slip_linked(q: &mut filmcraft_project::Sequence, ctx: &mut edit::EditCtx<'_>, clips: &[ClipId], delta: Tick) -> Result<()> {
    let deltas: Vec<(ClipId, Tick)> = clips.iter().map(|c| (*c, delta)).collect();
    slip_together(q, ctx, &deltas)
}

/// The media delta of `timeline.slip` / `timeline.slipPreview`: `delta` ticks, else `deltaFrames`
/// sequence frames, else none.
fn slip_delta_p(s: &Session, p: &Value) -> Tick {
    p.get("delta")
        .and_then(Value::as_i64)
        .map(Tick)
        .or_else(|| p.get("deltaFrames").and_then(Value::as_i64).map(|f| s.sequence_rate().tick_of(f)))
        .unwrap_or_default()
}

/// Clips an audio effect should land on: audio ids as given, plus the linked audio of any video
/// clip in the list (so applying Parametric EQ to an A/V pair hits the sound).
pub fn audio_effect_targets(s: &Session, clips: &[ClipId]) -> Vec<ClipId> {
    let Some(seq) = s.active_sequence() else { return clips.to_vec() };
    let mut out = Vec::new();
    for c in clips {
        let Some((tid, it)) = seq.find_item(*c) else { continue };
        let kind = seq.track(tid).map(|t| t.kind);
        if kind == Some(TrackKind::Audio) {
            if !out.contains(c) {
                out.push(*c);
            }
            continue;
        }
        if kind != Some(TrackKind::Video) {
            continue;
        }
        let Some(link) = it.link else { continue };
        for t in &seq.audio_tracks {
            for i in &t.items {
                if i.link == Some(link) && !out.contains(&i.id) {
                    out.push(i.id);
                }
            }
        }
    }
    out
}

/// Adjacent roll pairs that follow `left`/`right` when linked selection is on: the given cut, plus
/// through-edits between the same pieces' linked partners at that same time (Premiere linked
/// selection). Split edits (audio cut at another time) and unlinked clips are not added.
pub fn linked_roll_pairs(seq: &filmcraft_project::Sequence, left: ClipId, right: ClipId, follow_links: bool) -> Vec<(ClipId, ClipId)> {
    let mut pairs = vec![(left, right)];
    if !follow_links {
        return pairs;
    }
    let Some((_, l)) = seq.find_item(left) else {
        return pairs;
    };
    let Some((_, r)) = seq.find_item(right) else {
        return pairs;
    };
    let cut = l.end();
    let left_link = l.link;
    let right_link = r.link;
    if left_link.is_none() && right_link.is_none() {
        return pairs;
    }
    for tr in seq.all_tracks() {
        if tr.locked {
            continue;
        }
        for w in tr.items.windows(2) {
            if w[0].id == left && w[1].id == right {
                continue;
            }
            if w[0].end() != w[1].start || w[0].end() != cut {
                continue;
            }
            let left_ok = left_link.is_some_and(|g| w[0].link == Some(g));
            let right_ok = right_link.is_some_and(|g| w[1].link == Some(g));
            if left_ok && right_ok {
                pairs.push((w[0].id, w[1].id));
            }
        }
    }
    pairs
}

/// Whether `clip.link` on `clips` unlinks: any of them is linked (#1103), so a title or a music
/// clip among the selection does not turn Unlink into a re-link. Shared with the menus' Link /
/// Unlink labels, so a label always says what the command will do.
pub fn link_unlinks(s: &Session, clips: &[ClipId]) -> bool {
    let Some(seq) = s.active_sequence() else { return false };
    clips.iter().any(|c| seq.find_item(*c).is_some_and(|(_, i)| i.link.is_some()))
}

/// Keep each selected identity once, then expand linked partners when linked selection is on.
pub fn with_links(s: &Session, clips: &[ClipId]) -> Vec<ClipId> {
    let mut out = Vec::new();
    for c in clips {
        if !out.contains(c) {
            out.push(*c);
        }
    }
    let Some(seq) = s.active_sequence() else { return out };
    if s.state.linked_selection {
        let links: Vec<u64> = out.iter().filter_map(|c| seq.find_item(*c).and_then(|(_, i)| i.link)).collect();
        for t in seq.all_tracks() {
            for i in &t.items {
                if i.link.is_some_and(|l| links.contains(&l)) && !out.contains(&i.id) {
                    out.push(i.id);
                }
            }
        }
    }
    out
}

/// `clips` plus every clip grouped with them (`clip.group`) and, when linked selection is on, their
/// linked partners, repeated until nothing more joins: the partner of a grouped clip brings the
/// group along. Groups always select together; Alt-click (`linked: false`) picks one member.
pub fn with_groups_and_links(s: &Session, clips: &[ClipId]) -> Vec<ClipId> {
    let mut out = with_links(s, &with_groups(s, clips));
    loop {
        // both steps only add, so an unchanged length means nothing joined
        let next = with_links(s, &with_groups(s, &out));
        if next.len() == out.len() {
            return out;
        }
        out = next;
    }
}

/// Keep each selected identity once, then add every clip that shares a group with one of them.
fn with_groups(s: &Session, clips: &[ClipId]) -> Vec<ClipId> {
    let mut out = Vec::new();
    for c in clips {
        if !out.contains(c) {
            out.push(*c);
        }
    }
    let Some(seq) = s.active_sequence() else { return out };
    let groups: Vec<u64> = out.iter().filter_map(|c| seq.find_item(*c).and_then(|(_, i)| i.group)).collect();
    if groups.is_empty() {
        return out;
    }
    for t in seq.all_tracks() {
        for i in &t.items {
            if i.group.is_some_and(|g| groups.contains(&g)) && !out.contains(&i.id) {
                out.push(i.id);
            }
        }
    }
    out
}

/// The delta a trim of `clips` (a clip and its linked partners) can apply together: `delta`
/// clamped by each one's media and neighbours, then pulled back onto the video clip's frame grid
/// when the group links picture with a non-video partner.
fn clamp_trim_linked(q: &filmcraft_project::Sequence, clips: &[ClipId], edge: Edge, mode: TrimMode, delta: Tick, ctx: &edit::EditCtx) -> Result<Tick> {
    Ok(edit::clamp_trim_group(q, clips, edge, mode, delta, ctx)?)
}

/// The delta `timeline.trim` would apply for `delta`, without editing anything: the Timeline's
/// trim drag shows this, so the edge stops at the end of the media or the neighbouring clip
/// instead of following the pointer past it (#653).
pub fn trim_delta(s: &Session, clip: ClipId, edge: Edge, mode: TrimMode, delta: Tick) -> Result<Tick> {
    trim_delta_linked(s, clip, edge, mode, delta, true)
}

/// [`trim_delta`] for a trim that, with `linked` false (Alt held), leaves the clip's linked
/// partners alone (#3300).
pub fn trim_delta_linked(s: &Session, clip: ClipId, edge: Edge, mode: TrimMode, delta: Tick, linked: bool) -> Result<Tick> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let durations = |id: ItemId| crate::media_duration(&s.project, &s.media, id);
    let starts = |id: ItemId| crate::media_start(&s.project, id);
    let mut next = s.project.next_id;
    let ctx = edit::EditCtx { next_id: &mut next, media_duration: &durations, media_start: &starts, min_duration: q.settings.frame_rate.frame_duration() };
    let clips = if linked { with_links(s, &[clip]) } else { vec![clip] };
    clamp_trim_linked(q, &clips, edge, mode, delta, &ctx)
}

/// `clip` and, unless `p` has `"linked": false` (Alt held), its linked partners.
fn with_links_p(s: &Session, p: &Value, clip: ClipId) -> Vec<ClipId> {
    if bool_p(p, "linked").unwrap_or(true) { with_links(s, &[clip]) } else { vec![clip] }
}

/// The delta `timeline.roll` would apply for `delta`, without editing anything: the Timeline's
/// Rolling Edit drag shows this, so the cut stops where the roll on release stops instead of
/// following the pointer past the media.
pub fn roll_delta(s: &Session, left: ClipId, right: ClipId, delta: Tick) -> Result<Tick> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    RollLimits::new(q, s.state.linked_selection).delta(s, left, right, delta)
}

/// Sequence settings matching a media clip (New Sequence From Clip, New Sequence from an item):
/// its frame size, rate and pixel aspect ratio (Interpret Footage's, else the file's), so a
/// 1440 x 1080 clip with 4:3 pixels makes a 1440 x 1080 sequence that displays 16:9. Sound alone
/// keeps the default frame and takes only the rate.
pub(crate) fn default_seq_settings_for(media: &MediaClip) -> SequenceSettings {
    let info = &media.info;
    // Sound alone plays at a rate too: one Interpret Footage stored on it, else the default. Sync
    // places clips at it.
    let mut st = SequenceSettings { frame_rate: media.frame_rate(), ..SequenceSettings::default() };
    if let Some(v) = &info.video {
        st.width = v.width;
        st.height = v.height;
        st.par = media.pixel_aspect();
        st.preset = format!("{}x{} {}", v.width, v.height, st.frame_rate.label());
    }
    if let Some(a) = info.audio() {
        st.sample_rate = a.sample_rate.max(8000);
    }
    st
}

/// Settings ▸ Timeline ▸ Show Clip Mismatch Warning dialog: the settings the active sequence takes
/// to match `item` when that is the first clip put in it, its frame size, frame rate and pixel
/// aspect ratio (Interpret Footage's, else the file's), the sequence's other settings kept. `None`
/// when the sequence already holds clips, the item has no moving picture (sound alone, a still, a
/// sequence) or nothing differs. `matchSequence` on `timeline.place`, `source.insert` and
/// `source.overwrite` applies it.
pub fn clip_mismatch(s: &Session, item: ItemId) -> Option<SequenceSettings> {
    let q = s.active_sequence()?;
    if q.all_tracks().any(|t| !t.items.is_empty()) {
        return None;
    }
    let (_, m, _) = s.project.resolve_media(item)?;
    let v = m.info.video.as_ref().filter(|_| m.info.kind != filmcraft_media::MediaKind::Still)?;
    let mut st = q.settings.clone();
    (st.width, st.height, st.frame_rate, st.par) = (v.width, v.height, m.frame_rate(), m.pixel_aspect());
    if (st.width, st.height, st.frame_rate, st.par) == (q.settings.width, q.settings.height, q.settings.frame_rate, q.settings.par) {
        return None;
    }
    st.drop_frame &= st.frame_rate.supports_drop_frame();
    st.preset = format!("{}x{} {}", st.width, st.height, st.frame_rate.label());
    // a damaged file's size or rate must not reach the sequence
    st.validate().ok().map(|()| st)
}

/// `matchSequence`: before the edit, the active (still empty) sequence takes the clip's settings
/// ([`clip_mismatch`]), in the same undo step as the edit.
fn edit_matching_sequence(s: &mut Session, p: &Value, item: Option<ItemId>, label: &str, f: impl FnOnce(&mut Session) -> Result<Value>) -> Result<Value> {
    let Some(st) = item.filter(|_| bool_p(p, "matchSequence") == Some(true)).and_then(|i| clip_mismatch(s, i)) else { return f(s) };
    let id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    s.edit_group(label, |s| {
        s.edit("Sequence Settings", |pr, _| {
            pr.sequence_mut(id).ok_or(EngineError::NoSequence)?.settings = st;
            Ok(())
        })?;
        f(s)
    })
}

/// Import bytes as a media item (engine-level; the UI reads files through services).
pub fn import_bytes(s: &mut Session, path: &str, bytes: std::sync::Arc<[u8]>, bin: Option<filmcraft_project::BinId>) -> Result<ItemId> {
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    // bytes handed over, not a file opened: they have no stamp
    let record =
        filmcraft_project::FileRecord { file: crate::doc_path::spelled_out(path), stamp: None, identity: Some(crate::relink::identity_of_bytes(&bytes)) };
    let src = s.media.open_bytes(&name, bytes)?;
    import_source(s, path, name, src, record, bin)
}

/// Import a media file through the host's random-access reader ([`crate::Services::reader`]):
/// only the container index is read now (web `Blob`s are never copied whole for containers).
pub fn import_streamed(s: &mut Session, path: &str, bin: Option<filmcraft_project::BinId>) -> Result<ItemId> {
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    let (src, record) = s.media.open_file_recorded(path, &*s.services, crate::media_pool::Identify::Required)?;
    import_source(s, path, name, src, record, bin)
}

/// Import the image sequence that the numbered still `path` starts (File ▸ Import with Image
/// Sequence): one movie item at the embedded CinemaDNG rate or Settings ▸ Media ▸ Indeterminate
/// Media Timebase. Returns the item, frame count and missing frames (relative to the first).
pub fn import_image_sequence(s: &mut Session, path: &str, bin: Option<filmcraft_project::BinId>) -> Result<(ItemId, usize, Vec<usize>)> {
    import_image_sequence_at_rate(s, path, bin, None)
}

fn import_image_sequence_at_rate(
    s: &mut Session,
    path: &str,
    bin: Option<filmcraft_project::BinId>,
    rate_override: Option<FrameRate>,
) -> Result<(ItemId, usize, Vec<usize>)> {
    let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    let frames = crate::media_pool::image_sequence_frames(path, &*s.services)?;
    let missing: Vec<usize> = frames.iter().enumerate().filter(|(_, f)| f.is_none()).map(|(i, _)| i).collect();
    let rate = match rate_override {
        Some(rate) => ImageSequenceRate::Override(rate),
        None => ImageSequenceRate::MetadataOr(crate::settings::timebase_rate(&s.prefs.media.indeterminate_timebase)),
    };
    let src = crate::media_pool::open_image_sequence_with_rate(path, &*s.services, rate, &name)?;
    // its frames are read as they are shown: what is recorded is the first, the file the item names
    let record =
        crate::media_pool::read_record(path, &*s.services, crate::media_pool::Identify::Required).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let id = import_source(s, path, name, src, record, bin)?;
    Ok((id, frames.len(), missing))
}

/// Settings ▸ Media ▸ Import image sequences: a single numbered still with later frames beside it.
fn detect_image_sequence(s: &Session, path: &str) -> bool {
    filmcraft_media::sequence::Numbered::parse(path).is_some() && crate::media_pool::image_sequence_frames(path, &*s.services).is_ok_and(|f| f.len() > 1)
}

fn import_source(
    s: &mut Session,
    path: &str,
    name: String,
    src: filmcraft_media::SharedSource,
    record: filmcraft_project::FileRecord,
    bin: Option<filmcraft_project::BinId>,
) -> Result<ItemId> {
    // A file whose picture FilmCraft can't show is not brought in to show only the slate.
    let src = crate::dolby_vision::showable(src)?;
    let mut info = src.info().clone();
    // the reel the file names (a QuickTime timecode track's source name) is the clip's Tape Name
    let reel = src.reel();
    // Settings ▸ Labels ▸ Label Defaults
    let label = s.prefs.labels.for_media(info.kind, info.has_video(), info.has_audio());
    // Settings ▸ Media ▸ Indeterminate Media Timebase: the frame rate stills report
    if info.kind == filmcraft_media::MediaKind::Still
        && let Some(v) = info.video.as_mut()
    {
        v.frame_rate = crate::settings::timebase_rate(&s.prefs.media.indeterminate_timebase);
    }
    let path_s = path.to_string();
    s.media.allow(path);
    let id = s.edit(&format!("Import {name}"), |p, _| {
        let id = p.add_item(
            &name,
            label,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::File { path: path_s },
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: vec![],
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: record.identity,
                last_read: Some(record),
            })),
            bin,
        );
        if let (Some(reel), Some(it)) = (reel, p.item_mut(id)) {
            it.metadata.insert("Tape Name".into(), reel);
        }
        Ok(id)
    })?;
    s.note_reads(&[id]);
    s.media.insert_file(id, path, src);
    Ok(id)
}

/// The undo step of an import of `paths`.
pub(crate) fn import_label(paths: &[String]) -> String {
    match paths {
        [path] => format!("Import {}", std::path::Path::new(path).file_name().map_or(path.into(), |n| n.to_string_lossy())),
        _ => "Import".into(),
    }
}

/// The ids a completed import result refers to.
fn import_completion_ids(part: &Value) -> Vec<u64> {
    let mut ids: Vec<u64> = Vec::new();
    let array = |key: &str| part.get(key).and_then(Value::as_array).into_iter().flatten();
    ids.extend(array("items").filter_map(Value::as_u64));
    ids.extend(array("sequences").filter_map(Value::as_u64));
    ids.extend(array("imageSequences").filter_map(|q| q.get("item").and_then(Value::as_u64)));
    for document in array("documents") {
        ids.extend(document.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64));
        ids.extend(document.get("sequences").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64));
        if let Some(sequence) = document.get("sequence").and_then(Value::as_u64) {
            ids.push(sequence);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The bin ids a completed import result merged into the project.
fn import_completion_bin_ids(part: &Value) -> Vec<u64> {
    let mut ids: Vec<u64> = Vec::new();
    let array = |key: &str| part.get(key).and_then(Value::as_array).into_iter().flatten();
    ids.extend(array("bins").filter_map(Value::as_u64));
    for document in array("documents") {
        ids.extend(document.get("bins").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64));
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The bin with `id`, in the bin tree or among the search bins.
fn project_bin(s: &Session, id: filmcraft_project::BinId) -> Option<&filmcraft_project::Bin> {
    s.project.root.find_bin(id)
}

fn bin_instance(s: &Session, id: filmcraft_project::BinId) -> Option<u64> {
    project_bin(s, id).map(|bin| bin.instance).or_else(|| s.project.search_bins.iter().find(|bin| bin.id == id).map(|bin| bin.instance))
}

/// The stable identity of each bin (or search bin) a completed import result merged, to tell a
/// reused bin id apart from the bin that import created. The identity survives renaming and other
/// edits to the bin and is not reused by a new bin after undo.
fn import_bin_identities(s: &Session, part: &Value) -> serde_json::Map<String, Value> {
    let mut identities = serde_json::Map::new();
    for id in import_completion_bin_ids(part) {
        let Some(instance) = bin_instance(s, filmcraft_project::BinId(id)) else { continue };
        identities.insert(id.to_string(), json!(format!("{instance:016x}")));
    }
    identities
}

/// The ids a completed import result created, excluding pre-existing destinations (such as the
/// sequence a caption file was imported into).
fn import_created_ids(part: &Value) -> Vec<u64> {
    let mut ids: Vec<u64> = Vec::new();
    let array = |key: &str| part.get(key).and_then(Value::as_array).into_iter().flatten();
    ids.extend(array("items").filter_map(Value::as_u64));
    ids.extend(array("sequences").filter_map(Value::as_u64));
    ids.extend(array("imageSequences").filter_map(|q| q.get("item").and_then(Value::as_u64)));
    for document in array("documents") {
        ids.extend(document.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64));
        ids.extend(document.get("sequences").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64));
        if document.get("createdSequence").and_then(Value::as_bool) == Some(true)
            && let Some(sequence) = document.get("sequence").and_then(Value::as_u64)
        {
            ids.push(sequence);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The stable identity of each project item a completed import result refers to. It distinguishes
/// an id reused by another item after undo, so a retry imports the path again instead of replaying
/// it, but ignores ordinary edits such as renaming, labelling or metadata changes.
fn import_completion_identities(s: &Session, part: &Value) -> serde_json::Map<String, Value> {
    use std::hash::{Hash, Hasher};
    let mut identities = serde_json::Map::new();
    for id in import_completion_ids(part) {
        let Some(item) = s.project.item(ItemId(id)) else { continue };
        let kind = match &item.kind {
            filmcraft_project::ItemKind::Media(_) => "media",
            filmcraft_project::ItemKind::Subclip { .. } => "subclip",
            filmcraft_project::ItemKind::Sequence(_) => "sequence",
            filmcraft_project::ItemKind::Script(_) => "script",
            filmcraft_project::ItemKind::AdjustmentLayer { .. } => "adjustment",
            filmcraft_project::ItemKind::Graphic { .. } => "graphic",
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        item.id.0.hash(&mut hasher);
        item.created.hash(&mut hasher);
        kind.hash(&mut hasher);
        identities.insert(id.to_string(), json!(format!("{:016x}", hasher.finish())));
    }
    identities
}

/// How much of a completed import path's result still exists in the project and is still the same
/// item. A whole path undone is `Gone` and can be imported again; a path with only some results
/// left is `Partial` and must not be replayed silently, or surviving results would be duplicated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompletionState {
    Live,
    Partial,
    Gone,
}

fn import_completion_state(s: &Session, part: &Value) -> CompletionState {
    let exists = |id: ItemId| s.project.item(id).is_some();
    let seq_exists = |id: ItemId| s.project.sequence(id).is_some();
    let ids = import_completion_ids(part);
    let created = import_created_ids(part);
    let bins = import_completion_bin_ids(part);
    let bin_exists = |id: u64| bin_instance(s, filmcraft_project::BinId(id)).is_some();
    let preset_names: Vec<&str> = part.get("presets").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    let live_presets = preset_names.iter().filter(|name| s.presets.user.iter().any(|preset| preset.name == **name)).count();
    let presets_live = live_presets == preset_names.len();
    let Some(expected) = part.get("identities").and_then(Value::as_object) else { return CompletionState::Gone };
    let current = import_completion_identities(s, part);
    let identity_live = |id: u64, expected: &serde_json::Map<String, Value>, current: &serde_json::Map<String, Value>| {
        let key = id.to_string();
        exists(ItemId(id)) && expected.get(&key).is_some() && expected.get(&key) == current.get(&key)
    };
    let live_ids = ids.iter().filter(|id| identity_live(**id, expected, &current)).count();
    let live_created = created.iter().filter(|id| identity_live(**id, expected, &current)).count();
    let expected_bins = part.get("binIdentities").and_then(Value::as_object);
    let current_bins = import_bin_identities(s, part);
    let live_bins = bins
        .iter()
        .filter(|id| {
            let key = id.to_string();
            bin_exists(**id) && expected_bins.is_some_and(|expected| expected.get(&key).is_some() && expected.get(&key) == current_bins.get(&key))
        })
        .count();
    let track_live = |d: &Value| -> bool {
        let Some(track) = d.get("track").and_then(Value::as_u64) else { return false };
        let Some(seq_id) = d.get("sequence").and_then(Value::as_u64) else { return false };
        let Some(seq) = s.project.sequence(ItemId(seq_id)) else { return false };
        let Some(live) = seq.caption_track(TrackId(track)) else { return false };
        let key = format!("{seq_id}:{track}");
        let Some(expected) = part.get("trackIdentities").and_then(Value::as_object).and_then(|m| m.get(&key)).and_then(Value::as_u64) else {
            return false;
        };
        live.created == expected
    };
    let documents = part.get("documents").and_then(Value::as_array);
    let live_tracks = documents.into_iter().flatten().filter(|d| d.get("track").is_some() && track_live(d)).count();
    let has_created_outputs = !created.is_empty() || !bins.is_empty() || documents.into_iter().flatten().any(|d| d.get("track").is_some());
    if has_created_outputs && live_created == 0 && live_tracks == 0 && live_presets == 0 && live_bins == 0 {
        return CompletionState::Gone;
    }
    let report_live = |d: &Value| {
        if d.get("sequence").and_then(Value::as_u64).is_some_and(|id| !seq_exists(ItemId(id))) {
            return false;
        }
        if d.get("track").is_some() && !track_live(d) {
            return false;
        }
        if d.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).any(|id| !exists(ItemId(id))) {
            return false;
        }
        if d.get("sequences").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).any(|id| !seq_exists(ItemId(id))) {
            return false;
        }
        true
    };
    let reports_live = documents.into_iter().flatten().all(report_live);
    let identities_live = current.len() == expected.len() && current.iter().all(|(id, value)| expected.get(id) == Some(value));
    let bins_live = match expected_bins {
        Some(expected) => {
            expected.len() == bins.len() && current_bins.len() == bins.len() && current_bins.iter().all(|(id, value)| expected.get(id) == Some(value))
        }
        None => bins.is_empty(),
    };
    if identities_live && bins_live && reports_live && presets_live {
        CompletionState::Live
    } else if live_ids > 0 || live_created > 0 || live_tracks > 0 || live_presets > 0 || live_bins > 0 {
        CompletionState::Partial
    } else {
        CompletionState::Gone
    }
}

/// Everything one imported path (or a completed path replayed from a deferred import) contributed.
#[derive(Default)]
struct PathImport {
    ids: Vec<u64>,
    errors: Vec<String>,
    sequences: Vec<Value>,
    reports: Vec<Value>,
    image_sequences: Vec<Value>,
    preset_names: Vec<String>,
}

impl PathImport {
    fn absorb(&mut self, mut other: Self) {
        self.ids.append(&mut other.ids);
        self.errors.append(&mut other.errors);
        self.sequences.append(&mut other.sequences);
        self.reports.append(&mut other.reports);
        self.image_sequences.append(&mut other.image_sequences);
        self.preset_names.append(&mut other.preset_names);
    }

    fn from_completed(part: &Value) -> Self {
        let take = |key: &str| part.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        Self {
            ids: take("items").iter().filter_map(Value::as_u64).collect(),
            errors: take("errors").iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            sequences: take("sequences"),
            reports: take("documents"),
            image_sequences: take("imageSequences"),
            preset_names: take("presets").iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "items": self.ids,
            "errors": self.errors,
            "sequences": self.sequences,
            "documents": self.reports,
            "imageSequences": self.image_sequences,
            "presets": self.preset_names,
        })
    }
}

/// Import one path: project, image sequence, or a media/caption/interchange/preset file read through
/// the host's reader or handed over whole.
fn import_one_path(
    s: &mut Session,
    path: &str,
    bin: Option<filmcraft_project::BinId>,
    image_sequence_rate: Option<FrameRate>,
    as_sequence: bool,
    detect: bool,
    owner: Option<&str>,
) -> PathImport {
    let mut out = PathImport::default();
    // A project file merges natively, even when the Media Browser asks for image sequences.
    if crate::project_import::is_project_file(path) {
        match crate::project_import::import(s, path, bin) {
            Ok(r) => {
                out.sequences.extend(r["sequences"].as_array().cloned().unwrap_or_default());
                out.reports.push(r);
            }
            Err(e) => out.errors.push(e.to_string()),
        }
        return out;
    }
    if (as_sequence && !crate::media_browser::is_document(path)) || (detect && detect_image_sequence(s, path)) {
        // So does a timeline document or a caption file: neither is a frame.
        match import_image_sequence_at_rate(s, path, bin, image_sequence_rate) {
            Ok((id, frames, missing)) => {
                out.ids.push(id.0);
                out.image_sequences.push(json!({"item": id.0, "frames": frames, "missing": missing}));
            }
            Err(e) => out.errors.push(format!("{path}: {e}")),
        }
        return out;
    }
    // Media files through the host's reader (no whole-file read) when it has one.
    let streamed = filmcraft_media::is_importable(std::path::Path::new(path)) && s.services.reader(path).is_some();
    let read = if streamed { Ok(Vec::new()) } else { s.services.read_file(path) };
    match read {
        Ok(_) if streamed => match import_streamed(s, path, bin) {
            Ok(id) => out.ids.push(id.0),
            Err(e) => out.errors.push(format!("{path}: {e}")),
        },
        Ok(bytes) => import_buffered_file(s, path, bytes, bin, owner, &mut out),
        Err(e) => out.errors.push(format!("{path}: {e}")),
    }
    out
}

fn import_buffered_file(s: &mut Session, path: &str, bytes: Vec<u8>, bin: Option<filmcraft_project::BinId>, owner: Option<&str>, out: &mut PathImport) {
    if let Some(fmt) = crate::captions::detect(path, &bytes) {
        match crate::captions::import(s, path, &bytes, fmt, None, None) {
            Ok(mut r) => {
                // which file the report is about, as a project's report says
                r["path"] = json!(path);
                out.reports.push(r);
            }
            Err(e) => out.errors.push(format!("{path}: {e}")),
        }
    } else if let Some(fmt) = crate::interchange::detect(path, &bytes) {
        match crate::interchange::import_with_owner(s, path, &bytes, fmt, bin, owner) {
            Ok(r) => {
                out.sequences.extend(r["sequences"].as_array().cloned().unwrap_or_default());
                out.reports.push(r);
            }
            Err(e) => out.errors.push(format!("{path}: {e}")),
        }
    } else if crate::presets::is_preset_file(std::path::Path::new(path), &bytes) {
        match s.execute("presets.import", json!({"path": path})) {
            Ok(r) => {
                if let Some(arr) = r["imported"].as_array() {
                    out.preset_names.extend(arr.iter().filter_map(|v| v.as_str().map(str::to_string)));
                }
                out.reports.push(r);
            }
            Err(e) => out.errors.push(format!("{path}: {e}")),
        }
    } else {
        match import_bytes(s, path, bytes.into(), bin) {
            Ok(id) => out.ids.push(id.0),
            Err(e) => out.errors.push(format!("{path}: {e}")),
        }
    }
}

/// Record one completed path of a deferred import, with the identities of the items it made.
fn record_completed_path(s: &Session, completed: &mut std::collections::HashMap<String, Value>, path: String, part: &PathImport) {
    let mut saved = part.to_json();
    saved["identities"] = Value::Object(import_completion_identities(s, &saved));
    saved["binIdentities"] = Value::Object(import_bin_identities(s, &saved));
    let mut bindings = serde_json::Map::new();
    for id in saved.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64) {
        if let Some(source) = media_source_path(s, id) {
            bindings.insert(id.to_string(), json!(source));
        }
    }
    saved["sourceBindings"] = Value::Object(bindings);
    let mut audio_bindings = serde_json::Map::new();
    for id in saved.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64) {
        if let Some(path) = selected_audio_path(s, id) {
            audio_bindings.insert(id.to_string(), json!(path));
        }
    }
    saved["audioBindings"] = Value::Object(audio_bindings);
    let mut track_ids = serde_json::Map::new();
    for d in saved.get("documents").and_then(Value::as_array).into_iter().flatten() {
        if let (Some(seq), Some(track)) = (d.get("sequence").and_then(Value::as_u64), d.get("track").and_then(Value::as_u64))
            && let Some(t) = s.project.sequence(ItemId(seq)).and_then(|q| q.caption_track(TrackId(track)))
        {
            track_ids.insert(format!("{seq}:{track}"), json!(t.created));
        }
    }
    saved["trackIdentities"] = Value::Object(track_ids);
    completed.insert(path, saved);
}

fn media_source_path(s: &Session, id: u64) -> Option<String> {
    match &s.project.item(ItemId(id))?.as_media()?.media {
        MediaRef::File { path } => Some(path.clone()),
        MediaRef::Generator(_) => None,
    }
}

fn selected_audio_path(s: &Session, id: u64) -> Option<String> {
    s.media.audio_source_path(&s.project, ItemId(id), &*s.services)
}

/// Whether a pending automatic transcription still reads the audio source it was imported with;
/// a proxy attached or enabled meanwhile can supply different audio.
fn transcription_audio_unchanged(s: &Session, completed: &std::collections::HashMap<String, Value>, id: u64) -> bool {
    let recorded =
        completed.values().find_map(|part| part.get("audioBindings").and_then(Value::as_object).and_then(|m| m.get(&id.to_string())).and_then(Value::as_str));
    recorded.is_none_or(|path| {
        selected_audio_path(s, id).is_some_and(|current| current == path || recorded_ingest_destination(completed, id).is_some_and(|dest| current == dest))
    })
}

/// Whether a completed import item still opens the source it was imported from, so a resumed
/// ingest never copies and relinks a replacement chosen after the import.
fn source_binding_unchanged(s: &Session, completed: &std::collections::HashMap<String, Value>, id: u64) -> bool {
    let recorded =
        completed.values().find_map(|part| part.get("sourceBindings").and_then(Value::as_object).and_then(|m| m.get(&id.to_string())).and_then(Value::as_str));
    recorded.is_none_or(|path| {
        media_source_path(s, id).is_some_and(|current| current == path || recorded_ingest_destination(completed, id).is_some_and(|dest| current == dest))
    })
}

/// The exact destination path FilmCraft's ingest copy recorded for `id`, so a resumed ingest
/// accepts only the copy it made rather than any file in the destination directory.
fn recorded_ingest_destination(completed: &std::collections::HashMap<String, Value>, id: u64) -> Option<String> {
    completed
        .values()
        .find_map(|part| part.get("ingestBindings").and_then(Value::as_object).and_then(|m| m.get(&id.to_string())).and_then(Value::as_str).map(str::to_owned))
}

/// Records the exact destination of each successful ingest copy in the completed import part.
fn record_ingest_destinations(current_ingest: &Value, completed: &mut std::collections::HashMap<String, Value>) {
    let copied: std::collections::HashMap<u64, String> = current_ingest
        .get("copied")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| Some((c.get("item")?.as_u64()?, c.get("path")?.as_str()?.to_owned())))
        .collect();
    if copied.is_empty() {
        return;
    }
    for saved in completed.values_mut() {
        let Some(obj) = saved.as_object_mut() else { continue };
        let ids: Vec<u64> = obj.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
        let destinations: Vec<(u64, String)> = ids.into_iter().filter_map(|id| copied.get(&id).map(|dest| (id, dest.clone()))).collect();
        if destinations.is_empty() {
            continue;
        }
        let bindings = obj.entry("ingestBindings").or_insert_with(|| json!({}));
        if let Some(bindings) = bindings.as_object_mut() {
            for (id, dest) in destinations {
                bindings.insert(id.to_string(), json!(dest));
            }
        }
    }
}

/// A resumable import keys its progress by path, so a request with `importId` cannot repeat one:
/// a retry would replay the first result for both occurrences and silently drop the second.
fn reject_duplicate_import_paths(p: &Value, paths: &[String]) -> Result<()> {
    if p.get("importId").and_then(Value::as_str).is_none() {
        return Ok(());
    }
    let mut unique_paths = std::collections::HashSet::new();
    if let Some(dup) = paths.iter().find(|path| !unique_paths.insert(path.as_str())) {
        return Err(bad("file.import", format!("duplicate path: {dup}")));
    }
    Ok(())
}

struct ImportResume {
    completed: std::collections::HashMap<String, Value>,
    post_errors: Vec<String>,
    transcription_errors: std::collections::BTreeMap<u64, String>,
    ingest: Value,
    invalidated: std::collections::BTreeSet<String>,
    ingest_settings: Option<filmcraft_project::IngestSettings>,
}

fn resume_import(s: &mut Session, owner: Option<&str>) -> ImportResume {
    let mut post_errors = Vec::new();
    let mut transcription_errors = std::collections::BTreeMap::new();
    let mut ingest = Value::Null;
    let mut invalidated = std::collections::BTreeSet::new();
    let mut ingest_settings = None;
    let mut completed = owner
        .and_then(|id| s.import_progress.remove(id))
        .filter(|progress| progress.epoch == s.document_epoch)
        .map(|progress| {
            post_errors = progress.post_errors;
            transcription_errors = progress.transcription_errors;
            ingest = progress.ingest;
            invalidated = progress.invalidated;
            ingest_settings = Some(progress.ingest_settings);
            progress.completed
        })
        .unwrap_or_default();
    completed.retain(|path, part| match import_completion_state(s, part) {
        CompletionState::Live => true,
        CompletionState::Gone => false,
        CompletionState::Partial => {
            invalidated.insert(path.clone());
            false
        }
    });
    let mut live_error_ids = std::collections::HashSet::new();
    for part in completed.values() {
        let Some(expected) = part.get("identities").and_then(Value::as_object) else { continue };
        let current = import_completion_identities(s, part);
        for (id, identity) in expected {
            if current.get(id) == Some(identity)
                && let Ok(id) = id.parse::<u64>()
            {
                live_error_ids.insert(id);
            }
        }
    }
    transcription_errors.retain(|id, _| live_error_ids.contains(id));
    if completed.is_empty() {
        post_errors.clear();
        transcription_errors.clear();
        // Earlier ingest jobs may still belong to the subsystem even when all their items were
        // undone: keep their handles for the final response.
    }
    ImportResume { completed, post_errors, transcription_errors, ingest, invalidated, ingest_settings }
}

struct ImportedPaths {
    acc: PathImport,
    fresh_ids: Vec<u64>,
    replay_ids: Vec<u64>,
    fresh_paths: Vec<(String, Vec<u64>)>,
    pending_transcribe: Vec<u64>,
    pending_ingest: Vec<u64>,
    invalidated_paths: Vec<String>,
    any_deferred: bool,
    last_deferred: Option<filmcraft_media::pending::Saved>,
}

#[allow(clippy::too_many_arguments)]
fn import_each_path(
    s: &mut Session,
    paths: Vec<String>,
    owner: Option<&str>,
    bin: Option<filmcraft_project::BinId>,
    image_sequence_rate: Option<FrameRate>,
    as_sequence: bool,
    detect: bool,
    invalidated: &std::collections::BTreeSet<String>,
    completed: &mut std::collections::HashMap<String, Value>,
) -> ImportedPaths {
    let mut out = ImportedPaths {
        acc: PathImport::default(),
        fresh_ids: Vec::new(),
        replay_ids: Vec::new(),
        fresh_paths: Vec::new(),
        pending_transcribe: Vec::new(),
        pending_ingest: Vec::new(),
        invalidated_paths: Vec::new(),
        any_deferred: false,
        last_deferred: None,
    };
    for path in paths {
        let tracked_path = path.clone();
        if invalidated.contains(&path) {
            out.invalidated_paths.push(path.clone());
            out.acc.errors.push(format!("{path}: part of an earlier import was removed; import it again"));
            continue;
        }
        if let Some(part) = completed.get(&path) {
            out.acc.absorb(PathImport::from_completed(part));
            let ids: Vec<u64> = part.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
            out.replay_ids.extend_from_slice(&ids);
            out.fresh_paths.push((tracked_path, ids));
            out.pending_transcribe.extend(part.get("transcriptionPending").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64));
            out.pending_ingest.extend(part.get("ingestPending").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64));
            continue;
        }
        let _ = filmcraft_media::pending::take();
        let part = import_one_path(s, &path, bin, image_sequence_rate, as_sequence, detect, owner);
        let deferred = filmcraft_media::pending::is_set();
        if deferred {
            out.any_deferred = true;
            out.last_deferred = Some(filmcraft_media::pending::save());
        } else {
            let _ = filmcraft_media::pending::take();
        }
        out.fresh_ids.extend_from_slice(&part.ids);
        out.fresh_paths.push((tracked_path.clone(), part.ids.clone()));
        if part.errors.is_empty() && owner.is_some() {
            record_completed_path(s, completed, tracked_path, &part);
        }
        out.acc.absorb(part);
    }
    out
}

fn transcribe_imported(
    s: &mut Session,
    fresh_ids: &[u64],
    pending_transcribe: Vec<u64>,
    transcription_errors: &mut std::collections::BTreeMap<u64, String>,
    completed: &mut std::collections::HashMap<String, Value>,
    fresh_paths: &[(String, Vec<u64>)],
    errors: &mut Vec<String>,
) {
    let ma = &s.prefs.media_analysis;
    let mut skipped_transcribe = Vec::new();
    let pending_revisions: std::collections::HashMap<u64, u64> = completed
        .values()
        .filter_map(|part| part.get("transcriptionPendingRevisions").and_then(Value::as_object))
        .flatten()
        .filter_map(|(id, rev)| id.parse::<u64>().ok().zip(rev.as_u64()))
        .collect();
    let pending_transcribe: Vec<u64> = pending_transcribe
        .into_iter()
        .filter(|id| {
            if !transcription_audio_unchanged(s, completed, *id) {
                transcription_errors
                    .insert(*id, format!("{}: the audio source changed since the import; import the clip again to transcribe this audio", ItemId(*id).0));
                skipped_transcribe.push(*id);
                return false;
            }
            let recorded = pending_revisions.get(id).copied().unwrap_or(0);
            let current = s.transcript_revisions.get(&ItemId(*id)).copied().unwrap_or(0);
            if current != recorded {
                // The user edited this transcript while automatic transcription waited;
                // keep their edit and stop retrying automatic transcription for this item.
                transcription_errors.remove(id);
                skipped_transcribe.push(*id);
                return false;
            }
            true
        })
        .collect();
    let transcribe_ids: Vec<u64> = if ma.auto_transcribe && ma.auto_transcribe_scope == "allImported" {
        let mut ids: Vec<u64> = fresh_ids.iter().copied().filter(|i| s.project.item(ItemId(*i)).is_some_and(|it| it.has_audio())).collect();
        for id in pending_transcribe {
            if s.project.item(ItemId(id)).is_some_and(|it| it.has_audio()) && !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    } else {
        Vec::new()
    };
    let mut transcribed_ids: Vec<u64> = Vec::new();
    if !transcribe_ids.is_empty() {
        // without speech-to-text the setting can't act: say so instead of importing
        // silently untranscribed (#89)
        let r =
            crate::transcript::can_transcribe(s).map_err(EngineError::Other).and_then(|()| s.execute("transcript.generate", json!({"items": transcribe_ids})));
        match r {
            Ok(value) => {
                transcribed_ids
                    .extend(value.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(|v| v.get("item").and_then(Value::as_u64)));
                for id in &transcribed_ids {
                    transcription_errors.remove(id);
                }
                let messages: std::collections::BTreeMap<u64, String> = value
                    .get("errors")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|error| {
                        let id = error.get("item").and_then(Value::as_u64)?;
                        let reason = error.get("reason").and_then(Value::as_str).map_or_else(|| error.to_string(), str::to_owned);
                        Some((id, format!("transcription: {reason}")))
                    })
                    .collect();
                for id in transcribe_ids.iter().filter(|id| !transcribed_ids.contains(id)) {
                    if let Some(message) = messages.get(id) {
                        transcription_errors.insert(*id, message.clone());
                    }
                }
            }
            Err(e) => {
                let message = format!("transcription: {e}");
                for id in transcribe_ids.iter().copied().filter(|id| !transcribed_ids.contains(id)) {
                    transcription_errors.insert(id, message.clone());
                }
            }
        }
    }
    for saved in completed.values_mut() {
        if let Some(obj) = saved.as_object_mut() {
            if let Some(pending) = obj.get_mut("transcriptionPending").and_then(Value::as_array_mut) {
                pending.retain(|v| !v.as_u64().is_some_and(|id| transcribed_ids.contains(&id) || skipped_transcribe.contains(&id)));
                if pending.is_empty() {
                    obj.remove("transcriptionPending");
                }
            }
            if let Some(revisions) = obj.get_mut("transcriptionPendingRevisions").and_then(Value::as_object_mut) {
                revisions.retain(|id, _| !id.parse::<u64>().is_ok_and(|id| transcribed_ids.contains(&id) || skipped_transcribe.contains(&id)));
                if revisions.is_empty() {
                    obj.remove("transcriptionPendingRevisions");
                }
            }
        }
    }
    for id in transcribe_ids.iter().copied().filter(|id| !transcribed_ids.contains(id)) {
        if let Some((path, _)) = fresh_paths.iter().find(|(_, ids)| ids.contains(&id))
            && let Some(obj) = completed.get_mut(path).and_then(Value::as_object_mut)
        {
            let pending = obj.entry("transcriptionPending").or_insert_with(|| json!([]));
            if let Some(a) = pending.as_array_mut()
                && !a.iter().any(|v| v.as_u64() == Some(id))
            {
                a.push(json!(id));
            }
            let revision = s.transcript_revisions.get(&ItemId(id)).copied().unwrap_or(0);
            let revisions = obj.entry("transcriptionPendingRevisions").or_insert_with(|| json!({}));
            if let Some(r) = revisions.as_object_mut() {
                r.insert(id.to_string(), json!(revision));
            }
        }
    }
    for message in transcription_errors.values() {
        if !errors.contains(message) {
            errors.push(message.clone());
        }
    }
}

fn ingest_imported(
    s: &mut Session,
    item_ids: &[ItemId],
    pending_ingest: &[u64],
    post_errors: &mut Vec<String>,
    completed: &mut std::collections::HashMap<String, Value>,
    fresh_paths: &[(String, Vec<u64>)],
    ingest_settings: &filmcraft_project::IngestSettings,
) -> (Value, Vec<u64>) {
    let ingest_enabled = ingest_settings.enabled;
    let unprocessed_ingest = pending_ingest.iter().any(|id| !item_ids.iter().any(|item| item.0 == *id));
    let current_ingest = match crate::proxies::ingest_with(s, item_ids, ingest_settings) {
        Ok(v) => {
            // A real ingest pass handled its items; a null result (ingest disabled), an
            // untrusted-destination skip or paths left out of this request did not, so earlier
            // errors for unfinished work stay.
            if v.as_object().is_some_and(|o| !o.contains_key("skipped")) && !unprocessed_ingest {
                post_errors.clear();
            }
            v
        }
        Err(e) => {
            let message = format!("ingest: {e}");
            if !post_errors.contains(&message) {
                post_errors.push(message);
            }
            Value::Null
        }
    };
    record_ingest_destinations(&current_ingest, completed);
    let ingest_completed = current_ingest.as_object().is_some_and(|o| !o.contains_key("skipped"));
    if ingest_completed {
        for saved in completed.values_mut() {
            if let Some(obj) = saved.as_object_mut()
                && let Some(pending) = obj.get_mut("ingestPending").and_then(Value::as_array_mut)
            {
                pending.retain(|v| !v.as_u64().is_some_and(|id| item_ids.iter().any(|item| item.0 == id)));
                if pending.is_empty() {
                    obj.remove("ingestPending");
                }
            }
        }
    } else if !item_ids.is_empty() && ((current_ingest.is_null() && ingest_enabled) || current_ingest.as_object().is_some_and(|o| o.contains_key("skipped"))) {
        for id in item_ids {
            if let Some((path, _)) = fresh_paths.iter().find(|(_, ids)| ids.contains(&id.0))
                && let Some(obj) = completed.get_mut(path).and_then(Value::as_object_mut)
            {
                let pending = obj.entry("ingestPending").or_insert_with(|| json!([]));
                if let Some(a) = pending.as_array_mut()
                    && !a.iter().any(|v| v.as_u64() == Some(id.0))
                {
                    a.push(json!(id.0));
                }
            }
        }
    }
    let mut pending_after: Vec<u64> =
        completed.values().filter_map(|saved| saved.get("ingestPending").and_then(Value::as_array)).flatten().filter_map(Value::as_u64).collect();
    pending_after.sort_unstable();
    pending_after.dedup();
    (current_ingest, pending_after)
}

fn ingest_jobs(value: &Value) -> Vec<Value> {
    let mut jobs = value.get("jobs").and_then(Value::as_array).cloned().unwrap_or_default();
    if let Some(job) = value.get("job").filter(|job| !job.is_null()).cloned()
        && !jobs.contains(&job)
    {
        jobs.push(job);
    }
    jobs
}

fn merge_ingest(earlier_ingest: Value, current_ingest: Value) -> Value {
    match (earlier_ingest, current_ingest) {
        (Value::Null, current) => current,
        (earlier, Value::Null) => earlier,
        (mut earlier, current @ Value::Object(_)) => {
            let current_jobs = ingest_jobs(&current);
            let current_copied = current.get("copied").and_then(Value::as_array).cloned().unwrap_or_default();
            let earlier_copied = earlier.get("copied").and_then(Value::as_array).cloned().unwrap_or_default();
            let had_copied = earlier.get("copied").is_some() || current.get("copied").is_some();
            // what either attempt refused to transcode stays reported
            let current_refused = current.get("notTranscoded").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut not_transcoded = earlier.get("notTranscoded").and_then(Value::as_array).cloned().unwrap_or_default();
            let had_refused = earlier.get("notTranscoded").is_some() || current.get("notTranscoded").is_some();
            for refused in current_refused {
                if !not_transcoded.contains(&refused) {
                    not_transcoded.push(refused);
                }
            }
            if let Some(obj) = earlier.as_object_mut() {
                if let Some(skipped) = current.get("skipped") {
                    obj.insert("skipped".into(), skipped.clone());
                } else {
                    obj.remove("skipped");
                }
            }
            let mut copied = earlier_copied;
            copied.extend(current_copied);
            if had_copied {
                earlier["copied"] = json!(copied);
            }
            if had_refused {
                earlier["notTranscoded"] = json!(not_transcoded);
            }
            let mut jobs = ingest_jobs(&earlier);
            for job in current_jobs {
                if !jobs.contains(&job) {
                    jobs.push(job);
                }
            }
            if let Some(job) = jobs.last() {
                earlier["job"] = job.clone();
            }
            earlier["jobs"] = json!(jobs);
            earlier
        }
        (_, current) => current,
    }
}

/// The ingest settings a (possibly resumed) import uses. A retry keeps the action and destination
/// the import started with, but whether new ingest work starts follows Project Settings now:
/// turning Ingest off while the import waits stops it before any new copy, transcode or proxy job,
/// and turning it on after an import that started with it off ingests with the current settings.
fn resumed_ingest_settings(
    earlier: Option<filmcraft_project::IngestSettings>,
    current: &filmcraft_project::IngestSettings,
) -> filmcraft_project::IngestSettings {
    match earlier {
        Some(earlier) if earlier.enabled && current.enabled => earlier,
        _ => current.clone(),
    }
}

/// `file.import`'s work on `paths`, with the ingest and transcription they start.
fn import_paths(
    s: &mut Session,
    p: &Value,
    paths: Vec<String>,
    bin: Option<filmcraft_project::BinId>,
    image_sequence_rate: Option<FrameRate>,
    snapshot: Option<&str>,
) -> Result<Value> {
    // Image Sequence: each path is the first frame of a numbered still sequence. With
    // Settings ▸ Media ▸ Import image sequences on, a single numbered still is detected.
    let as_sequence = p.get("imageSequence").and_then(Value::as_bool).unwrap_or(false);
    let owner = p.get("importId").and_then(Value::as_str).map(str::to_owned);
    reject_duplicate_import_paths(p, &paths)?;
    // The chosen destination bin is bound by its instance: a retry after that bin was undone and
    // another took its id is refused, instead of putting the remaining paths in the other bin.
    let destination = bin.and_then(|b| bin_instance(s, b).map(|instance| (b.0, instance)));
    if let Some(owner) = owner.as_deref()
        && s.import_progress.get(owner).is_some_and(|progress| progress.epoch == s.document_epoch && progress.destination != destination)
    {
        return Err(bad(
            "file.import",
            "this import started with another destination bin, which is no longer in the project: import the remaining files again with a new import",
        ));
    }
    let ImportResume {
        mut completed,
        mut post_errors,
        mut transcription_errors,
        ingest: earlier_ingest,
        invalidated,
        ingest_settings: earlier_ingest_settings,
    } = resume_import(s, owner.as_deref());
    let ingest_settings = resumed_ingest_settings(earlier_ingest_settings, &s.project.settings.ingest);
    let stale_replay: Vec<u64> = completed
        .values()
        .flat_map(|part| part.get("items").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64))
        .filter(|id| !source_binding_unchanged(s, &completed, *id))
        .collect();
    let earlier_pending = filmcraft_media::pending::save();
    let detect = !as_sequence && s.prefs.media.import_image_sequences && paths.len() == 1;
    let ImportedPaths {
        mut acc,
        fresh_ids,
        replay_ids,
        fresh_paths,
        pending_transcribe,
        mut pending_ingest,
        invalidated_paths,
        any_deferred: deferred_import,
        last_deferred,
    } = import_each_path(s, paths, owner.as_deref(), bin, image_sequence_rate, as_sequence, detect, &invalidated, &mut completed);
    let mut any_deferred = deferred_import;
    if let Some(saved) = last_deferred {
        filmcraft_media::pending::restore(saved);
    } else {
        filmcraft_media::pending::restore(earlier_pending);
    }
    if acc.ids.is_empty() && acc.sequences.is_empty() && acc.reports.is_empty() && !acc.errors.is_empty() && earlier_ingest.is_null() {
        if let Some(owner_id) = owner.as_deref()
            && (any_deferred || snapshot.is_some() || bool_p(p, "replace").unwrap_or(false))
        {
            s.import_progress.insert(
                owner_id.to_owned(),
                crate::ImportProgress {
                    epoch: s.document_epoch,
                    completed,
                    post_errors,
                    transcription_errors,
                    ingest: earlier_ingest,
                    invalidated: invalidated.clone(),
                    snapshot: snapshot.map(str::to_owned),
                    ingest_settings: ingest_settings.clone(),
                    destination,
                },
            );
        }
        return Err(EngineError::Other(acc.errors.join("; ")));
    }
    // Project Settings ▸ Ingest: copy / transcode / create proxies
    // (image sequences are many files: ingest copies and transcodes single files only). A completed
    // path replayed from a deferred import is ingested again when its ingest did not complete.
    if !stale_replay.is_empty() {
        pending_ingest.retain(|id| !stale_replay.contains(id));
        for saved in completed.values_mut() {
            if let Some(obj) = saved.as_object_mut()
                && let Some(pending) = obj.get_mut("ingestPending").and_then(Value::as_array_mut)
            {
                pending.retain(|v| !v.as_u64().is_some_and(|id| stale_replay.contains(&id)));
                if pending.is_empty() {
                    obj.remove("ingestPending");
                }
            }
        }
    }
    let mut item_ids: Vec<ItemId> = fresh_ids.iter().copied().map(ItemId).collect();
    if earlier_ingest.is_null() {
        item_ids.extend(replay_ids.iter().filter(|id| !stale_replay.contains(id)).copied().map(ItemId));
    } else {
        item_ids.extend(replay_ids.iter().filter(|id| !stale_replay.contains(id) && pending_ingest.contains(id)).copied().map(ItemId));
    }
    item_ids.sort_unstable_by_key(|id| id.0);
    item_ids.dedup();
    let item_ids: Vec<ItemId> = item_ids.into_iter().filter(|i| !acc.image_sequences.iter().any(|q| q["item"].as_u64() == Some(i.0))).collect();
    // Settings ▸ Media Analysis & Transcription ▸ Automatically transcribe clips. Items whose
    // transcription failed or waited for an audio read are retried when the import resumes.
    transcribe_imported(s, &fresh_ids, pending_transcribe, &mut transcription_errors, &mut completed, &fresh_paths, &mut acc.errors);
    let (current_ingest, pending_after) = ingest_imported(s, &item_ids, &pending_ingest, &mut post_errors, &mut completed, &fresh_paths, &ingest_settings);
    if !post_errors.is_empty() {
        acc.errors.extend(post_errors.iter().cloned());
    }
    let ingest = merge_ingest(earlier_ingest, current_ingest);
    let mut out = if !ingest.is_null() {
        json!({"items": acc.ids, "sequences": acc.sequences, "documents": acc.reports, "errors": acc.errors, "ingest": ingest.clone()})
    } else if acc.reports.is_empty() {
        json!({"items": acc.ids, "errors": acc.errors})
    } else {
        json!({"items": acc.ids, "sequences": acc.sequences, "documents": acc.reports, "errors": acc.errors})
    };
    if !acc.image_sequences.is_empty() {
        out["imageSequences"] = json!(acc.image_sequences);
    }
    if !acc.preset_names.is_empty() {
        out["presets"] = json!(acc.preset_names);
    }
    if !invalidated_paths.is_empty() {
        out["invalidated"] = json!(invalidated_paths);
    }
    if !pending_after.is_empty() {
        out["ingestPending"] = json!(pending_after);
    }
    // Newly imported files may resolve paths the project already listed as offline
    // (issue #110): rebuild s.offline.missing so the "Media missing" badge clears, and drop
    // the cached slate of every item that came back so the monitors show the file again. The
    // pool opens each anew, so the file as it is now is what the item reads.
    let was_missing = s.offline.missing.clone();
    crate::relink::refresh(s);
    let back: Vec<ItemId> = was_missing.iter().copied().filter(|i| !s.offline.missing.contains(i)).collect();
    for item in &back {
        s.media.remove(*item);
    }
    s.read_anew(&back);
    any_deferred |= filmcraft_media::pending::is_set();
    if let Some(owner_id) = owner.as_deref() {
        if any_deferred {
            s.import_progress.insert(
                owner_id.to_owned(),
                crate::ImportProgress {
                    epoch: s.document_epoch,
                    completed,
                    post_errors,
                    transcription_errors,
                    ingest,
                    invalidated,
                    snapshot: snapshot.map(str::to_owned),
                    ingest_settings: ingest_settings.clone(),
                    destination,
                },
            );
        } else {
            s.import_progress.remove(owner_id);
        }
    }
    Ok(out)
}

/// The optional `bin` of a `file.new…` command: the bin the new item lands in (the project's root
/// when absent or null). A bin that does not exist is an error, not a silent fall back to the root.
fn bin_p(s: &Session, p: &Value, cmd: &str) -> Result<Option<filmcraft_project::BinId>> {
    let Some(v) = p.get("bin").filter(|v| !v.is_null()) else { return Ok(None) };
    let id = v.as_u64().map(filmcraft_project::BinId).ok_or_else(|| bad(cmd, "`bin` must be a bin id"))?;
    if s.project.root.find_bin(id).is_none() {
        return Err(bad(cmd, format!("no bin {}", id.0)));
    }
    Ok(Some(id))
}

fn new_generator(s: &mut Session, g: Generator, name: &str, label: Label, p: &Value) -> Result<Value> {
    let bin = bin_p(s, p, "file.new")?;
    let st = s.active_sequence().map(|q| q.settings.clone()).unwrap_or_default();
    let w = u64_p(p, "width").map(|v| v as u32).unwrap_or(st.width);
    let h = u64_p(p, "height").map(|v| v as u32).unwrap_or(st.height);
    let secs = f64_p(p, "seconds").unwrap_or(5.0);
    let name = str_p(p, "name").unwrap_or(name).to_string();
    let src = GeneratorSource::new(g, w, h, st.frame_rate, Tick::from_seconds_f64(secs));
    let pool = s.media.clone();
    let par = filmcraft_project::sane_par(st.par);
    let id = s.edit(&format!("New {name}"), |pr, st| {
        let id = crate::demo::add_generator(pr, &pool, src, &name, label, bin);
        // made for the sequence: its pixels have the sequence's aspect, as in Premiere
        if let Some(ItemKind::Media(m)) = pr.item_mut(id).map(|i| &mut i.kind)
            && let Some(v) = m.info.video.as_mut()
        {
            v.par = par;
        }
        st.project_selection = vec![id];
        Ok(id)
    })?;
    Ok(json!({"item": id.0}))
}

/// `project.matteColor`: change a Color Matte's color (`item`, or the one selected in the Project
/// panel). Every clip of the matte follows; undo brings the old color back.
fn set_matte_color(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "project.matteColor";
    let color = str_p(p, "color").and_then(filmcraft_color::parse_hex).ok_or_else(|| bad(CMD, "`color` must be #rrggbb"))?;
    let is_matte = |s: &Session, id: ItemId| {
        s.project.item(id).is_some_and(|it| matches!(&it.kind, ItemKind::Media(m) if matches!(m.media, MediaRef::Generator(Generator::ColorMatte { .. }))))
    };
    let item = match item_p(p, "item") {
        Some(id) => id,
        None => match s.state.project_selection.as_slice() {
            [id] => *id,
            _ => return Err(bad(CMD, "select one Color Matte (or pass `item`)")),
        },
    };
    if !is_matte(s, item) {
        return Err(bad(CMD, format!("item {} is not a Color Matte", item.0)));
    }
    s.edit("Color Matte Color", |pr, _| {
        if let Some(ItemKind::Media(m)) = pr.item_mut(item).map(|it| &mut it.kind)
            && let MediaRef::Generator(Generator::ColorMatte { color: c }) = &mut m.media
        {
            *c = color;
        }
        Ok(())
    })?;
    Ok(json!({"item": item.0, "color": filmcraft_color::to_hex(color)}))
}

/// One audio clip of a placement: how many tracks below the destination it goes, and the source
/// channels it plays (`None` = the clip's own default, used for the first one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AudioPlacementSpec {
    pub track_offset: usize,
    pub audio_stream: usize,
    pub source_channels: Option<Vec<u16>>,
}

/// The audio clips to place for a source whose Modify ▸ Audio Channels map has `clips` (one entry
/// per clip): always at least one (on the destination track), then one per further entry on the
/// tracks below. The count is capped at [`crate::sequence_tools::MAX_TRACKS`] (the map comes from
/// project files and scripts: never trusted).
pub(crate) fn audio_placement_specs(clips: &[Vec<u16>], streams: usize) -> Vec<AudioPlacementSpec> {
    let mut specs = vec![AudioPlacementSpec { track_offset: 0, audio_stream: 0, source_channels: None }];
    let extra = clips.iter().skip(1).take(crate::sequence_tools::MAX_TRACKS.saturating_sub(1));
    specs.extend(extra.enumerate().map(|(k, chans)| AudioPlacementSpec {
        track_offset: k.saturating_add(1),
        audio_stream: 0,
        source_channels: Some(chans.clone()),
    }));
    // Interpret Footage's channel map describes stream 0; further container streams keep their
    // own channel layouts and get one clip each, after any channel-map clips.
    for stream in 1..streams.min(filmcraft_media::MAX_AUDIO_STREAMS) {
        if specs.len() >= crate::sequence_tools::MAX_TRACKS {
            break;
        }
        specs.push(AudioPlacementSpec { track_offset: specs.len(), audio_stream: stream, source_channels: None });
    }
    specs
}

/// Make sure the sequence has audio tracks for `count` clips starting at track index `first`,
/// adding tracks at the bottom when it has fewer. A new track is a copy of the destination track
/// (channel format, volume, pan, inserts) without its clips, transitions, lock / mute / solo
/// state or mixer routing. Returns the ids of all the sequence's audio tracks, in order.
pub(crate) fn ensure_audio_tracks(p: &mut Project, seq_id: ItemId, first: usize, count: usize, label: &str) -> Result<Vec<TrackId>> {
    let (have, template) = {
        let q = p.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        (q.audio_tracks.len(), q.audio_tracks.get(first).or(q.audio_tracks.last()).cloned())
    };
    let need = first.saturating_add(count);
    if need > crate::sequence_tools::MAX_TRACKS {
        return Err(bad(label, format!("a sequence has at most {} audio tracks", crate::sequence_tools::MAX_TRACKS)));
    }
    if need > have {
        let ids: Vec<(usize, TrackId)> = (have..need).map(|k| (k, TrackId(p.alloc_id()))).collect();
        let q = p.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        for (k, id) in ids {
            let mut t = template.clone().unwrap_or_else(|| Track::new(id, TrackKind::Audio, String::new()));
            t.id = id;
            t.name = format!("Audio {}", k + 1);
            t.items.clear();
            t.transitions.clear();
            t.locked = false;
            t.muted = false;
            t.solo = false;
            t.mixer = Default::default();
            q.audio_tracks.push(t);
        }
    }
    Ok(p.sequence(seq_id).map(|q| q.audio_tracks.iter().map(|t| t.id).collect()).unwrap_or_default())
}

/// `timeline.place` for one item (`item`).
fn place_one(s: &mut Session, p: &Value) -> Result<Value> {
    let item = item_p(p, "item").ok_or_else(|| bad("timeline.place", "need `item`"))?;
    let pi = s.project.item(item).ok_or_else(|| bad("timeline.place", "no such item"))?;
    // Everything that can be refused from the parameters alone is checked before the first change:
    // `track`/`audioTrack` `"new"` adds tracks, and a refused call must leave the project, its
    // revision and its redo history as they were.
    let seq_rate = s.sequence_rate();
    let seq_df = s.active_sequence().map(|q| q.settings.drop_frame).unwrap_or(false);
    // a subclip's own frame_rate() is the default; its frames are the parent media's (as source_mark_time)
    let src_rate = crate::clip_ops::source_view(s, item).map(|v| v.rate).unwrap_or_else(|| pi.frame_rate());
    let src_df = s.project.sequence(item).map(|q| q.settings.drop_frame).unwrap_or(false);
    let not_negative = |t: Option<Tick>, key: &str| match t {
        Some(t) if t < Tick::ZERO => Err(bad("timeline.place", format!("`{key}` must not be negative"))),
        t => Ok(t),
    };
    let sin_param = not_negative(tick_or_time_p(p, "sourceIn", src_rate, src_df, "timeline.place")?, "sourceIn")?;
    let dur_param = not_negative(tick_or_time_p(p, "duration", seq_rate, seq_df, "timeline.place")?, "duration")?;
    let stream_flag = |key: &str| match p.get(key) {
        None => Ok(true),
        Some(Value::Bool(v)) => Ok(*v),
        _ => Err(bad("timeline.place", format!("`{key}` must be a boolean"))),
    };
    let (video, audio) = (stream_flag("video")?, stream_flag("audio")?);
    if !video && !audio {
        return Err(bad("timeline.place", "enable video, audio, or both"));
    }
    let at = sequence_time_p(s, p, "", "timeline.place")?.unwrap_or(s.playhead());
    if crate::sequence_tools::wants_new_track(p) {
        // a track that is named (not `"new"`) has to exist
        for key in ["track", "audioTrack"] {
            if !p.get(key).and_then(Value::as_str).is_some_and(|v| v.eq_ignore_ascii_case("new")) {
                track_p(s, p, key, "timeline.place")?;
            }
        }
        return crate::sequence_tools::place_on_new_tracks(s, p);
    }
    let tg = s.targeting();
    let (has_video, has_audio) = s.project.source_streams(item);
    let is_audio = |t: TrackId| s.active_sequence().is_some_and(|q| q.audio_tracks.iter().any(|x| x.id == t));
    // `track` is where the picture goes and `audioTrack` where the sound goes. A caller that
    // names an audio track as `track` asks for the sound alone, on that track.
    let (v, a) = match (track_p(s, p, "track", "timeline.place")?, track_p(s, p, "audioTrack", "timeline.place")?) {
        (Some(t), Some(_)) if is_audio(t) => {
            return Err(bad("timeline.place", "`track` names an audio track and `audioTrack` is given as well: name the sound's track once"));
        }
        (_, Some(t)) if !is_audio(t) => return Err(bad("timeline.place", "`audioTrack` names a video track")),
        (Some(t), None) if is_audio(t) && !has_audio => {
            return Err(bad("timeline.place", "`track` names an audio track and this item has no sound"));
        }
        (Some(t), None) if is_audio(t) => (None, Some(t)),
        (Some(_), None) if !has_video => {
            return Err(bad("timeline.place", "`track` names a video track and this item has no picture: name an audio track"));
        }
        (v, a) => (v.or(tg.video_dest), a.or(tg.audio_dest)),
    };
    let v = v.filter(|_| video);
    let a = a.filter(|_| audio);
    if p.get("video").is_some() && video && has_video && v.is_none() {
        return Err(bad("timeline.place", "no video destination: add or enable a video track"));
    }
    if p.get("audio").is_some() && audio && has_audio && a.is_none() {
        return Err(bad("timeline.place", "no audio destination: add or enable an audio track"));
    }
    let full = full_duration(s, pi);
    let (mi, mo) = match &pi.kind {
        ItemKind::Media(m) => (m.mark_in, marked_end(m.mark_out, pi.frame_rate())),
        ItemKind::Subclip { range, .. } => (Some(range.start), Some(range.end())),
        _ => (None, None),
    };
    let sin = sin_param.or(mi).unwrap_or_default();
    let dur = match dur_param {
        Some(d) => d,
        None => mo.unwrap_or(full) - sin,
    };
    // The clip goes on the frame grid: its start and its end (`time + duration`) each snap to the
    // nearest frame, so a sub-frame `time` never pushes the end past the one asked for and the
    // sequence never ends between frames (#1101).
    let rate = s.sequence_rate();
    let end = rate.snap_nearest(Tick(at.0.saturating_add(dur.0)));
    let at = rate.snap_nearest(at);
    let dur = end - at;
    let ids = place_item(
        s,
        ItemPlacement {
            item,
            range: TimeRange::new(sin, dur),
            at,
            vdest: v,
            adest: a,
            insert: bool_p(p, "insert").unwrap_or(false),
            label: "Place Clip",
            audio_split: None,
        },
    )?;
    Ok(json!({"clips": ids.iter().map(|c| c.0).collect::<Vec<_>>()}))
}

/// Most items one `timeline.place` with `items` takes: a larger list is refused, not cut.
const MAX_PLACE_ITEMS: usize = 10_000;

/// `timeline.place` for `items`: the first at the given time, each next one where the previous one
/// ends, all as one undo step. `track`, `audioTrack`, `insert`, `video` and `audio` apply to every
/// item; `sourceIn` and `duration` name one item's range, so they need `item`.
fn place_items(s: &mut Session, p: &Value, items: &Value) -> Result<Value> {
    let ids: Vec<ItemId> = items
        .as_array()
        .ok_or_else(|| bad("timeline.place", "`items` must be a list of item ids"))?
        .iter()
        .map(|v| v.as_u64().map(ItemId).ok_or_else(|| bad("timeline.place", "`items` must be a list of item ids")))
        .collect::<Result<_>>()?;
    if p.get("item").is_some() || p.get("sourceIn").is_some() || p.get("duration").is_some() {
        return Err(bad("timeline.place", "give `item` or `items`, and no `sourceIn` or `duration` with `items`"));
    }
    if ids.is_empty() || ids.len() > MAX_PLACE_ITEMS {
        return Err(bad("timeline.place", format!("`items` needs 1 to {MAX_PLACE_ITEMS} item ids")));
    }
    let mut at = sequence_time_p(s, p, "", "timeline.place")?.unwrap_or(s.playhead());
    s.edit_group("Place Clips", |s| {
        let mut placed = Vec::new();
        // "new" adds a track for the first item only; the rest follow it on that track
        let mut base = p.clone();
        for item in ids {
            let mut one = base.clone();
            if let Some(o) = one.as_object_mut() {
                o.remove("items");
                for k in ["time", "frame", "seconds"] {
                    o.remove(k);
                }
                o.insert("item".into(), json!(item.0));
                o.insert("time".into(), json!(at.0));
            }
            let r = place_one(s, &one)?;
            let clips: Vec<ClipId> = r["clips"].as_array().map(|a| a.iter().filter_map(|c| c.as_u64().map(ClipId)).collect()).unwrap_or_default();
            if crate::sequence_tools::wants_new_track(&base)
                && let Some(q) = s.active_sequence()
            {
                for (key, audio) in [("track", false), ("audioTrack", true)] {
                    if base.get(key).and_then(Value::as_str).is_some_and(|v| v.eq_ignore_ascii_case("new"))
                        && let Some(t) =
                            clips.iter().find_map(|c| q.find_item(*c).map(|(t, _)| t).filter(|t| q.audio_tracks.iter().any(|x| x.id == *t) == audio))
                    {
                        base[key] = json!(t.0);
                    }
                }
            }
            if let Some(end) = placed_end(s, &clips) {
                at = end;
            }
            placed.push(json!(clips.iter().map(|c| c.0).collect::<Vec<_>>()));
        }
        Ok(json!({"clips": placed.iter().flat_map(|c| c.as_array().cloned().unwrap_or_default()).collect::<Vec<_>>(), "placed": placed}))
    })
}

impl Session {
    /// How many video and audio tracks placing `item` (its `range`) fills, counted from the
    /// destination tracks: video lanes go up from the video destination, audio lanes down from the
    /// audio destination. It follows `place_item`: one lane per stream the item carries, one
    /// audio lane per Modify ▸ Audio Channels clip and further container stream, and with the nest
    /// toggle off one lane per source-sequence track that has clips in `range`. `video` / `audio`
    /// off leave that kind out. Used by the Timeline's drop preview (#1887).
    pub fn placement_lanes(&self, item: ItemId, range: TimeRange, video: bool, audio: bool) -> (usize, usize) {
        let Some(pi) = self.project.item(item) else { return (0, 0) };
        if self.state.sequences_as_clips
            && let Some(q) = pi.as_sequence().filter(|q| q.multicam.is_none())
        {
            let lanes = |tracks: &[Track]| tracks.iter().filter(|t| t.items.iter().any(|it| edit::through::clip_item_to(it, range).is_some())).count();
            return (if video { lanes(&q.video_tracks) } else { 0 }, if audio { lanes(&q.audio_tracks) } else { 0 });
        }
        let (has_video, has_audio) = self.project.source_streams(item);
        let audio_lanes = if audio && has_audio {
            let media = self.project.resolve_media(item);
            let clips = media.and_then(|(_, m, _)| m.interpret.audio_channels.as_ref()).map(|m| m.clips.clone()).unwrap_or_default();
            let streams = media.map_or(1, |(_, m, _)| m.info.audio_streams.len());
            audio_placement_specs(&clips, streams).len()
        } else {
            0
        };
        (usize::from(video && has_video), audio_lanes)
    }
}

/// Place a project item on the timeline (drag from Project, or Insert/Overwrite from source).
pub(crate) struct ItemPlacement<'a> {
    pub(crate) item: ItemId,
    pub(crate) range: TimeRange,
    pub(crate) at: Tick,
    pub(crate) vdest: Option<TrackId>,
    pub(crate) adest: Option<TrackId>,
    pub(crate) insert: bool,
    pub(crate) label: &'a str,
    pub(crate) audio_split: Option<(TimeRange, Tick)>,
}

pub(crate) fn place_item(s: &mut Session, placement: ItemPlacement<'_>) -> Result<Vec<ClipId>> {
    let ItemPlacement { item, range, at, vdest, adest, insert, label, audio_split } = placement;
    let pi = s.project.item(item).ok_or_else(|| bad(label, "no such item"))?.clone();
    // the nest toggle off: a sequence edits in as its clips (a multi-camera source stays one clip)
    if s.state.sequences_as_clips && pi.as_sequence().is_some_and(|q| q.multicam.is_none()) {
        return crate::sequence_tools::place_sequence_clips(s, ItemPlacement { item, range, at, vdest, adest, insert, label, audio_split: None });
    }
    let (video, audio) = s.project.source_streams(item);
    let has_v = video && vdest.is_some();
    let has_a = audio && adest.is_some();
    if !has_v && !has_a {
        return Err(EngineError::Other("no destination track for this media (check source patching)".into()));
    }
    let src_size = match &pi.kind {
        ItemKind::Media(m) => m.info.video.as_ref().map(|v| (v.width, v.height)),
        ItemKind::Sequence(q) => Some((q.settings.width, q.settings.height)),
        ItemKind::AdjustmentLayer { width, height, .. } => Some((*width, *height)),
        // A subclip shows its parent media's picture, so its anchor resolves
        // against the parent's size: without this a clip placed from a subclip
        // baked its anchor from the sequence frame instead (#4613 follow-up).
        ItemKind::Subclip { .. } => s.project.source_size(item),
        _ => None,
    }
    .unwrap_or((1920, 1080));
    // `None`: drawn in the pixels of the sequence it is placed in
    let src_par = s.project.source_par(item);
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let media = s.media.clone();
    let scaling = s.prefs.media.default_media_scaling.clone();
    let is_media = matches!(pi.kind, ItemKind::Media(_) | ItemKind::Subclip { .. });
    s.edit(label, |p, st| {
        let seq = p.sequence(seq_id).ok_or(EngineError::NoSequence)?;
        let rate = seq.settings.frame_rate;
        let frame = (seq.settings.width, seq.settings.height);
        let seq_par = seq.settings.par;
        let mut placements = Vec::new();
        let link = if has_v && has_a { Some(p.alloc_id()) } else { None };
        if let Some(vdest) = vdest.filter(|_| has_v) {
            let mut v = p.make_track_item(item, TrackKind::Video, at, range, rate).ok_or_else(|| bad(label, "bad item"))?;
            v.link = link;
            for e in &mut v.effects {
                resolve_auto_points(e, frame, src_size);
            }
            // the picture's size at its display aspect, in sequence pixels
            let shown = filmcraft_project::conformed_size(src_size, src_par.unwrap_or(seq_par), seq_par);
            if is_media && shown != (f64::from(frame.0), f64::from(frame.1)) {
                crate::settings::apply_media_scaling(&mut v, &scaling, frame, shown);
            }
            placements.push((vdest, v));
        }
        if let Some(adest) = adest.filter(|_| has_a) {
            let (arange, aat) = audio_split.unwrap_or((range, at));
            let mut a = p.make_track_item(item, TrackKind::Audio, aat, arange, rate).ok_or_else(|| bad(label, "bad item"))?;
            // Modify ▸ Audio Channels with several audio clips: one per clip, on the tracks below
            let clips: Vec<Vec<u16>> =
                p.resolve_media(item).and_then(|(_, m, _)| m.interpret.audio_channels.as_ref()).map(|m| m.clips.clone()).unwrap_or_default();
            let streams = p.resolve_media(item).map_or(1, |(_, m, _)| m.info.audio_streams.len());
            let specs = audio_placement_specs(&clips, streams);
            let first = p.sequence(seq_id).and_then(|q| q.audio_tracks.iter().position(|t| t.id == adest)).unwrap_or(0);
            // too few audio tracks below the destination: grow the sequence from the destination track
            let tracks = ensure_audio_tracks(p, seq_id, first, specs.len(), label)?;
            a.link = if link.is_none() && specs.len() > 1 { Some(p.alloc_id()) } else { link };
            for spec in specs {
                let tid = match spec.track_offset {
                    0 => &adest,
                    off => match first.checked_add(off).and_then(|i| tracks.get(i)) {
                        Some(t) => t,
                        None => continue,
                    },
                };
                let mut b = a.clone();
                b.audio_stream = spec.audio_stream;
                if spec.track_offset > 0 {
                    b.id = ClipId(p.alloc_id());
                }
                if spec.audio_stream > 0 {
                    b.source_channels.clear();
                }
                if let Some(chans) = spec.source_channels {
                    b.source_channels = chans;
                }
                placements.push((*tid, b));
            }
        }
        let snapshot = std::sync::Arc::new(p.clone());
        let snap = snapshot.clone();
        let durations = move |id: ItemId| crate::media_duration(&snapshot, &media, id);
        let starts = move |id: ItemId| crate::media_start(&snap, id);
        let min = rate.frame_duration();
        let mut next = p.next_id;
        let seq = p.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        let mut ctx = edit::EditCtx { next_id: &mut next, media_duration: &durations, media_start: &starts, min_duration: min };
        let span = placements.iter().map(|x| x.1.start).min().zip(placements.iter().map(|x| x.1.end()).max());
        let ids = if insert { edit::insert(seq, placements, &mut ctx)? } else { edit::overwrite(seq, placements, &mut ctx)? };
        if insert
            && st.ripple_sequence_markers
            && let Some((a, b)) = span
        {
            crate::sequence_tools::ripple_markers(&mut seq.markers, a, b - a);
        }
        p.next_id = next;
        st.selection = ids.clone();
        Ok(ids)
    })
}

/// How long an item runs on the Timeline without In/Out marks: its duration, or for a still (and a
/// generator without a length) Settings ▸ Timeline ▸ Still Image Default Duration.
pub(crate) fn full_duration(s: &Session, pi: &filmcraft_project::ProjectItem) -> Tick {
    match &pi.kind {
        ItemKind::Media(m)
            if matches!(m.info.kind, filmcraft_media::MediaKind::Still)
                || (matches!(m.info.kind, filmcraft_media::MediaKind::Synthetic) && m.info.duration.0 <= 0) =>
        {
            s.prefs.timeline.still_duration(s.sequence_rate())
        }
        _ => pi.duration(),
    }
}

pub(crate) fn source_range(s: &Session) -> Option<(ItemId, TimeRange)> {
    let item = s.state.source_item?;
    let pi = s.project.item(item)?;
    let dur = match &pi.kind {
        ItemKind::Media(m) if matches!(m.info.kind, filmcraft_media::MediaKind::Still) => s.prefs.timeline.still_duration(s.sequence_rate()),
        _ => pi.duration(),
    };
    let (mi, mo) = match &pi.kind {
        ItemKind::Media(m) => (m.mark_in, m.mark_out),
        ItemKind::Sequence(q) => (q.mark_in, q.mark_out),
        _ => (None, None),
    };
    // a subclip shows its range of the parent's media (its clips use the parent's media time)
    if let ItemKind::Subclip { range, .. } = &pi.kind {
        return Some((item, *range));
    }
    let start = mi.unwrap_or(Tick::ZERO);
    let rate = pi.frame_rate();
    let end = marked_end(mo, rate).unwrap_or(dur).min(if dur.0 > 0 { dur } else { Tick::MAX });
    Some((item, TimeRange::from_bounds(start, end.max(start + rate.frame_duration()))))
}

fn edit_at_source(s: &mut Session, insert: bool) -> Result<Value> {
    let (item, range) = source_range(s).ok_or_else(|| EngineError::Other("no source clip".into()))?;
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    // Three-point editing: sequence In wins over the playhead.
    let at = seq.mark_in.unwrap_or(s.playhead());
    let tg = s.targeting();
    let label = if insert { "Insert" } else { "Overwrite" };
    // split points: each channel takes its own range, offset by the difference of the In points;
    // without them both are the ordinary range at `at`
    let (vr, ar) = crate::sequence_tools::split_source_ranges(s, item, range)?;
    let base = vr.start.min(ar.start);
    let (vat, aat) = (at + (vr.start - base), at + (ar.start - base));
    let ids =
        place_item(s, ItemPlacement { item, range: vr, at: vat, vdest: tg.video_dest, adest: tg.audio_dest, insert, label, audio_split: Some((ar, aat)) })?;
    // the next edit follows what was placed: a clip runs at least a sequence frame however short its
    // source range, and a channel the split Ins offset can start between sequence frames
    if let Some(end) = placed_end(s, &ids) {
        s.set_playhead(s.sequence_rate().snap_nearest(end));
    }
    Ok(json!({"clips": ids.iter().map(|c| c.0).collect::<Vec<_>>()}))
}

/// Where clips just placed in the active sequence end: the end of the edit that placed them.
fn placed_end(s: &Session, ids: &[ClipId]) -> Option<Tick> {
    let q = s.active_sequence()?;
    ids.iter().filter_map(|c| q.find_item(*c).map(|(_, i)| i.end())).max()
}

fn marker_list_mut(s: &mut Session) -> Result<(ItemId, Tick)> {
    let seq = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    Ok((seq, s.playhead()))
}

/// Builds the command registry shared by the UI, CLI and control interfaces.
fn build() -> Vec<CommandSpec> {
    const FILE_IMPORT_ARGS: &str =
        r#"{"paths":[str],"bin":binId?,"imageSequence":bool?,"fps":f64? (image sequence only),"replace":bool?,"force":bool? (with replace),"importId":str?}"#;
    let mut v = vec![
        // ================= File =================
        cmd!("file.newProject", "Project…", ["File", "New"], Some("Cmd+Alt+N"), r#"{"name":str?,"path":str?,"force":bool?}"#, always, new_project),
        cmd!("file.openDemoProject", "Demo Project", ["File", "New"], None, r#"{"force":bool?}"#, always, |s, p| {
            let snapshot = snapshot_if_dirty(s, bool_p(p, "force").unwrap_or(false))?;
            let (p, seq) = crate::demo::demo_project(&s.media);
            s.project = std::sync::Arc::new(p);
            s.begin_document();
            s.demo_epoch = Some(s.document_epoch);
            s.history = Default::default();
            s.history.limit = 200;
            s.state = crate::Session::default().state;
            s.state.active_sequence = Some(seq);
            s.state.open_sequences = vec![seq];
            s.state.playheads.insert(seq, FrameRate::FPS_23_976.tick_of(4 * 24 + 6));
            if s.path.take().is_some() {
                s.previews.reset_temp();
            }
            s.revision += 1;
            s.saved_revision = s.revision;
            s.events.push(crate::Event::ProjectChanged { revision: s.revision });
            s.events.push(crate::Event::OpenSequence(seq));
            Ok(json!({"sequence": seq.0, "snapshot": snapshot}))
        }),
        cmd!(
            "file.newSequence",
            "Sequence…",
            ["File", "New"],
            Some("Cmd+N"),
            r#"{"name":str,"width":u32=1920,"height":u32=1080,"fps":f64=23.976,"sampleRate":u32=48000,"video":n=3,"audio":n=3,"mix":"Stereo|Mono|5.1|Adaptive"?,"trackType":"Standard|Mono|5.1|Adaptive"?,"fromItem":itemId?,"fromItems":[itemId]?,"bin":binId?}"#,
            always,
            |s, p| s.edit_group("New Sequence", |s| {
                let bin = bin_p(s, p, "file.newSequence")?;
                // `fromItems` is `fromItem` for a list: the first sets the sequence, the rest follow it back to back
                let mut from_ids: Vec<ItemId> = match p.get("fromItems") {
                    None => Vec::new(),
                    Some(l) => l
                        .as_array()
                        .and_then(|a| a.iter().map(|v| v.as_u64().map(ItemId)).collect())
                        .ok_or_else(|| bad("file.newSequence", "`fromItems` must be a list of item ids"))?,
                };
                if let Some(one) = item_p(p, "fromItem") {
                    from_ids.insert(0, one);
                }
                let mut st = SequenceSettings::default();
                // a subclip's picture and rate are those of the media its chain of subclips ends in
                if let Some((_, from, _)) = from_ids.first().and_then(|i| s.project.resolve_media(*i)) {
                    st = default_seq_settings_for(from);
                }
                if let Some(w) = checked_u32_p(p, "width", "file.newSequence")? {
                    st.width = w;
                }
                if let Some(h) = checked_u32_p(p, "height", "file.newSequence")? {
                    st.height = h;
                }
                if let Some(fps) = fps_p(p, "file.newSequence")? {
                    st.frame_rate = fps;
                }
                if let Some(sr) = checked_u32_p(p, "sampleRate", "file.newSequence")? {
                    st.sample_rate = sr;
                }
                if let Some(m) = str_p(p, "mix") {
                    st.audio_master =
                        crate::mixer::channels_from(m).ok_or_else(|| bad("file.newSequence", format!("unknown mix `{m}` (Stereo, Mono, 5.1, Adaptive)")))?;
                }
                let track_type = match str_p(p, "trackType") {
                    Some(t) => Some(
                        crate::mixer::channels_from(t)
                            .ok_or_else(|| bad("file.newSequence", format!("unknown track type `{t}` (Standard, Mono, 5.1, Adaptive)")))?,
                    ),
                    None => None,
                };
                st.preset = format!("{}x{} {}", st.width, st.height, st.frame_rate.label());
                st.validate().map_err(|e| bad("file.newSequence", e))?;
                let nv = checked_u32_p(p, "video", "file.newSequence")?.unwrap_or(3);
                let na = checked_u32_p(p, "audio", "file.newSequence")?.unwrap_or(3);
                if nv > 256 || na > 256 {
                    return Err(bad("file.newSequence", "at most 256 video and 256 audio tracks are supported"));
                }
                let n = s.project.sequences().count() + 1;
                let name = str_p(p, "name").map(str::to_string).unwrap_or_else(|| format!("Sequence {n:02}"));
                let seq_label = s.prefs.labels.defaults.sequence;
                let id = s.edit("New Sequence", |pr, st2| {
                    let id = pr.new_sequence(&name, st, nv as usize, na as usize, bin);
                    if let Some(it) = pr.item_mut(id) {
                        it.label = seq_label;
                    }
                    if let (Some(c), Some(q)) = (track_type, pr.sequence_mut(id)) {
                        q.audio_tracks.iter_mut().for_each(|t| t.channels = c);
                    }
                    st2.active_sequence = Some(id);
                    if !st2.open_sequences.contains(&id) {
                        st2.open_sequences.push(id);
                    }
                    Ok(id)
                })?;
                if let Some((&from, rest)) = from_ids.split_first() {
                    let dur = s.project.item(from).map(|i| i.duration()).unwrap_or_default();
                    let tg = s.targeting();
                    let ids = place_item(
                        s,
                        ItemPlacement {
                            item: from,
                            range: TimeRange::new(Tick::ZERO, dur),
                            at: Tick::ZERO,
                            vdest: tg.video_dest,
                            adest: tg.audio_dest,
                            insert: false,
                            label: "New Sequence From Clip",
                            audio_split: None,
                        },
                    )?;
                    if !rest.is_empty() {
                        let end = placed_end(s, &ids).unwrap_or_default();
                        place_items(s, &json!({"time": end.0}), &json!(rest.iter().map(|i| i.0).collect::<Vec<_>>()))?;
                    }
                }
                s.events.push(crate::Event::OpenSequence(id));
                Ok(json!({"sequence": id.0}))
            })
        ),
        cmd!("file.newBin", "Bin", ["File", "New"], Some("Cmd+B"), r#"{"name":str,"parent":binId?}"#, always, |s, p| {
            let n = str_p(p, "name").unwrap_or("New Bin").to_string();
            let parent = u64_p(p, "parent").map(filmcraft_project::BinId);
            let id = s.edit("New Bin", |pr, _| Ok(pr.add_bin(&n, parent)))?;
            Ok(json!({"bin": id.0}))
        }),
        cmd!("file.newAdjustmentLayer", "Adjustment Layer…", ["File", "New"], None, r#"{"seconds":f64=5,"bin":binId?}"#, always, |s, p| {
            let bin = bin_p(s, p, "file.newAdjustmentLayer")?;
            let st = s.active_sequence().map(|q| q.settings.clone()).unwrap_or_default();
            let secs = f64_p(p, "seconds").unwrap_or(5.0);
            let id = s.edit("New Adjustment Layer", |pr, st2| {
                let id = pr.add_item(
                    "Adjustment Layer",
                    Label::Lavender,
                    ItemKind::AdjustmentLayer { width: st.width, height: st.height, rate: st.frame_rate, duration: Tick::from_seconds_f64(secs) },
                    bin,
                );
                st2.project_selection = vec![id];
                Ok(id)
            })?;
            Ok(json!({"item": id.0}))
        }),
        cmd!("file.newBarsAndTone", "Bars and Tone…", ["File", "New"], None, r#"{"seconds":f64=10,"bin":binId?}"#, always, |s, p| new_generator(
            s,
            Generator::BarsAndTone,
            "Bars and Tone",
            Label::Lavender,
            p
        )),
        cmd!("file.newBlackVideo", "Black Video…", ["File", "New"], None, r#"{"seconds":f64,"bin":binId?}"#, always, |s, p| new_generator(
            s,
            Generator::BlackVideo,
            "Black Video",
            Label::Lavender,
            p
        )),
        cmd!("file.newColorMatte", "Color Matte…", ["File", "New"], None, r##"{"color":"#rrggbb"?,"seconds":f64=5,"bin":binId?}"##, always, |s, p| {
            let c = str_p(p, "color").and_then(filmcraft_color::parse_hex).unwrap_or([0.1, 0.1, 0.1, 1.0]);
            new_generator(s, Generator::ColorMatte { color: c }, "Color Matte", Label::Lavender, p)
        }),
        cmd!("project.matteColor", "Color Matte Color…", [], None, r##"{"item":id?,"color":"#rrggbb"}"##, always, set_matte_color),
        cmd!("file.newCountingLeader", "Universal Counting Leader…", ["File", "New"], None, r#"{"bin":binId?}"#, always, |s, p| new_generator(
            s,
            Generator::CountingLeader,
            "Universal Counting Leader",
            Label::Lavender,
            p
        )),
        cmd!("file.newTransparentVideo", "Transparent Video…", ["File", "New"], None, r#"{"bin":binId?}"#, always, |s, p| new_generator(
            s,
            Generator::TransparentVideo,
            "Transparent Video",
            Label::Lavender,
            p
        )),
        cmd!(
            "file.importDemoFootage",
            "Demo Footage",
            ["File", "Import From"],
            None,
            r#"{"scene":"OceanSunset|Aurora|CityNight|Dunes|Plasma|Forest"}"#,
            always,
            |s, p| {
                let scenes: Vec<filmcraft_media::DemoScene> = match str_p(p, "scene") {
                    Some(n) => filmcraft_media::DemoScene::ALL.iter().copied().filter(|d| format!("{d:?}").eq_ignore_ascii_case(n)).collect(),
                    None => filmcraft_media::DemoScene::ALL.to_vec(),
                };
                let pool = s.media.clone();
                let ids = s.edit("Import Demo Footage", |pr, _| {
                    Ok(scenes
                        .iter()
                        .map(|sc| crate::demo::add_generator(pr, &pool, GeneratorSource::demo(*sc), sc.file_name(), Label::Iris, None))
                        .collect::<Vec<_>>())
                })?;
                Ok(json!({"items": ids.iter().map(|i| i.0).collect::<Vec<_>>()}))
            }
        ),
        cmd!("file.import", "Import…", ["File"], Some("Cmd+I"), FILE_IMPORT_ARGS, always, |s, p| {
            let bin = u64_p(p, "bin").map(filmcraft_project::BinId);
            let paths: Vec<String> = match p.get("paths").and_then(Value::as_array) {
                Some(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
                None => str_p(p, "path").map(|x| vec![x.to_string()]).unwrap_or_default(),
            };
            if paths.is_empty() {
                return Err(bad("file.import", "need `paths`"));
            }
            if p.get("fps").is_some_and(|fps| !fps.is_null() && !fps.is_number()) {
                return Err(bad("file.import", "fps must be a positive frame rate"));
            }
            let image_sequence_rate = fps_p(p, "file.import")?;
            // Validate before `replace` replaces the current project: a refusal must not discard it.
            reject_duplicate_import_paths(p, &paths)?;
            // `force` only matters with `replace`; the replaced project's snapshot is in the answer.
            // A retry of a deferred resumable import continues the project its first attempt
            // replaced instead of replacing it again and losing the recorded progress.
            let mut resumes = false;
            let mut snapshot = None;
            if let Some(id) = p.get("importId").and_then(Value::as_str)
                && let Some(progress) = s.import_progress.get(id).filter(|progress| progress.epoch == s.document_epoch)
            {
                resumes = true;
                snapshot = progress.snapshot.clone();
            }
            if bool_p(p, "replace").unwrap_or(false) && !resumes {
                // An id that already replaced the project and whose progress has retired is an expired
                // continuation: replacing again would discard the edits made to the project now open.
                let import_id = p.get("importId").and_then(Value::as_str);
                if let Some(id) = import_id
                    && s.replaced_by_import.contains(id)
                {
                    return Err(bad(
                        "file.import",
                        format!(
                            "import `{id}` already replaced the project once; it won't replace the project now open again: retry without `replace` to add the files to this project, or start a new import with a new importId"
                        ),
                    ));
                }
                let name = s.project.name.clone();
                let replaced = s.execute("file.newProject", json!({ "name": name, "force": bool_p(p, "force").unwrap_or(false) }))?;
                snapshot = replaced["snapshot"].as_str().map(str::to_owned);
                if let Some(id) = import_id {
                    if s.replaced_by_import.len() >= 256 {
                        s.replaced_by_import.clear();
                    }
                    s.replaced_by_import.insert(id.to_owned());
                }
            }
            let label = import_label(&paths);
            let result = s.one_undo_step(&label, |s| import_paths(s, p, paths, bin, image_sequence_rate, snapshot.as_deref()));
            let mut out = match result {
                Ok(out) => out,
                Err(e) => {
                    if let Some(path) = snapshot.as_deref() {
                        return Err(EngineError::Other(format!("{e} (the replaced project's snapshot is {path})")));
                    }
                    return Err(e);
                }
            };
            if let Some(path) = &snapshot {
                out["snapshot"] = json!(path);
            }
            Ok(out)
        }),
        cmd!(
            "file.exportInterchange",
            "Export Interchange",
            [],
            None,
            r#"{"format":"edl|xml|fcpxml|otio|aaf|omf"=xml,"path":str,"sequence":id?}"#,
            has_seq,
            crate::interchange::export
        ),
        cmd!("file.exportEdl", "EDL…", ["File", "Export"], None, r#"{"path":str}"#, has_seq, |s, p| {
            let mut q = p.clone();
            q["format"] = json!("edl");
            crate::interchange::export(s, &q)
        }),
        cmd!("file.exportFcp7Xml", "Final Cut Pro XML…", ["File", "Export"], None, r#"{"path":str}"#, has_seq, |s, p| {
            let mut q = p.clone();
            q["format"] = json!("xml");
            crate::interchange::export(s, &q)
        }),
        cmd!("file.exportFcpxml", "FCPXML…", ["File", "Export"], None, r#"{"path":str}"#, has_seq, |s, p| {
            let mut q = p.clone();
            q["format"] = json!("fcpxml");
            crate::interchange::export(s, &q)
        }),
        cmd!("file.exportOtio", "OpenTimelineIO…", ["File", "Export"], None, r#"{"path":str}"#, has_seq, |s, p| {
            let mut q = p.clone();
            q["format"] = json!("otio");
            crate::interchange::export(s, &q)
        }),
        cmd!(
            "file.exportAaf",
            "AAF…",
            ["File", "Export"],
            None,
            r#"{"path":str,"sequence":id?,"mixdownVideo":bool?,"mixdownFormat":"mov|mxf"?,"breakoutToMono":bool?,"audio":"embedded|separate|linked"?,"audioFormat":"wav|aiff|mxf"?,"sampleRate":int?,"bitDepth":"16|24"?,"trimAudio":bool?,"handles":frames?,"renderAudioEffects":bool?,"smallSectors":bool?}"#,
            has_seq,
            |s, p| crate::aaf_omf::export_aaf(s, p)
        ),
        cmd!(
            "file.exportOmf",
            "OMF…",
            ["File", "Export"],
            None,
            r#"{"path":str,"sequence":id?,"title":str?,"audio":"embedded|separate"?,"audioFormat":"wav|aiff"?,"sampleRate":int?,"bitDepth":"16|24"?,"trimAudio":bool?,"handles":frames?,"renderAudioEffects":bool?,"breakoutToMono":bool?}"#,
            has_seq,
            |s, p| crate::aaf_omf::export_omf(s, p)
        ),
        cmd!("file.importAaf", "Import AAF…", [], None, r#"{"path":str,"bin":binId?}"#, always, |s, p| {
            crate::aaf_omf::import_document(s, p, "file.importAaf")
        }),
        cmd!("file.save", "Save", ["File"], Some("Cmd+S"), r#"{"path":str?}"#, always, |s, p| {
            let path = str_p(p, "path").map(str::to_string).or_else(|| s.path.clone()).ok_or_else(|| bad("file.save", "no path (use Save As)"))?;
            write_project(s, &path, true)
        }),
        cmd!("file.saveAs", "Save As…", ["File"], Some("Cmd+Shift+S"), r#"{"path":str}"#, always, |s, p| {
            let path = str_p(p, "path").ok_or_else(|| bad("file.saveAs", "need `path`"))?.to_string();
            write_project(s, &path, true)
        }),
        cmd!("file.saveCopy", "Save a Copy…", ["File"], Some("Cmd+Alt+S"), r#"{"path":str}"#, always, |s, p| {
            let path = str_p(p, "path").ok_or_else(|| bad("file.saveCopy", "need `path`"))?.to_string();
            write_project(s, &path, false)
        }),
        cmd!("file.revert", "Revert", ["File"], None, "{}", has_saved_path, |s, _| {
            let path = s.path.clone().ok_or_else(|| bad("file.revert", "project was never saved"))?;
            let keep = s.state.active_sequence;
            // Revert discards the edits on purpose
            let r = open_project(s, &path, true)?;
            if let Some(k) = keep.filter(|k| s.project.sequence(*k).is_some()) {
                s.state.active_sequence = Some(k);
                s.state.open_sequences = vec![k];
            }
            Ok(r)
        }),
        cmd!("file.open", "Open Project…", ["File"], Some("Cmd+O"), r#"{"path":str,"force":bool?}"#, always, |s, p| {
            let path = str_p(p, "path").ok_or_else(|| bad("file.open", "need `path`"))?.to_string();
            open_project(s, &path, bool_p(p, "force").unwrap_or(false))
        }),
        cmd!("file.recover", "Recover Unsaved Changes…", ["File"], None, r#"{"id":str?}"#, has_recovery, |s, p| recover(s, str_p(p, "id"))),
        cmd!("file.discardRecovery", "Discard Unsaved Changes", [], None, r#"{"id":str?,"all":bool?}"#, has_recovery, |s, p| {
            let all = bool_p(p, "all").unwrap_or(false);
            let id = str_p(p, "id").map(str::to_string);
            let Some(per) = s.persistence.as_mut() else { return Ok(json!({"discarded": 0})) };
            let mut n = 0usize;
            let mut keep = Vec::new();
            let mut failure = None;
            for (i, c) in std::mem::take(&mut per.candidates).into_iter().enumerate() {
                let hit = all || id.as_deref().map_or(i == 0, |want| want == c.id);
                if hit && failure.is_none() {
                    match crate::autosave::discard_candidate(&c) {
                        Ok(()) => n = n.saturating_add(1),
                        Err(e) => {
                            failure = Some(EngineError::Other(format!("could not discard recovery session {}: {e}", c.id)));
                            keep.push(c);
                        }
                    }
                } else {
                    keep.push(c);
                }
            }
            per.candidates = keep;
            if let Some(e) = failure {
                return Err(e);
            }
            if n == 0 {
                return Err(bad("file.discardRecovery", "no such recovery session"));
            }
            Ok(json!({"discarded": n}))
        }),
        query!("file.recoveryList", "List Recoverable Sessions", "{}", |s, _| {
            Ok(s.persistence.as_ref().map(|p| p.candidates_json()).unwrap_or_else(|| json!([])))
        }),
        cmd!("file.autoSaveNow", "Auto Save Now", [], None, "{}", always, |s, _| {
            let per = s.persistence.as_ref().ok_or_else(|| EngineError::Other("auto-save is not running in this session".into()))?;
            let r = per.auto_save_now().map_err(EngineError::Other)?;
            s.poll_persistence();
            Ok(json!({"path": r.map(|p| p.to_string_lossy().into_owned())}))
        }),
        query!("file.autoSaveStatus", "Auto Save Status", "{}", |s, _| {
            let Some(per) = s.persistence.as_ref() else { return Ok(json!({"running": false, "prefs": s.prefs.auto_save})) };
            Ok(json!({
                "running": per.is_running(),
                "prefs": s.prefs.auto_save,
                "dataDir": per.data_dir,
                "sessionDir": per.session_dir,
                "autoSaveDir": auto_save_dir(s),
                "status": per.status,
                "lastAutoSaveAt": per.status.last_auto_save_unix.map(|u| per.local_time(u)),
                "lastJournalAt": per.status.last_journal_unix.map(|u| per.local_time(u)),
                "recoverable": per.candidates.len(),
            }))
        }),
        query!("file.listAutoSaves", "Browse Auto-Saves", r#"{"name":str?,"dir":str?}"#, |s, p| {
            // `name` and `dir`: another project's versions (e.g. the one a New/Open just replaced, from its `snapshot` path)
            let dir = match str_p(p, "dir") {
                None => auto_save_dir(s),
                // only an auto-save location: the current project's, or where a replaced project's snapshot went
                Some(d) => {
                    let d = std::path::PathBuf::from(d);
                    if d != auto_save_dir(s) && !s.snapshot_dirs.contains(&d) {
                        return Err(bad("file.listAutoSaves", "`dir` must be an auto-save folder: the project's own, or the one a `snapshot` went to"));
                    }
                    d
                }
            };
            let name = str_p(p, "name").map_or_else(|| auto_save_name(s), str::to_string);
            let files = filmcraft_format::autosave::list_auto_saves(&dir, &name);
            Ok(json!({"dir": dir, "files": files.iter().rev().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>()}))
        }),
        query!("prefs.get", "Get Preferences", r#"{"key":str?}"#, |s, p| match str_p(p, "key") {
            Some(k) => s.prefs.get(k).ok_or_else(|| bad("prefs.get", format!("unknown preference `{k}`"))),
            None => Ok(json!({"values": s.prefs.to_value(), "keys": s.prefs.keys()})),
        }),
        cmd!("prefs.set", "Set Preferences", [], None, r#"{"key":str,"value":any}|{"values":{key:value}}"#, always, |s, p| {
            let mut next = s.prefs.clone();
            if let Some(k) = str_p(p, "key") {
                refuse_agent_settings("prefs.set", k)?;
                next.set(k, p.get("value").cloned().ok_or_else(|| bad("prefs.set", "need `value`"))?).map_err(|e| bad("prefs.set", e))?;
            }
            if let Some(m) = p.get("values").and_then(Value::as_object) {
                for (k, v) in m {
                    refuse_agent_settings("prefs.set", k)?;
                    next.set(k, v.clone()).map_err(|e| bad("prefs.set", e))?;
                }
            }
            s.set_prefs(next).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
            Ok(s.prefs.to_value())
        }),
        cmd!("prefs.reset", "Reset Preferences", [], None, r#"{"category":str?}"#, always, |s, p| {
            let next = match str_p(p, "category") {
                Some(c) => {
                    refuse_agent_settings("prefs.reset", c)?;
                    let mut n = s.prefs.clone();
                    n.reset_category(c).map_err(|e| bad("prefs.reset", e))?;
                    n
                }
                // Everything else back to its defaults; the agent settings stay the person's.
                None => crate::autosave::Preferences { integrations: s.prefs.integrations.clone(), ..Default::default() },
            };
            s.set_prefs(next).map_err(|e| EngineError::Other(format!("saving preferences: {e}")))?;
            Ok(s.prefs.to_value())
        }),
        cmd!(
            "file.exportMedia",
            "Media…",
            ["File", "Export"],
            None,
            r#"{"path":str,"preset":str?,"settings":ExportSettings?,"format":"h264|hevc|prores|dnxhr|apv|mjpeg|uncompressed|mxf-op1a|mxf-opatom|png|tiff|bmp|jpg|tga|dpx|exr|gif|wav|aiff|aac|mp3|flac"?,"audioCodec":"auto|aac|pcm|flac"?,"flacLevel":0..8=5,"width":u32?,"height":u32?,"fps":f64?,"bitrateKbps":u32?,"bitrateMode":"cbr|vbr1Pass|vbr2Pass|crf|cqp"?,"crf":0..51=23,"qp":0..51?,"multipass":bool?,"spatialAq":bool?,"lookahead":u32?,"hardwareEncoding":"off|auto"?,"scale":f32=1,"audio":bool=true,"quality":0..100,"burnCaptions":bool=false,"alpha":bool=false,"exrCompression":"none|rle|zips|zip"?,"captionSidecar":"srt|vtt|scc|mcc|stl|ttml|dfxp"?,"captionSidecarEveryFrame":bool=false,"loudnessLufs":f64?,"proresProfile":"proxy|lt|standard|hq|4444|4444xq"?,"dnxProfile":"lb|sq|hq|hqx"?,"apvProfile":"422-10|422-12|444-10|444-12|4444-10|4444-12|400-10"?,"uncompressedPixelFormat":"uyvy8|v210|rgb24"?,"h264Profile":"baseline|main|high|high10"?,"h264IntraOnly":bool=false,"mxfVideoCodec":"dnxhr|proRes|h264"?,"sequence":id?,"range":"entire|inOut|workArea|custom"?,"startSeconds":f64?,"endSeconds":f64?,"wait":bool=false}"#,
            has_seq,
            crate::export_tools::export_media
        ),
        query!("jobs.list", "List Jobs", "{}", |s, _| Ok(Value::Array(s.jobs.iter().map(|j| crate::export_tools::job_json(s, j)).collect()))),
        query!("perf.stats", "Performance Statistics", "{}", |s, _| Ok(crate::perf::stats(s))),
        cmd!("jobs.cancel", "Cancel Job", [], None, r#"{"job":id}"#, always, |s, p| {
            let id = checked_u64_p(p, "job").ok_or_else(|| bad("jobs.cancel", "need `job`"))?;
            {
                let j = s.jobs.iter().find(|j| j.id == id).ok_or_else(|| bad("jobs.cancel", "no such job"))?;
                j.progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            crate::stabilizer::cancel_job(s, id);
            Ok(Value::Null)
        }),
        // ================= Edit =================
        cmd!("edit.undo", "Undo", ["Edit"], Some("Cmd+Z"), "{}", can_undo, |s, _| Ok(json!({"undone": s.undo()}))),
        cmd!("edit.redo", "Redo", ["Edit"], Some("Cmd+Shift+Z"), "{}", can_redo, |s, _| Ok(json!({"redone": s.redo()}))),
        // the History panel menu; neither one changes the project or its unsaved state
        cmd!("history.deleteRedoable", "Delete Redoable Actions", [], None, "{}", can_redo, |s, _| Ok(json!({"deleted": s.history.delete_redoable()}))),
        cmd!("history.clear", "Clear History", [], None, "{}", has_history, |s, _| Ok(json!({"deleted": s.history.clear()}))),
        cmd!("edit.cut", "Cut", ["Edit"], Some("Cmd+X"), "{}", has_clips_or_captions, |s, _| {
            if s.state.selection.is_empty() {
                crate::captions::copy(s);
                let caps = s.state.caption_selection.clone();
                crate::captions::delete(s, &caps, false)?;
                return Ok(Value::Null);
            }
            copy_selection(s);
            let sel = with_links(s, &s.state.selection.clone());
            s.edit_sequence("Cut", |q, _, st| {
                edit::delete_items(q, &sel);
                st.selection.clear();
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("edit.copy", "Copy", ["Edit"], Some("Cmd+C"), "{}", has_clips_or_captions, |s, _| {
            if s.state.selection.is_empty() {
                return Ok(json!({"copied": crate::captions::copy(s)}));
            }
            copy_selection(s);
            Ok(json!({"copied": s.state.clipboard.len()}))
        }),
        cmd!("edit.paste", "Paste", ["Edit"], Some("Cmd+V"), "{}", has_clipboard, |s, _| paste(s, false)),
        cmd!("edit.pasteInsert", "Paste Insert", ["Edit"], Some("Cmd+Shift+V"), "{}", has_clipboard, |s, _| paste(s, true)),
        cmd!(
            "edit.clear",
            "Clear",
            ["Edit"],
            Some("Backspace"),
            r#"{"clips":[id]?,"clip":id?} (explicit clips work without a selection)"#,
            has_any_selection,
            |s, p| {
                let target = target_clips_p(s, p, "edit.clear")?;
                if target.is_none() && s.state.selection.is_empty() {
                    // a selected transition (clicked in the Timeline) goes, as a clip would
                    if !s.state.transition_selection.is_empty() {
                        let ids = s.state.transition_selection.clone();
                        return remove_transitions(s, &ids, "Clear");
                    }
                    // a selected gap closes, as in Premiere Pro (#648, #668)
                    if s.state.caption_selection.is_empty()
                        && let Some(g) = s.state.gap_selection
                    {
                        return ripple_delete_gap(s, g);
                    }
                    let caps = s.state.caption_selection.clone();
                    return crate::captions::delete(s, &caps, false);
                }
                // An Alt selection is already exact; explicit targets keep the command's linked behavior.
                let sel = match target {
                    Some(clips) => with_links(s, &clips),
                    None => s.state.selection.clone(),
                };
                let caps = if clips_and_captions_selected(s, p) { s.state.caption_selection.clone() } else { Default::default() };
                s.edit_sequence("Clear", |q, _, st| {
                    edit::delete_items(q, &sel);
                    st.selection.clear();
                    let live = deletable_captions(q, &caps);
                    if !live.is_empty() {
                        edit::captions::delete_captions(q, &live, false)?;
                    }
                    st.caption_selection.retain(|c| q.find_caption(*c).is_some());
                    Ok(())
                })?;
                Ok(Value::Null)
            }
        ),
        cmd!(
            "edit.rippleDelete",
            "Ripple Delete",
            ["Edit"],
            Some("Shift+Delete"),
            r#"{"clips":[id]?,"clip":id?} (explicit clips work without a selection)"#,
            has_clip_or_caption_selection,
            |s, p| {
                let target = target_clips_p(s, p, "edit.rippleDelete")?;
                if target.is_none() && s.state.selection.is_empty() {
                    if s.state.caption_selection.is_empty()
                        && let Some(g) = s.state.gap_selection
                    {
                        return ripple_delete_gap(s, g);
                    }
                    let caps = s.state.caption_selection.clone();
                    return crate::captions::delete(s, &caps, true);
                }
                let sel = match target {
                    Some(clips) => with_links(s, &clips),
                    None => s.state.selection.clone(),
                };
                let caps = if clips_and_captions_selected(s, p) { s.state.caption_selection.clone() } else { Default::default() };
                s.edit_sequence("Ripple Delete", |q, _, st| {
                    let spans = edit::ripple_delete_items(q, &sel)?;
                    if st.ripple_sequence_markers {
                        for r in spans.iter().rev() {
                            crate::sequence_tools::ripple_markers(&mut q.markers, r.end(), -r.duration);
                        }
                    }
                    st.selection.clear();
                    let live = deletable_captions(q, &caps);
                    if !live.is_empty() {
                        edit::captions::delete_captions(q, &live, true)?;
                    }
                    st.caption_selection.retain(|c| q.find_caption(*c).is_some());
                    Ok(())
                })?;
                Ok(Value::Null)
            }
        ),
        cmd!("edit.rippleDeleteHead", "Ripple Delete Head Frame", ["Edit"], None, r#"{"clips":[id]?,"clip":id?}"#, has_selection, |s, p| {
            // #1357: remove the head — from each selected clip's in point through the playhead —
            // and ripple the sequence closed. Linked clips ripple as one group (the engine's
            // group trim moves every member's in point by one delta and shifts the synced
            // tracks once). The playhead past every member's out point deletes the group whole.
            let ph = s.playhead();
            let clips = with_links(s, &target_clips_p(s, p, "edit.rippleDeleteHead")?.unwrap_or_else(|| s.state.selection.clone()));
            // groups keyed by link id (unlinked clips: their own id)
            let mut groups: Vec<(u64, Vec<ClipId>)> = Vec::new();
            {
                let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
                for c in &clips {
                    let (_, item) = q.find_item(*c).ok_or_else(|| EngineError::Other("clip not in the active sequence".into()))?;
                    if (ph - item.start) <= Tick::ZERO {
                        return Err(EngineError::Other("the playhead is at or before the clip's in point".into()));
                    }
                    let key = item.link.unwrap_or(c.0);
                    match groups.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, members)) => members.push(*c),
                        None => groups.push((key, vec![*c])),
                    }
                }
            }
            s.edit_sequence("Ripple Delete Head Frame", |q, ctx, st| {
                for (_, members) in &groups {
                    let live: Vec<(ClipId, Tick, Tick)> = members.iter().filter_map(|c| q.find_item(*c).map(|(_, i)| (*c, i.start, i.duration))).collect();
                    if live.is_empty() {
                        continue;
                    }
                    let head = live.iter().map(|(_, s, _)| (ph - *s).max(Tick::ZERO)).max().unwrap_or(Tick::ZERO);
                    let all_whole = live.iter().all(|(_, _, d)| head >= *d);
                    let ids: Vec<ClipId> = live.iter().map(|(c, _, _)| *c).collect();
                    if all_whole {
                        let spans = edit::ripple_delete_items(q, &ids)?;
                        if st.ripple_sequence_markers {
                            for r in spans.iter().rev() {
                                crate::sequence_tools::ripple_markers(&mut q.markers, r.end(), -r.duration);
                            }
                        }
                        continue;
                    }
                    let start = live.iter().map(|(_, s, _)| *s).min().unwrap_or(ph);
                    // the group trim may apply less than `head` (media limits, video frame grid)
                    let applied = edit::ripple_trim_group(q, &ids, Edge::In, head, ctx)?;
                    if st.ripple_sequence_markers {
                        // the head [start, start + applied) closes: later markers move back by it
                        crate::sequence_tools::ripple_markers(&mut q.markers, start + applied, Tick::ZERO - applied);
                    }
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("edit.selectAll", "Select All", ["Edit"], Some("Cmd+A"), "{}", has_seq, |s, _| {
            let all: Vec<ClipId> = s.active_sequence().map(|q| q.all_tracks().flat_map(|t| t.items.iter().map(|i| i.id)).collect()).unwrap_or_default();
            // captions too, so they can all be converted to graphics at once (#1912)
            let caps: Vec<ClipId> =
                s.active_sequence().map(|q| q.caption_tracks.iter().flat_map(|t| t.captions.iter().map(|c| c.id)).collect()).unwrap_or_default();
            s.state.selection = all;
            s.state.caption_selection = caps;
            s.state.gap_selection = None;
            Ok(json!({"selected": s.state.selection.len()}))
        }),
        cmd!("edit.deselectAll", "Deselect All", ["Edit"], Some("Cmd+Shift+A"), "{}", always, |s, _| {
            s.state.selection.clear();
            s.state.caption_selection.clear();
            s.state.gap_selection = None;
            Ok(Value::Null)
        }),
        cmd!("edit.duplicate", "Duplicate", ["Edit"], Some("Cmd+Shift+/"), "{}", has_project_selection, |s, _| {
            let sel = s.state.project_selection.clone();
            let ids = s.edit("Duplicate", |p, st| {
                let mut out = Vec::new();
                for id in sel {
                    if let Some(copy) = p.duplicate_item(id) {
                        copy.name.push_str(" Copy");
                        // in Freeform view the copy gets a card of its own, not one on top of its
                        // source's or in its source's stack
                        copy.metadata.retain(|k, _| !crate::project_panel::is_freeform_key(k));
                        out.push(copy.id);
                    }
                }
                st.project_selection = out.clone();
                Ok(out)
            })?;
            Ok(json!({"items": ids.iter().map(|i| i.0).collect::<Vec<_>>()}))
        }),
        cmd!(
            "edit.label",
            "Label",
            [],
            None,
            r##"{"label":"preset|#RRGGBB","clips":[id]?,"items":[id]?,"sequence":id?,"saveColor":bool?}"##,
            always,
            |s, p| {
                let text = str_p(p, "label").ok_or_else(|| bad("edit.label", "need a preset name or hex color"))?;
                let preset = Label::from_color_name(text);
                let custom = filmcraft_project::HexColor::parse(text);
                if preset.is_none() && custom.is_none() {
                    return Err(bad("edit.label", "unknown label; use a preset or #RRGGBB"));
                }
                let explicit = p.get("clips").is_some() || p.get("items").is_some();
                let clips: Vec<ClipId> = match p.get("clips") {
                    Some(v) => serde_json::from_value(v.clone()).map_err(|_| bad("edit.label", "clips must be an array of ids"))?,
                    None => {
                        if explicit {
                            Vec::new()
                        } else {
                            s.state.selection.clone()
                        }
                    }
                };
                let items: Vec<ItemId> = match p.get("items") {
                    Some(v) => serde_json::from_value(v.clone()).map_err(|_| bad("edit.label", "items must be an array of ids"))?,
                    None => {
                        if explicit {
                            Vec::new()
                        } else {
                            s.state.project_selection.clone()
                        }
                    }
                };
                let seq = match p.get("sequence") {
                    Some(v) => Some(ItemId(v.as_u64().ok_or_else(|| bad("edit.label", "sequence must be an id"))?)),
                    None => s.state.active_sequence,
                };
                let save = match p.get("saveColor") {
                    Some(v) => v.as_bool().ok_or_else(|| bad("edit.label", "saveColor must be boolean"))?,
                    None => false,
                };
                if save && custom.is_none() {
                    return Err(bad("edit.label", "saveColor requires a hex color"));
                }
                s.edit("Label", |pr, _| {
                    if let Some(color) = custom.filter(|_| save)
                        && !pr.custom_colors.contains(&color)
                    {
                        if pr.custom_colors.len() >= 64 {
                            return Err(bad("edit.label", "the project already has 64 custom colors"));
                        }
                        pr.custom_colors.push(color);
                    }
                    for i in &items {
                        let it = pr.item_mut(*i).ok_or_else(|| bad("edit.label", "project item no longer exists"))?;
                        if let Some(preset) = preset {
                            it.label = preset;
                        }
                        it.custom_label_color = custom;
                    }
                    if !clips.is_empty() {
                        let q = seq.and_then(|id| pr.sequence_mut(id)).ok_or(EngineError::NoSequence)?;
                        for c in &clips {
                            let (_, it) = q.find_item_mut(*c).ok_or_else(|| bad("edit.label", "clip no longer exists"))?;
                            if let Some(preset) = preset {
                                it.label = preset;
                            }
                            it.custom_label_color = custom;
                        }
                    }
                    Ok(())
                })?;
                Ok(Value::Null)
            }
        ),
        // ================= Clip =================
        cmd!("clip.rename", "Rename…", ["Clip"], None, r#"{"clip":id?,"clips":[id]?,"item":id?,"name":str?}"#, always, |s, p| {
            // a blank name is refused, as the Project panel's inline rename keeps the old one
            let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("clip.rename", "need a non-empty `name`"))?.to_string();
            let item = item_p(p, "item");
            // `clips` renames them all (a linked picture and sound, as Clip ▸ Rename… does)
            let clips: Vec<ClipId> = match p.get("clips").and_then(Value::as_array) {
                // an explicit list is renamed as a whole: one entry that is not a clip id refuses it
                Some(a) => a.iter().map(|v| v.as_u64().map(ClipId)).collect::<Option<_>>().ok_or_else(|| bad("clip.rename", "`clips` must be clip ids"))?,
                None => clip_p(p, "clip").or_else(|| s.state.selection.first().copied()).into_iter().collect(),
            };
            // nothing to rename is refused before the edit, so no empty undo step is recorded
            if item.is_none() && clips.is_empty() {
                return Err(bad("clip.rename", "need a clip or an item"));
            }
            // OK on an unchanged name records no undo step and leaves the project unmodified
            let unchanged = match item {
                Some(i) => s.project.item(i).is_some_and(|it| it.name == name),
                None => s.active_sequence().is_some_and(|q| clips.iter().all(|c| q.find_item(*c).is_some_and(|(_, it)| it.name == name))),
            };
            if unchanged {
                return Ok(Value::Null);
            }
            let seq = s.state.active_sequence;
            s.edit("Rename", |pr, _| {
                if let Some(i) = item {
                    pr.item_mut(i).ok_or_else(|| bad("clip.rename", "no such item"))?.name = name;
                } else {
                    let q = seq.and_then(|q| pr.sequence_mut(q)).ok_or_else(|| bad("clip.rename", "no active sequence"))?;
                    for c in &clips {
                        q.find_item_mut(*c).ok_or_else(|| bad("clip.rename", "no such clip"))?.1.name = name.clone();
                    }
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!(
            "clip.speedDuration",
            "Speed/Duration…",
            ["Clip"],
            Some("Cmd+R"),
            r#"{"clips":[id]?,"speed":percent=100,"reverse":bool,"ripple":bool,"maintainPitch":bool? (Maintain Audio Pitch; unchanged when left out),"interpolation":"frameSampling|frameBlending|opticalFlow"?}"#,
            has_selection,
            |s, p| {
                // a `speed` that is present but not a number is an error, not "100 %"
                let speed = match p.get("speed") {
                    None | Some(Value::Null) => 100.0,
                    Some(v) => v.as_f64().ok_or_else(|| bad("clip.speedDuration", format!("`speed` must be a number (percent), got {v}")))?,
                } / 100.0;
                let reverse = bool_p(p, "reverse").unwrap_or(false);
                let ripple = bool_p(p, "ripple").unwrap_or(false);
                let maintain_pitch = bool_p(p, "maintainPitch");
                let interp = match str_p(p, "interpolation") {
                    Some(m) => Some(filmcraft_project::TimeInterpolation::from_name(m).ok_or_else(|| bad("clip.speedDuration", "unknown interpolation"))?),
                    None => None,
                };
                let sel = with_links(s, &clips_p(s, p));
                s.edit_sequence("Speed/Duration", |q, ctx, _| {
                    // a clip and its linked partners on other tracks change as one edit, so a ripple
                    // moves the later clips once
                    let place = |q: &filmcraft_project::Sequence, c: ClipId| q.find_item(c).map(|(t, i)| (t, i.link));
                    let mut groups: Vec<Vec<ClipId>> = Vec::new();
                    for c in &sel {
                        // a clip that is not there goes on alone, so the edit fails with "no such item"
                        let Some((track, link)) = place(q, *c) else {
                            groups.push(vec![*c]);
                            continue;
                        };
                        let joins = |g: &Vec<ClipId>| link.is_some() && g.iter().all(|o| place(q, *o).is_some_and(|(t, l)| l == link && t != track));
                        match groups.iter_mut().find(|g| joins(g)) {
                            Some(g) => g.push(*c),
                            None => groups.push(vec![*c]),
                        }
                    }
                    for group in &groups {
                        let unlocked: Vec<ClipId> =
                            group.iter().copied().filter(|c| q.find_item(*c).is_some_and(|(t, _)| q.track(t).is_some_and(|tr| !tr.locked))).collect();
                        if unlocked.is_empty() {
                            return Err(edit::EditError::Locked.into());
                        }
                        edit::set_speed_group(q, &unlocked, speed, reverse, ripple, ctx)?;
                    }
                    for c in &sel {
                        // a linked partner on a locked track keeps its speed (above) and how its sound
                        // follows that speed
                        let locked = q.find_item(*c).is_some_and(|(t, _)| q.track(t).is_some_and(|tr| tr.locked));
                        if let Some((_, it)) = q.find_item_mut(*c) {
                            if let Some(m) = interp {
                                it.time_interpolation = m;
                            }
                            if let Some(keep) = maintain_pitch.filter(|_| !locked) {
                                it.maintain_pitch = keep;
                            }
                        }
                    }
                    Ok(())
                })?;
                Ok(Value::Null)
            }
        ),
        // Each clip flips on its own, as in Premiere (#484): with one enabled and one disabled clip
        // selected, Enable swaps them rather than first making both the same.
        cmd!("clip.enable", "Enable", ["Clip"], Some("Shift+E"), r#"{"clips":[id]?}"#, has_selection, |s, p| {
            // An Alt selection is already exact (#3031); explicit targets keep the linked behavior.
            let mut sel = if p.get("clips").is_some() || p.get("clip").is_some() { with_links(s, &clips_p(s, p)) } else { s.state.selection.clone() };
            // a clip named twice must still flip once
            sel.sort();
            sel.dedup();
            s.edit_sequence("Enable", |q, _, _| {
                for c in &sel {
                    if let Some((_, i)) = q.find_item_mut(*c) {
                        i.enabled = !i.enabled;
                    }
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("clip.link", "Link", ["Clip"], Some("Cmd+L"), r#"{"clips":[id]?}"#, has_selection, |s, p| {
            let sel = clips_p(s, p);
            // Unlink when any selected clip is linked, as the menus say (#1103)
            let linked = link_unlinks(s, &sel);
            s.edit_sequence(if linked { "Unlink" } else { "Link" }, |q, ctx, _| {
                if linked {
                    let mut links = Vec::new();
                    for c in &sel {
                        if let Some((_, i)) = q.find_item_mut(*c) {
                            links.extend(i.link.take());
                        }
                    }
                    // a partner left alone in its link (one half unlinked on its own) is unlinked
                    // too: a one-member link would read as "linked" with nothing to follow
                    for l in links {
                        let members: Vec<ClipId> = q.all_tracks().flat_map(|t| t.items.iter()).filter(|i| i.link == Some(l)).map(|i| i.id).collect();
                        if let [lonely] = members[..]
                            && let Some((_, i)) = q.find_item_mut(lonely)
                        {
                            i.link = None;
                        }
                    }
                } else {
                    // each selected clip with its track kind, worked out once
                    type Spec = (ClipId, filmcraft_project::ItemId, filmcraft_time::TimeRange);
                    let (mut v_clips, mut audio_specs): (Vec<Spec>, Vec<Spec>) = (Vec::new(), Vec::new());
                    for c in &sel {
                        if let Some((tid, i)) = q.find_item(*c) {
                            if q.video_tracks.iter().any(|t| t.id == tid) {
                                v_clips.push((*c, i.item, i.range()));
                            } else {
                                audio_specs.push((*c, i.item, i.range()));
                            }
                        }
                    }
                    if !audio_specs.is_empty() && v_clips.len() > 1 {
                        let mut linked_audios = std::collections::HashSet::new();
                        for (vid, item_id, vrange) in &v_clips {
                            // Pair with overlapping audio clips from the same item, or overlapping audio clips if no same-item audio
                            let matching: Vec<ClipId> = audio_specs
                                .iter()
                                .filter(|(aid, aitem, arange)| !linked_audios.contains(aid) && aitem == item_id && arange.overlaps(vrange))
                                .map(|(aid, _, _)| *aid)
                                .collect();
                            let to_link = if !matching.is_empty() {
                                matching
                            } else {
                                audio_specs
                                    .iter()
                                    .filter(|(aid, _, arange)| !linked_audios.contains(aid) && arange.overlaps(vrange))
                                    .map(|(aid, _, _)| *aid)
                                    .collect()
                            };
                            // a video clip with no audio partner stays unlinked: a one-member link would read as "linked"
                            let l = (!to_link.is_empty()).then(|| ctx.alloc());
                            if let Some((_, vi)) = q.find_item_mut(*vid) {
                                vi.link = l;
                            }
                            for aid in to_link {
                                linked_audios.insert(aid);
                                if let Some((_, ai)) = q.find_item_mut(aid) {
                                    ai.link = l;
                                }
                            }
                        }
                        // selected audio clips with no overlapping video stay unlinked
                        for (aid, _, _) in audio_specs {
                            if !linked_audios.contains(&aid)
                                && let Some((_, ai)) = q.find_item_mut(aid)
                            {
                                ai.link = None;
                            }
                        }
                    } else {
                        let l = ctx.alloc();
                        for c in &sel {
                            if let Some((_, i)) = q.find_item_mut(*c) {
                                i.link = Some(l);
                            }
                        }
                    }
                }
                Ok(())
            })?;
            Ok(json!({"linked": !linked}))
        }),
        cmd!("clip.group", "Group", ["Clip"], Some("Cmd+G"), "{}", has_selection, |s, _| {
            let sel = s.state.selection.clone();
            s.edit_sequence("Group", |q, ctx, _| {
                let g = ctx.alloc();
                for c in &sel {
                    if let Some((_, i)) = q.find_item_mut(*c) {
                        i.group = Some(g);
                    }
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("clip.ungroup", "Ungroup", ["Clip"], Some("Cmd+Shift+G"), "{}", has_selection, |s, _| {
            let sel = s.state.selection.clone();
            s.edit_sequence("Ungroup", |q, _, _| {
                for c in &sel {
                    if let Some((_, i)) = q.find_item_mut(*c) {
                        i.group = None;
                    }
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("clip.scaleToFrameSize", "Scale to Frame Size", ["Clip", "Video Options"], None, "{}", has_selection, |s, _| {
            let sel = s.state.selection.clone();
            s.edit_sequence("Scale to Frame Size", |q, _, _| {
                for c in &sel {
                    if let Some((_, i)) = q.find_item_mut(*c) {
                        i.scale_to_frame = !i.scale_to_frame;
                    }
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!(
            "clip.audioGain",
            "Audio Gain…",
            ["Clip", "Audio Options"],
            Some("G"),
            r#"{"clips":[id]?,"mode":"set|adjust|normalizeMax|normalizeAll"?,"db":f64,"relative":bool?}"#,
            has_selection,
            |s, p| crate::mixer::audio_gain(s, p)
        ),
        query!("clip.audioPeak", "Audio Clip Peak Amplitude", r#"{"clips":[id]?}"#, |s, p| crate::mixer::audio_peak(s, p)),
        cmd!("clip.frameHold", "Add Frame Hold", ["Clip", "Video Options"], None, r#"{"clips":[id]?,"time":ticks?}"#, has_seq, |s, p| {
            crate::clip_ops::add_frame_hold(s, p)
        }),
        cmd!("clip.nest", "Nest…", ["Clip"], None, r#"{"name":str?}"#, has_selection, |s, p| nest(s, p)),
        // Reveal in Project (clip context menu) and Reveal Sequence in Project (Timeline tab menu):
        // select the item in the Project panel and show it there
        cmd!("clip.revealInProject", "Reveal in Project", [], None, r#"{"clip":id?}"#, has_seq, |s, p| {
            let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
            // the named or first selected clip, else the topmost clip under the playhead on a targeted track
            let item = clips_p(s, p)
                .iter()
                .find_map(|c| seq.find_item(*c).map(|(_, i)| i.item))
                .or_else(|| s.targeted_clip_at_playhead().map(|(_, clip)| clip.item))
                .ok_or_else(|| EngineError::Other("select a clip to reveal".into()))?;
            reveal_in_project(s, item)
        }),
        cmd!("sequence.revealInProject", "Reveal Sequence in Project", [], None, r#"{"item":id?}"#, has_seq, |s, p| {
            let item = item_p(p, "item").or(s.state.active_sequence).ok_or(EngineError::NoSequence)?;
            reveal_in_project(s, item)
        }),
        // ================= Sequence =================
        cmd!("sequence.open", "Open in Timeline", [], None, r#"{"item":id}"#, always, |s, p| {
            let id = item_p(p, "item").ok_or_else(|| bad("sequence.open", "need `item`"))?;
            s.project.sequence(id).ok_or_else(|| bad("sequence.open", "not a sequence"))?;
            s.state.active_sequence = Some(id);
            if !s.state.open_sequences.contains(&id) {
                s.state.open_sequences.push(id);
            }
            s.state.selection.clear();
            s.events.push(crate::Event::OpenSequence(id));
            Ok(Value::Null)
        }),
        cmd!("sequence.close", "Close Sequence", [], None, r#"{"item":id?}"#, has_seq, |s, p| {
            let id = item_p(p, "item").or(s.state.active_sequence).ok_or(EngineError::NoSequence)?;
            s.state.open_sequences.retain(|x| *x != id);
            if s.state.active_sequence == Some(id) {
                s.state.active_sequence = s.state.open_sequences.last().copied();
            }
            Ok(Value::Null)
        }),
        cmd!("sequence.closeOthers", "Close Other Timeline Panels", [], None, r#"{"item":id?}"#, has_seq, |s, p| {
            let id = item_p(p, "item").or(s.state.active_sequence).ok_or(EngineError::NoSequence)?;
            if !s.state.open_sequences.contains(&id) {
                return Err(bad("sequence.closeOthers", "that sequence is not open"));
            }
            let closed = s.state.open_sequences.len().saturating_sub(1);
            s.state.open_sequences = vec![id];
            if s.state.active_sequence != Some(id) {
                s.state.active_sequence = Some(id);
                s.state.selection.clear();
                s.events.push(crate::Event::OpenSequence(id));
            }
            Ok(json!({"closed": closed}))
        }),
        cmd!("sequence.moveTab", "Move Sequence Tab", [], None, r#"{"item":id?,"index":int}"#, has_seq, |s, p| {
            let id = item_p(p, "item").or(s.state.active_sequence).ok_or(EngineError::NoSequence)?;
            let to = u64_p(p, "index").ok_or_else(|| bad("sequence.moveTab", "need `index`"))?;
            let from = s.state.open_sequences.iter().position(|x| *x == id).ok_or_else(|| bad("sequence.moveTab", "that sequence is not open"))?;
            // past the end is the end
            let to = usize::try_from(to).unwrap_or(usize::MAX).min(s.state.open_sequences.len().saturating_sub(1));
            let tab = s.state.open_sequences.remove(from);
            s.state.open_sequences.insert(to, tab);
            Ok(json!({"index": to}))
        }),
        cmd!("sequence.addEdit", "Add Edit", ["Sequence"], Some("Cmd+K"), r#"{"time":ticks?}"#, has_seq, |s, p| {
            // a time between frames cuts on the nearest frame, as the playhead (always on one) does
            let t = s.sequence_rate().snap_nearest(time_p(s, p, "").unwrap_or(s.playhead()));
            // Like Premiere: selected clips under the playhead are cut, and only they (#164);
            // with none, the targeted tracks are.
            let sel = s.state.selection.clone();
            let selected_here =
                s.active_sequence().is_some_and(|q| sel.iter().any(|c| q.find_item(*c).is_some_and(|(_, it)| it.start < t && t < it.start + it.duration)));
            let n = if selected_here {
                s.edit_sequence("Add Edit", |q, ctx, _| Ok(add_edit(q, t, ctx, |_, c| sel.contains(&c))))?
            } else {
                let tg = s.targeting().targeted;
                s.edit_sequence("Add Edit", |q, ctx, _| Ok(add_edit(q, t, ctx, |tr, _| tg.is_empty() || tg.contains(&tr))))?
            };
            Ok(json!({"cuts": n.len()}))
        }),
        cmd!("sequence.addEditAllTracks", "Add Edit to All Tracks", ["Sequence"], Some("Cmd+Shift+K"), r#"{"time":ticks?}"#, has_seq, |s, p| {
            // a time between frames cuts on the nearest frame, as in sequence.addEdit
            let t = s.sequence_rate().snap_nearest(time_p(s, p, "").unwrap_or(s.playhead()));
            let n = s.edit_sequence("Add Edit to All Tracks", |q, ctx, _| {
                let mut n = add_edit(q, t, ctx, |_, _| true);
                n.extend(edit::captions::split_captions_at(q, &[], t, ctx));
                Ok(n)
            })?;
            Ok(json!({"cuts": n.len()}))
        }),
        cmd!("sequence.lift", "Lift", ["Sequence"], Some(";"), "{}", has_in_out, |s, _| {
            let r = in_out_range(s)?;
            let tg = s.targeting().targeted;
            let cut = s.edit_sequence("Lift", |q, ctx, st| {
                let cut = cut_range(q, &tg, r, ctx, st.copy_paste_sequence_markers);
                edit::lift(q, &tg, r, ctx);
                Ok(cut)
            })?;
            let copied = store_cut(s, cut);
            Ok(json!({"copied": copied}))
        }),
        cmd!("sequence.extract", "Extract", ["Sequence"], Some("'"), "{}", has_in_out, |s, _| {
            let r = in_out_range(s)?;
            let tg = s.targeting().targeted;
            let cut = s.edit_sequence("Extract", |q, ctx, st| {
                let cut = cut_range(q, &tg, r, ctx, st.copy_paste_sequence_markers);
                edit::extract(q, &tg, r, ctx);
                if st.ripple_sequence_markers {
                    crate::sequence_tools::ripple_markers(&mut q.markers, r.end(), -r.duration);
                }
                q.mark_in = None;
                q.mark_out = None;
                q.split = Default::default();
                Ok(cut)
            })?;
            let copied = store_cut(s, cut);
            s.set_playhead(r.start);
            Ok(json!({"copied": copied}))
        }),
        cmd!(
            "sequence.applyVideoTransition",
            "Apply Video Transition",
            ["Sequence"],
            Some("Cmd+D"),
            r#"{"clip":id?,"effect":"cross_dissolve|Cross Dissolve|…"?,"frames":i64?,"edge":"in"|"out"?,"align":"center"|"start"|"end"?,"params":{param:value}?,"reverse":bool?}"#,
            has_seq,
            |s, p| apply_transition(s, p, TrackKind::Video)
        ),
        cmd!(
            "sequence.applyAudioTransition",
            "Apply Audio Transition",
            ["Sequence"],
            Some("Cmd+Shift+D"),
            r#"{"clip":id?,"effect":"constant_power|Constant Power|…"?,"frames":i64?,"edge":"in"|"out"?,"align":"center"|"start"|"end"?,"params":{param:value}?,"reverse":bool?}"#,
            has_seq,
            |s, p| apply_transition(s, p, TrackKind::Audio)
        ),
        cmd!(
            "sequence.setTransition",
            "Edit Transition Settings",
            [],
            None,
            r#"{"transition":id,"effect":"transition id or name"?,"params":{param:value}?,"reverse":bool?,"reset":bool?,"duration":ticks?|"frames":n?,"align":"center"|"start"|"end"?|"start":ticks?,"merge":bool?,"begin":bool?}"#,
            has_seq,
            set_transition
        ),
        cmd!("sequence.removeTransition", "Clear Transition", [], None, r#"{"transitions":[id]?}"#, has_seq, |s, p| {
            let ids: Vec<TransitionId> = match p.get("transitions").or_else(|| p.get("transition")) {
                Some(v) => transition_ids_p(v).ok_or_else(|| bad("sequence.removeTransition", "`transitions` is a list of transition ids"))?,
                None => s.state.transition_selection.clone(),
            };
            if ids.is_empty() {
                return Err(bad("sequence.removeTransition", "no transition given or selected"));
            }
            remove_transitions(s, &ids, "Clear Transition")
        }),
        cmd!("sequence.closeGap", "Close Gap", ["Sequence"], None, r#"{"track":"V1"|id?,"time":ticks?}"#, has_seq, |s, p| {
            // Shortcuts and menus have no parameters. That form closes the selected gap (#1135),
            // or with none selected every gap between In and Out, as Premiere's Sequence ▸ Close
            // Gap does (#1986); explicit requests keep their existing track/time validation.
            if p.as_object().is_some_and(|p| p.is_empty()) {
                return match s.state.gap_selection {
                    Some(gap) => ripple_delete_gap(s, gap).map(|_| Value::Null),
                    None => close_sequence_gaps(s),
                };
            }
            let tr = track_p(s, p, "track", "sequence.closeGap")?.ok_or_else(|| bad("sequence.closeGap", "need `track`"))?;
            let t = time_p(s, p, "").unwrap_or(s.playhead());
            close_gap(s, tr, t)?;
            Ok(Value::Null)
        }),
        cmd!("sequence.snap", "Snap in Timeline", ["Sequence"], Some("S"), r#"{"on":bool?}"#, always, |s, p| {
            s.state.snapping = bool_p(p, "on").unwrap_or(!s.state.snapping);
            Ok(json!({"snapping": s.state.snapping}))
        }),
        cmd!("sequence.linkedSelection", "Linked Selection", ["Sequence"], None, r#"{"on":bool?}"#, always, |s, p| {
            s.state.linked_selection = bool_p(p, "on").unwrap_or(!s.state.linked_selection);
            Ok(json!({"linkedSelection": s.state.linked_selection}))
        }),
        cmd!("sequence.nestSequences", "Insert and overwrite sequences as nests or individual clips", [], None, r#"{"on":bool?}"#, always, |s, p| {
            let nest = bool_p(p, "on").unwrap_or(s.state.sequences_as_clips);
            s.state.sequences_as_clips = !nest;
            Ok(json!({"nest": nest}))
        }),
        cmd!(
            "sequence.addTracks",
            "Add Tracks…",
            ["Sequence"],
            None,
            r#"{"video":n=1,"audio":n=0,"submix":n=0,"videoAfter":"first"|"V2"|n?,"audioAfter":"first"|"A2"|n?,"submixAfter":"first"|"S1"|n?,"audioType":"standard|5.1|adaptive|mono"?,"submixType":"stereo|5.1|adaptive|mono"?}"#,
            has_seq,
            crate::sequence_tools::add_tracks
        ),
        cmd!("sequence.deleteTrack", "Delete Track", [], None, r#"{"track":"V3"|id}"#, has_seq, |s, p| {
            let tr = track_p(s, p, "track", "sequence.deleteTrack")?.ok_or_else(|| bad("sequence.deleteTrack", "need `track`"))?;
            s.edit_sequence("Delete Track", |q, _, _| {
                q.video_tracks.retain(|t| t.id != tr);
                q.audio_tracks.retain(|t| t.id != tr);
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!(
            "sequence.settings",
            "Sequence Settings…",
            ["Sequence"],
            None,
            r#"{"width":u32?,"height":u32?,"fps":f64?,"name":str?,"sampleRate":u32?,"mix":"Stereo|Mono|5.1|Adaptive"?,"dropFrame":bool?,"videoDisplay":"timecode|feet35|feet16|frames"?,"maxRenderQuality":bool?,"workingSpace":"rec709"|"rec2100-pq"|"rec2100-hlg"?,"wideGamut":bool?,"autoToneMap":bool?,"hlgSdr":"ootf"|"bt2446"?,"scaleMotion":bool=false}"#,
            has_seq,
            |s, p| {
                const CMD: &str = "sequence.settings";
                let id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
                // nothing to change: report the settings as `sequence.inspect` does, without an empty
                // undo step (#1540)
                if reports_only(CMD, p) {
                    let q = s.project.sequence(id).ok_or(EngineError::NoSequence)?;
                    return Ok(json!({"settings": q.settings}));
                }
                if !p.is_object() {
                    return Err(bad(CMD, "`params` must be an object"));
                }
                let fps = fps_p(p, CMD)?;
                let mix = match str_p(p, "mix") {
                    Some(m) => Some(crate::mixer::channels_from(m).ok_or_else(|| bad(CMD, format!("unknown mix `{m}` (Stereo, Mono, 5.1, Adaptive)")))?),
                    None => None,
                };
                let working = match str_p(p, "workingSpace") {
                    Some(w) => Some(filmcraft_color::WorkingSpace::parse(w).ok_or_else(|| bad(CMD, format!("unknown working space `{w}`")))?),
                    None => None,
                };
                let hlg_sdr = crate::color::hlg_sdr_param(p, CMD)?;
                let drop_frame = bool_p(p, "dropFrame");
                let display = match str_p(p, "videoDisplay") {
                    Some(d) => Some(
                        filmcraft_time::TimeDisplay::from_id(d)
                            .filter(|x| filmcraft_time::TimeDisplay::VIDEO.contains(x))
                            .ok_or_else(|| bad(CMD, format!("unknown videoDisplay `{d}` (timecode, feet35, feet16, frames)")))?,
                    ),
                    None => None,
                };
                let rate = fps.or_else(|| s.active_sequence().map(|q| q.settings.frame_rate)).unwrap_or(FrameRate::FPS_23_976);
                if drop_frame == Some(true) && !rate.supports_drop_frame() {
                    return Err(bad(CMD, format!("drop-frame timecode needs a 29.97, 59.94 or 119.88 fps timebase, not {rate}")));
                }
                let scale_motion = bool_p(p, "scaleMotion").unwrap_or(false);
                let p = p.clone();
                let scaled = s.edit_with_display_flag("Sequence Settings", |pr, _| {
                    let mut renamed = false;
                    if let Some(n) = str_p(&p, "name") {
                        let item = pr.item_mut(id).ok_or(EngineError::NoSequence)?;
                        renamed = item.name != n;
                        item.name = n.to_string();
                    }
                    let q = pr.sequence_mut(id).ok_or(EngineError::NoSequence)?;
                    let mut previous = q.settings.clone();
                    let old_size = (q.settings.width, q.settings.height);
                    if let Some(w) = checked_u32_p(&p, "width", CMD)? {
                        q.settings.width = w;
                    }
                    if let Some(h) = checked_u32_p(&p, "height", CMD)? {
                        q.settings.height = h;
                    }
                    if let Some(f) = fps {
                        q.settings.frame_rate = f;
                    }
                    if let Some(sr) = checked_u32_p(&p, "sampleRate", CMD)? {
                        q.settings.sample_rate = sr;
                    }
                    if let Some(m) = mix {
                        q.settings.audio_master = m;
                    }
                    if let Some(df) = drop_frame {
                        q.settings.drop_frame = df;
                    }
                    if let Some(d) = display {
                        q.settings.display = d;
                    }
                    if let Some(v) = bool_p(&p, "maxRenderQuality") {
                        q.settings.max_render_quality = v;
                    }
                    let c = &mut q.settings.color;
                    if let Some(w) = working {
                        c.working = w;
                    }
                    if let Some(v) = bool_p(&p, "wideGamut") {
                        c.wide_gamut = v;
                    }
                    if let Some(v) = bool_p(&p, "autoToneMap") {
                        c.auto_tone_map = v;
                    }
                    if let Some(h) = hlg_sdr {
                        c.hlg_sdr = h;
                    }
                    q.settings.working_space = q.settings.color.working.label().into();
                    q.settings.validate().map_err(|e| bad(CMD, e))?;
                    let new_size = (q.settings.width, q.settings.height);
                    let scaled = if scale_motion { edit::frame_size::scale_motion(q, old_size, new_size) } else { 0 };
                    let display_changed = previous.display != q.settings.display;
                    previous.display = q.settings.display;
                    Ok((scaled, display_changed && !renamed && scaled == 0 && previous == q.settings))
                })?;
                Ok(json!({"scaledClips": scaled}))
            }
        ),
        cmd!("sequence.renderEffectsInToOut", "Render Effects In to Out", ["Sequence"], Some("Enter"), r#"{"wait":bool=false}"#, has_seq, |s, p| {
            crate::previews::render(s, crate::previews::RenderMode::EffectsInToOut, p)
        }),
        cmd!("sequence.renderInToOut", "Render In to Out", ["Sequence"], None, r#"{"wait":bool=false}"#, has_seq, |s, p| {
            crate::previews::render(s, crate::previews::RenderMode::InToOut, p)
        }),
        cmd!("sequence.renderSelection", "Render Selection", ["Sequence"], None, r#"{"wait":bool=false}"#, has_selection, |s, p| {
            crate::previews::render(s, crate::previews::RenderMode::Selection, p)
        }),
        cmd!("sequence.renderAudio", "Render Audio", ["Sequence"], None, r#"{"wait":bool=false}"#, has_seq, |s, p| crate::previews::render_audio(s, p)),
        cmd!("sequence.deleteRenderFiles", "Delete Render Files", ["Sequence"], None, "{}", has_previews, |s, _| crate::previews::delete(s, false)),
        cmd!("sequence.deleteRenderFilesInToOut", "Delete Render Files In to Out", ["Sequence"], None, "{}", has_in_out, |s, _| {
            crate::previews::delete(s, true)
        }),
        query!("sequence.renderBar", "Render Bar", "{}", |s, _| crate::previews::bar_json(s)),
        // ================= Work area bar =================
        cmd!("sequence.workAreaBar", "Work Area Bar", [], None, r#"{"show":bool?}"#, has_seq, |s, p| {
            let shown = s.active_sequence().ok_or(EngineError::NoSequence)?.work_area.is_some();
            let show = bool_p(p, "show").unwrap_or(!shown);
            if show == shown {
                return Ok(json!({"show": show}));
            }
            let fd = s.sequence_rate().frame_duration();
            s.edit_sequence("Work Area Bar", |q, _, _| {
                // shown again, the bar spans the whole sequence
                q.work_area = show.then(|| TimeRange::from_bounds(Tick::ZERO, q.duration().max(fd)));
                Ok(())
            })?;
            Ok(json!({"show": show}))
        }),
        cmd!(
            "sequence.setWorkAreaIn",
            "Set Work Area Bar In Point",
            [],
            None,
            r#"{"time":ticks?,"frame":i64?,"seconds":f64?,"timecode":str?}"#,
            has_seq,
            |s, p| set_work_area_point(s, p, true)
        ),
        cmd!(
            "sequence.setWorkAreaOut",
            "Set Work Area Bar Out Point",
            [],
            None,
            r#"{"time":ticks?,"frame":i64?,"seconds":f64?,"timecode":str?}"#,
            has_seq,
            |s, p| set_work_area_point(s, p, false)
        ),
        cmd!("sequence.setWorkArea", "Set Work Area", [], None, r#"{"start":ticks,"end":ticks}"#, has_seq, |s, p| {
            const CMD: &str = "sequence.setWorkArea";
            let tick = |key: &str| p.get(key).and_then(Value::as_i64).map(Tick).ok_or_else(|| bad(CMD, format!("need `{key}` (ticks)")));
            let (start, end) = (tick("start")?, tick("end")?);
            if start < Tick::ZERO {
                return Err(bad(CMD, "`start` must not be negative"));
            }
            if end <= start {
                return Err(bad(CMD, "`end` must be after `start`"));
            }
            s.edit_sequence("Set Work Area", |q, _, _| {
                q.work_area = Some(TimeRange::from_bounds(start, end));
                Ok(())
            })?;
            Ok(json!({"start": start.0, "end": end.0}))
        }),
        cmd!("sequence.matchFrame", "Match Frame", ["Sequence"], Some("F"), "{}", has_seq, |s, _| {
            let t = s.playhead();
            let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
            let hit = seq.video_tracks.iter().rev().chain(seq.audio_tracks.iter()).find_map(|tr| tr.item_at(t).map(|i| (i.item, i.source_time_at(t))));
            let (item, st) = hit.ok_or_else(|| EngineError::Other("no clip at the playhead".into()))?;
            s.state.source_item = Some(item);
            s.state.source_playhead = st;
            s.events.push(crate::Event::OpenSource(item));
            Ok(json!({"item": item.0}))
        }),
        // ================= Markers =================
        cmd!(
            "markers.markIn",
            "Mark In",
            ["Markers"],
            Some("I"),
            r#"{"time":ticks?,"frame":i64?,"seconds":f64?,"timecode":str?,"target":"program|source"}"#,
            always,
            |s, p| mark(s, p, true)
        ),
        cmd!(
            "markers.markOut",
            "Mark Out",
            ["Markers"],
            Some("O"),
            r#"{"time":ticks?,"frame":i64?,"seconds":f64?,"timecode":str?,"target":"program|source"}"#,
            always,
            |s, p| mark(s, p, false)
        ),
        cmd!("markers.markClip", "Mark Clip", ["Markers"], Some("X"), "{}", has_seq, |s, _| {
            let t = s.playhead();
            let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
            let tg = s.targeting().targeted;
            let r = seq
                .all_tracks()
                .filter(|tr| tg.contains(&tr.id))
                .find_map(|tr| tr.item_at(t).map(|i| i.range()))
                .ok_or_else(|| EngineError::Other("no clip at the playhead".into()))?;
            let fd = s.sequence_rate().frame_duration();
            s.edit_sequence("Mark Clip", |q, _, _| {
                q.mark_in = Some(r.start);
                q.mark_out = Some(r.end() - fd);
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("markers.markSelection", "Mark Selection", ["Markers"], Some("/"), "{}", has_selection, |s, _| {
            let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
            let sel = s.state.selection.clone();
            let items: Vec<_> = sel.iter().filter_map(|c| seq.find_item(*c).map(|(_, i)| i.range())).collect();
            let a = items.iter().map(|r| r.start).min().unwrap_or_default();
            let b = items.iter().map(|r| r.end()).max().unwrap_or_default();
            let fd = s.sequence_rate().frame_duration();
            s.edit_sequence("Mark Selection", |q, _, _| {
                q.mark_in = Some(a);
                q.mark_out = Some(b - fd);
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        // With no In / Out mark, like Premiere: the start / end of the sequence (#208).
        cmd!("markers.goToIn", "Go to In", ["Markers"], Some("Shift+I"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.goToIn", p)? {
                return Ok(v);
            }
            s.active_sequence().ok_or(EngineError::NoSequence)?;
            if let Some(i) = s.active_sequence().map(|q| q.mark_in.unwrap_or(Tick::ZERO)) {
                s.set_playhead(i);
            }
            Ok(Value::Null)
        }),
        cmd!("markers.goToOut", "Go to Out", ["Markers"], Some("Shift+O"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.goToOut", p)? {
                return Ok(v);
            }
            s.active_sequence().ok_or(EngineError::NoSequence)?;
            if let Some(o) = s.active_sequence().map(|q| q.mark_out.unwrap_or_else(|| q.duration())) {
                s.set_playhead(o);
            }
            Ok(Value::Null)
        }),
        cmd!("markers.clearIn", "Clear In", ["Markers"], Some("Cmd+Shift+I"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.clearIn", p)? {
                return Ok(v);
            }
            s.edit_sequence("Clear In", |q, _, _| {
                q.mark_in = None;
                q.split.video_in = None;
                q.split.audio_in = None;
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("markers.clearOut", "Clear Out", ["Markers"], Some("Cmd+Shift+O"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.clearOut", p)? {
                return Ok(v);
            }
            s.edit_sequence("Clear Out", |q, _, _| {
                q.mark_out = None;
                q.split.video_out = None;
                q.split.audio_out = None;
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("markers.clearInOut", "Clear In and Out", ["Markers"], Some("Cmd+Shift+X"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.clearInOut", p)? {
                return Ok(v);
            }
            s.edit_sequence("Clear In and Out", |q, _, _| {
                q.mark_in = None;
                q.mark_out = None;
                q.split = Default::default();
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("colors.addCustom", "Add Custom Color", [], None, r#"{"color":hex,"name":str?}"#, always, crate::palette::add),
        cmd!(
            "markers.add",
            "Add Marker",
            ["Markers"],
            Some("M"),
            r#"{"target":"program|source","time":ticks?,"name":str?,"comment":str?,"color":label_or_hex?,"author":str?,"durationFrames":i64?}"#,
            always,
            |s, p| {
                if let Some(v) = crate::source_monitor::route(s, "markers.add", p)? {
                    return Ok(v);
                }
                let (_seq, ph) = marker_list_mut(s)?;
                let t = sequence_time_p(s, p, "", "markers.add")?.unwrap_or(ph);
                let name = str_p(p, "name").unwrap_or("").to_string();
                let comment = str_p(p, "comment").unwrap_or("").to_string();
                let (color, custom_color) = marker_color_p(p, "markers.add")?.unwrap_or((Label::Green, None));
                let author = marker_author_p(p, "markers.add")?.unwrap_or_default();
                let dur = match p.get("durationFrames").filter(|v| !v.is_null()) {
                    None => Tick::ZERO,
                    Some(value) => {
                        let frames = value
                            .as_i64()
                            .filter(|f| (0..=10_000_000).contains(f))
                            .ok_or_else(|| bad("markers.add", "durationFrames must be a whole number from 0 to 10000000"))?;
                        s.sequence_rate().tick_of(frames)
                    }
                };
                let id = s.edit_sequence("Add Marker", |q, ctx, _| {
                    let id = MarkerId(ctx.alloc());
                    q.markers.push(Marker {
                        url: String::new(),
                        author,
                        custom_color,
                        id,
                        start: t,
                        duration: dur,
                        name,
                        comment,
                        kind: MarkerKind::Comment,
                        color,
                    });
                    q.markers.sort_by_key(|m| m.start);
                    Ok(id)
                })?;
                Ok(json!({"marker": id.0}))
            }
        ),
        cmd!("markers.goNext", "Go to Next Marker", ["Markers"], Some("Shift+M"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.goNext", p)? {
                return Ok(v);
            }
            let t = s.playhead();
            s.active_sequence().ok_or(EngineError::NoSequence)?;
            if let Some(m) = s.active_sequence().and_then(|q| q.markers.iter().map(|m| m.start).find(|m| *m > t)) {
                s.set_playhead(m);
            }
            Ok(Value::Null)
        }),
        cmd!("markers.goPrev", "Go to Previous Marker", ["Markers"], Some("Cmd+Shift+M"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.goPrev", p)? {
                return Ok(v);
            }
            let t = s.playhead();
            s.active_sequence().ok_or(EngineError::NoSequence)?;
            if let Some(m) = s.active_sequence().and_then(|q| q.markers.iter().rev().map(|m| m.start).find(|m| *m < t)) {
                s.set_playhead(m);
            }
            Ok(Value::Null)
        }),
        cmd!("markers.clearCurrent", "Clear Selected Marker", ["Markers"], Some("Cmd+Alt+M"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.clearCurrent", p)? {
                return Ok(v);
            }
            let t = s.playhead();
            s.edit_sequence("Clear Marker", |q, _, _| {
                q.markers.retain(|m| m.start != t);
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!(
            "markers.exportCsv",
            "Export Markers as CSV…",
            ["Markers"],
            None,
            r#"{"path":str} (all markers in the active sequence)"#,
            has_seq,
            crate::marker_export::export
        ),
        cmd!("markers.clearAll", "Clear Markers", ["Markers"], Some("Cmd+Alt+Shift+M"), r#"{"target":"program|source"}"#, always, |s, p| {
            if let Some(v) = crate::source_monitor::route(s, "markers.clearAll", p)? {
                return Ok(v);
            }
            s.edit_sequence("Clear All Markers", |q, _, _| {
                q.markers.clear();
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!(
            "markers.edit",
            "Edit Marker…",
            [],
            None,
            r#"{"target":"program|source","sequence":id?,"item":id?,"marker":id|"markers":[id],"time":ticks?,"frame":i64?,"durationFrames":i64?,"name":str?,"comment":str?,"author":str?,"url":str?,"color":label_or_hex?,"kind":"comment|chapter|segmentation|webLink|flashCue"?}"#,
            always,
            |s, p| crate::marker_edit::run(s, p, false)
        ),
        cmd!(
            "markers.delete",
            "Delete Markers",
            [],
            None,
            r#"{"target":"program|source","sequence":id?,"item":id?,"marker":id|"markers":[id]}"#,
            always,
            |s, p| crate::marker_edit::run(s, p, true)
        ),
        cmd!("colors.updateCustom", "Edit Custom Color", [], None, r#"{"color":hex,"replacement":hex?,"name":str?}"#, always, crate::palette::update),
        cmd!("colors.removeCustom", "Remove Custom Color", [], None, r#"{"color":hex}"#, always, crate::palette::remove),
        // ================= Playhead / navigation =================
        cmd!("playhead.set", "Set Playhead", [], None, r#"{"time":ticks|"frame":i64|"seconds":f64|"timecode":str}"#, has_seq, |s, p| {
            let t = time_p(s, p, "").ok_or_else(|| bad("playhead.set", "need time/frame/seconds/timecode"))?;
            s.set_playhead(t);
            Ok(json!({"time": s.playhead().0}))
        }),
        cmd!("playhead.step", "Step Frames", [], None, r#"{"frames":i64}"#, has_seq, |s, p| {
            let n = p.get("frames").and_then(Value::as_i64).unwrap_or(1);
            let r = s.sequence_rate();
            let f = r.frame_at(s.playhead()).checked_add(n).ok_or_else(|| bad("playhead.step", "frame offset is too large"))?.max(0);
            if f > r.frame_at(Tick::MAX) {
                return Err(bad("playhead.step", "target frame exceeds the supported time range"));
            }
            s.set_playhead(r.tick_of(f));
            Ok(json!({"frame": r.frame_at(s.playhead())}))
        }),
        cmd!("playhead.stepForward", "Step Forward One Frame", [], Some("Right"), "{}", has_seq, |s, _| s.execute("playhead.step", json!({"frames": 1}))),
        cmd!("playhead.stepBack", "Step Back One Frame", [], Some("Left"), "{}", has_seq, |s, _| s.execute("playhead.step", json!({"frames": -1}))),
        // Settings ▸ Playback ▸ Step forward/back many
        cmd!("playhead.stepForward5", "Step Forward Five Frames", [], Some("Shift+Right"), "{}", has_seq, |s, _| {
            let n = s.prefs.playback.step_many_frames as i64;
            s.execute("playhead.step", json!({"frames": n}))
        }),
        cmd!("playhead.stepBack5", "Step Back Five Frames", [], Some("Shift+Left"), "{}", has_seq, |s, _| {
            let n = s.prefs.playback.step_many_frames as i64;
            s.execute("playhead.step", json!({"frames": -n}))
        }),
        // Up / Down: edit points on the targeted tracks (Shift+Up / Shift+Down: any track)
        cmd!("playhead.nextEdit", "Go to Next Edit Point", [], Some("Down"), "{}", has_seq, |s, _| crate::keyboard::go_to_edit(s, true, false)),
        cmd!("playhead.prevEdit", "Go to Previous Edit Point", [], Some("Up"), "{}", has_seq, |s, _| crate::keyboard::go_to_edit(s, false, false)),
        cmd!("playhead.start", "Go to Sequence Start", [], Some("Home"), "{}", has_seq, |s, _| {
            s.set_playhead(Tick::ZERO);
            Ok(Value::Null)
        }),
        cmd!("playhead.end", "Go to Sequence End", [], Some("End"), "{}", has_seq, |s, _| {
            let e = s.active_sequence().map(|q| q.duration()).unwrap_or_default();
            s.set_playhead(e);
            Ok(Value::Null)
        }),
        // ================= Source monitor =================
        cmd!("source.open", "Open in Source Monitor", [], None, r#"{"item":id?,"clip":id?,"focus":bool?,"ifDifferent":bool?}"#, always, |s, p| {
            if let Some(clip) = clip_p(p, "clip") {
                return crate::source_monitor::open_clip(s, clip);
            }
            let id = item_p(p, "item")
                .or(s.state.project_selection.first().copied())
                .ok_or_else(|| bad("source.open", "need `item` (or a Project panel selection)"))?;
            let source = s.project.item(id).ok_or_else(|| bad("source.open", "no such item"))?;
            if matches!(source.kind, ItemKind::Script(_)) {
                return Err(bad("source.open", "Scripts open in the Lined Script panel"));
            }
            if p.get("ifDifferent").and_then(Value::as_bool) == Some(true) && s.state.source_item == Some(id) {
                return Ok(Value::Null);
            }
            s.state.source_item = Some(id);
            // a subclip opens at its In point
            s.state.source_playhead = crate::clip_ops::source_view(s, id).map(|v| v.start).unwrap_or_default();
            let event = if p.get("focus").and_then(Value::as_bool) == Some(false) { crate::Event::CueSource(id) } else { crate::Event::OpenSource(id) };
            s.events.push(event);
            Ok(Value::Null)
        }),
        // Source panel: Close / Close All, for the clip shown and the list of recent clips (#313)
        cmd!("source.close", "Close", [], None, "{}", crate::source_monitor::has_source_clip, |s, _| crate::source_monitor::close(s, false)),
        cmd!("source.closeAll", "Close All", [], None, "{}", crate::source_monitor::has_source_clip, |s, _| crate::source_monitor::close(s, true)),
        cmd!("source.setPlayhead", "Set Source Playhead", [], None, r#"{"time":ticks|"frame":i64|"seconds":f64}"#, always, |s, p| {
            let item = s.state.source_item.ok_or_else(|| EngineError::Other("no source clip".into()))?;
            let view = crate::clip_ops::source_view(s, item);
            let rate = view.as_ref().map(|v| v.rate).unwrap_or_default();
            let t = p
                .get("time")
                .and_then(Value::as_i64)
                .map(Tick)
                .or_else(|| p.get("frame").and_then(Value::as_i64).map(|f| rate.tick_of(f)))
                .or_else(|| f64_p(p, "seconds").map(Tick::from_seconds_f64))
                .unwrap_or_default();
            // the Source monitor's span: a subclip that restricts trims keeps the playhead inside it
            let (lo, hi) = view.map(|v| (v.start, v.end)).unwrap_or((Tick::ZERO, Tick::MAX));
            s.state.source_playhead = rate.snap(t.clamp(lo, (hi - rate.frame_duration()).max(lo))).max(lo);
            Ok(json!({"time": s.state.source_playhead.0}))
        }),
        query!("source.inspect", "Inspect Source Monitor", "{}", |s, _| {
            let Some(item) = s.state.source_item else { return Ok(json!({"item": null})) };
            let v = crate::clip_ops::source_view(s, item).ok_or_else(|| bad("source.inspect", "the source item is gone"))?;
            Ok(v.to_json(s.state.source_playhead))
        }),
        cmd!("source.insert", "Insert", ["Clip"], Some(","), r#"{"matchSequence":bool=false}"#, has_source, |s, p| {
            let item = s.state.source_item;
            edit_matching_sequence(s, p, item, "Insert", |s| edit_at_source(s, true))
        }),
        cmd!("source.overwrite", "Overwrite", ["Clip"], Some("."), r#"{"matchSequence":bool=false}"#, has_source, |s, p| {
            let item = s.state.source_item;
            edit_matching_sequence(s, p, item, "Overwrite", |s| edit_at_source(s, false))
        }),
        // ================= Timeline gestures =================
        cmd!(
            "timeline.place",
            "Place Clip",
            [],
            None,
            r#"{"item":id|"items":[id] (back to back, one undo step),"track":"V1"|id|"A1" (sound only)|"new" (a video track after the last)?,"audioTrack":"A1"|id|"new"?,"time":ticks|"frame":i64|"seconds":f64,"insert":bool,"sourceIn":ticks|{"frame"|"seconds"|"timecode"}?,"duration":ticks|{"frame"|"seconds"|"timecode"}?,"video":bool=true,"audio":bool=true,"matchSequence":bool=false (an empty sequence first takes the clip's frame size and rate)}"#,
            has_seq,
            |s, p| {
                let first = item_p(p, "item").or_else(|| p.get("items").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_u64).map(ItemId));
                let label = if p.get("items").is_some() { "Place Clips" } else { "Place Clip" };
                edit_matching_sequence(s, p, first, label, |s| match p.get("items") {
                    Some(items) => place_items(s, p, items),
                    None => place_one(s, p),
                })
            }
        ),
        cmd!(
            "timeline.delete",
            "Delete Clips",
            [],
            None,
            r#"{"clips":[id]?,"clip":id?,"ripple":bool?} (deletes the named clips, else the selection; ripple closes the gap)"#,
            has_seq,
            |s, p| {
                let ripple = match p.get("ripple") {
                    None | Some(Value::Null) => false,
                    Some(v) => v.as_bool().ok_or_else(|| bad("timeline.delete", "`ripple` must be a boolean"))?,
                };
                s.execute(if ripple { "edit.rippleDelete" } else { "edit.clear" }, p.clone())
            }
        ),
        cmd!("timeline.select", "Select Clips", [], None, r#"{"clips":[id],"transitions":[id]?,"add":bool,"toggle":bool,"linked":bool?}"#, has_seq, |s, p| {
            if let Some(ids) = p.get("transitions") {
                return select_transitions(s, ids, bool_p(p, "add").unwrap_or(false), bool_p(p, "toggle").unwrap_or(false));
            }
            let clips: Vec<ClipId> =
                p.get("clips").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_u64().map(ClipId)).collect()).unwrap_or_default();
            // a toggle adds or removes the requested clips as a whole, decided once from their own
            // selection state, so a partly selected group never ends up half flipped
            let toggle_off = !clips.is_empty() && clips.iter().all(|c| s.state.selection.contains(c));
            let clips = if bool_p(p, "linked").unwrap_or(true) { with_groups_and_links(s, &clips) } else { clips };
            // selecting clips leaves trim mode (Premiere: clip and edit point selections are exclusive)
            s.state.edit_points.clear();
            s.state.trim_shift = Default::default();
            // and a clip selection replaces a transition or gap one
            s.state.transition_selection.clear();
            s.state.gap_selection = None;
            if bool_p(p, "toggle").unwrap_or(false) && toggle_off {
                s.state.selection.retain(|x| !clips.contains(x));
            } else if bool_p(p, "toggle").unwrap_or(false) || bool_p(p, "add").unwrap_or(false) {
                for c in clips {
                    if !s.state.selection.contains(&c) {
                        s.state.selection.push(c);
                    }
                }
            } else {
                // a raw (unlinked) id list may repeat a clip; keep the first of each, in order
                let mut seen = std::collections::HashSet::with_capacity(clips.len());
                let mut unique: Vec<ClipId> = Vec::with_capacity(clips.len());
                for c in clips {
                    if seen.insert(c) {
                        unique.push(c);
                    }
                }
                s.state.selection = unique;
                s.state.caption_selection.clear();
            }
            Ok(json!({"selection": s.state.selection.iter().map(|c| c.0).collect::<Vec<_>>()}))
        }),
        cmd!("timeline.selectGap", "Select Gap", [], None, r#"{"track":"V1"|id,"time":ticks|"frame":n|"seconds":f}"#, has_seq, select_gap),
        cmd!(
            "timeline.move",
            "Move Clips",
            [],
            None,
            r#"{"moves":[{"clip":id,"track":id|"V2"|"new" (after the last of its kind),"time":ticks|{"seconds":f}|{"frame":n}|{"timecode":str}}],"insert":bool,"linked":bool?,"copy":bool?,"captions":[id]?}"#,
            has_seq,
            move_clips
        ),
        cmd!(
            "timeline.trim",
            "Trim Edit",
            [],
            None,
            r#"{"clip":id,"edge":"in|out","mode":"regular|ripple","delta":ticks|"deltaFrames":i64,"linked":bool?}"#,
            has_seq,
            |s, p| {
                let c = clip_p(p, "clip").ok_or_else(|| bad("timeline.trim", "need `clip`"))?;
                let edge = if str_p(p, "edge") == Some("in") { Edge::In } else { Edge::Out };
                let mode = if str_p(p, "mode") == Some("ripple") { TrimMode::Ripple } else { TrimMode::Regular };
                let d = p
                    .get("delta")
                    .and_then(Value::as_i64)
                    .map(Tick)
                    .or_else(|| p.get("deltaFrames").and_then(Value::as_i64).map(|f| s.sequence_rate().tick_of(f)))
                    .unwrap_or_default();
                let clips = with_links_p(s, p, c);
                // a ripple trim's step records the ripple id, whichever command runs it
                let outer = s.command_origin.clone();
                if mode == TrimMode::Ripple {
                    s.command_origin = Some(crate::trim::RIPPLE_TRIM_ORIGIN.to_string());
                }
                let applied = s.edit_sequence(if mode == TrimMode::Ripple { "Ripple Trim" } else { "Trim" }, |q, ctx, st| {
                    if q.find_item(c).is_some_and(|(t, _)| q.track(t).is_some_and(|tr| tr.locked)) {
                        return Err(edit::EditError::Locked.into());
                    }
                    let before = q.find_item(c).map(|(_, i)| i.range());
                    // clamp across all linked partners, then apply the common delta
                    let mut dd = clamp_trim_linked(q, &clips, edge, mode, d, ctx)?;
                    if mode == TrimMode::Ripple {
                        // the clip and its linked partners ripple as one edit
                        let mut group = vec![c];
                        group.extend(clips.iter().copied().filter(|o| *o != c));
                        group.retain(|id| q.find_item(*id).is_some_and(|(t, _)| q.track(t).is_some_and(|tr| !tr.locked)));
                        if group.is_empty() {
                            return Err(edit::EditError::Locked.into());
                        }
                        dd = edit::ripple_trim_group(q, &group, edge, dd, ctx)?;
                        if st.ripple_sequence_markers
                            && let Some(r) = before
                        {
                            let (from, shift) = match edge {
                                Edge::In if dd > Tick::ZERO => (r.start + dd, -dd),
                                Edge::In => (r.start, -dd),
                                Edge::Out => (r.end(), dd),
                            };
                            crate::sequence_tools::ripple_markers(&mut q.markers, from, shift);
                        }
                    } else {
                        for c in &clips {
                            match edit::trim(q, *c, edge, mode, dd, ctx) {
                                Err(edit::EditError::Locked) => continue,
                                Err(e) => return Err(e.into()),
                                Ok(_) => {}
                            }
                        }
                    }
                    Ok(dd)
                });
                s.command_origin = outer;
                Ok(json!({"delta": applied?.0}))
            }
        ),
        // ================= Trim mode =================
        cmd!("trim.selectEditPoint", "Select Edit Point", [], None, r#"{"clip":id,"edge":"in|out","kind":"trim|ripple|roll","add":bool?}"#, has_seq, |s, p| {
            crate::trim::select(s, p)
        }),
        cmd!("trim.selectNearest", "Select Nearest Edit Point", [], None, r#"{"kind":"rippleIn|rippleOut|roll|trimIn|trimOut"}"#, has_seq, |s, p| {
            crate::trim::select_nearest(s, p)
        }),
        cmd!("trim.edit", "Trim Edit", ["Sequence"], Some("Shift+T"), "{}", has_seq, |s, _| {
            if s.state.edit_points.is_empty() {
                crate::trim::select_nearest(s, &json!({"kind": "roll"}))
            } else {
                Ok(json!({"editPoints": s.state.edit_points}))
            }
        }),
        cmd!("trim.clear", "Clear Edit Point Selection", [], None, "{}", has_edit_points, |s, _| {
            s.state.edit_points.clear();
            s.state.trim_shift = Default::default();
            s.trim_play.around = None;
            Ok(Value::Null)
        }),
        cmd!("trim.toggleType", "Toggle Trim Type", [], Some("Ctrl+T"), "{}", has_edit_points, |s, _| crate::trim::toggle_type(s)),
        cmd!("trim.backward", "Trim Backward", [], Some("Alt+Left"), "{}", has_edit_points, |s, _| crate::trim::nudge(s, &json!({"frames": -1}))),
        cmd!("trim.forward", "Trim Forward", [], Some("Alt+Right"), "{}", has_edit_points, |s, _| crate::trim::nudge(s, &json!({"frames": 1}))),
        cmd!("trim.backwardMany", "Trim Backward Many", [], Some("Alt+Shift+Left"), "{}", has_edit_points, |s, _| {
            let n = -(s.prefs.trim.large_trim_offset as i64);
            crate::trim::nudge(s, &json!({"frames": n}))
        }),
        cmd!("trim.forwardMany", "Trim Forward Many", [], Some("Alt+Shift+Right"), "{}", has_edit_points, |s, _| {
            let n = s.prefs.trim.large_trim_offset as i64;
            crate::trim::nudge(s, &json!({"frames": n}))
        }),
        cmd!("trim.applyDefaultTransition", "Apply Default Transitions to Selection", ["Sequence"], None, "{}", has_edit_points, |s, _| {
            crate::trim::apply_default_transitions(s)
        }),
        cmd!("trim.shuttle", "Dynamic Trim (Shuttle)", [], None, r#"{"direction":"forward|reverse","slow":bool?,"clock":seconds}"#, has_edit_points, |s, p| {
            crate::trim::shuttle(s, p)
        }),
        cmd!("trim.shuttleStop", "Dynamic Trim Stop", [], None, r#"{"clock":seconds?}"#, has_seq, |s, p| crate::trim::stop(s, p)),
        cmd!("trim.cancelDynamic", "Cancel Dynamic Trim", [], None, "{}", has_seq, |s, _| crate::trim::cancel(s)),
        cmd!("trim.playAround", "Play Around Edit", [], None, r#"{"clock":seconds,"loop":bool=true,"toggle":bool?}"#, has_seq, |s, p| {
            crate::trim::play_around(s, p)
        }),
        CommandSpec {
            id: "trim.tick",
            label: "Advance Trim Playback",
            menu: &[],
            shortcut: None,
            params: r#"{"clock":seconds}"#,
            enabled: has_seq,
            run: |s, p| crate::trim::tick(s, p.get("clock").and_then(Value::as_f64).unwrap_or(0.0)),
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        query!("trim.monitor", "Trim Monitor State", "{}", |s, _| Ok(crate::trim::monitor_info(s))),
        cmd!("trim.nudge", "Trim by Frames", [], None, r#"{"frames":i64}"#, has_edit_points, |s, p| crate::trim::nudge(s, p)),
        cmd!("trim.extendToPlayhead", "Extend Selected Edit to Playhead", [], Some("E"), "{}", has_edit_points, |s, _| { crate::trim::extend_to_playhead(s) }),
        cmd!("trim.ripplePrevious", "Ripple Trim Previous Edit to Playhead", [], Some("Q"), "{}", has_seq, |s, _| crate::trim::to_playhead(
            s,
            &json!({"side": "previous", "ripple": true})
        )),
        cmd!("trim.rippleNext", "Ripple Trim Next Edit to Playhead", [], Some("W"), "{}", has_seq, |s, _| crate::trim::to_playhead(
            s,
            &json!({"side": "next", "ripple": true})
        )),
        cmd!("trim.previous", "Trim Previous Edit to Playhead", [], Some("Alt+Q"), "{}", has_seq, |s, _| crate::trim::to_playhead(
            s,
            &json!({"side": "previous", "ripple": false})
        )),
        cmd!("trim.next", "Trim Next Edit to Playhead", [], Some("Alt+W"), "{}", has_seq, |s, _| crate::trim::to_playhead(
            s,
            &json!({"side": "next", "ripple": false})
        )),
        cmd!("timeline.roll", "Rolling Edit", [], None, r#"{"left":id,"right":id,"delta":ticks|"deltaFrames":i64,"followLinks"?:bool}"#, has_seq, |s, p| {
            let (l, r) = (
                clip_p(p, "left").ok_or_else(|| bad("timeline.roll", "need `left`"))?,
                clip_p(p, "right").ok_or_else(|| bad("timeline.roll", "need `right`"))?,
            );
            let d = p
                .get("delta")
                .and_then(Value::as_i64)
                .map(Tick)
                .or_else(|| p.get("deltaFrames").and_then(Value::as_i64).map(|f| s.sequence_rate().tick_of(f)))
                .unwrap_or_default();
            // `followLinks: false` rolls only this pair; the default clamps linked cuts together.
            let follow = s.state.linked_selection && p.get("followLinks").and_then(Value::as_bool).unwrap_or(true);
            let (x, n, linked) = s.edit_sequence("Rolling Edit", |q, ctx, _| {
                let pairs = linked_roll_pairs(q, l, r, follow);
                let linked = pairs.len() > 1;
                let d = RollLimits::new(q, follow).clamp(&pairs, d, ctx)?;
                if d != Tick::ZERO {
                    for &(pl, pr) in &pairs {
                        edit::roll(q, pl, pr, d, ctx)?;
                    }
                }
                Ok((d, pairs.len(), linked))
            })?;
            Ok(json!({"delta": x.0, "pairs": n, "linked": linked}))
        }),
        cmd!("timeline.slip", "Slip", [], None, r#"{"clip":id,"delta":ticks|"deltaFrames":i64}"#, has_seq, |s, p| {
            let c = clip_p(p, "clip").ok_or_else(|| bad("timeline.slip", "need `clip`"))?;
            let d = slip_delta_p(s, p);
            let clips = with_links(s, &[c]);
            s.edit_sequence("Slip", |q, ctx, _| slip_linked(q, ctx, &clips, d))?;
            Ok(Value::Null)
        }),
        // What `timeline.slip` with the same params would do, without editing: the Slip Monitor
        query!("timeline.slipPreview", "Slip Preview", r#"{"clip":id,"delta":ticks|"deltaFrames":i64}"#, |s, p| {
            let c = clip_p(p, "clip").ok_or_else(|| bad("timeline.slipPreview", "need `clip`"))?;
            crate::slip::preview(s, c, slip_delta_p(s, p))
        }),
        cmd!("timeline.slide", "Slide", [], None, r#"{"clip":id,"delta":ticks|"deltaFrames":i64}"#, has_seq, |s, p| {
            let c = clip_p(p, "clip").ok_or_else(|| bad("timeline.slide", "need `clip`"))?;
            let d = p
                .get("delta")
                .and_then(Value::as_i64)
                .map(Tick)
                .or_else(|| p.get("deltaFrames").and_then(Value::as_i64).map(|f| s.sequence_rate().tick_of(f)))
                .unwrap_or_default();
            let clips = with_links(s, &[c]);
            // clamp across all linked partners, then slide them by the common delta
            s.edit_sequence("Slide", |q, ctx, _| {
                let unlocked: Vec<ClipId> =
                    clips.iter().copied().filter(|id| q.find_item(*id).is_some_and(|(t, _)| q.track(t).is_some_and(|tr| !tr.locked))).collect();
                if unlocked.is_empty() {
                    return Err(edit::EditError::Locked.into());
                }
                Ok(edit::slide_items(q, &unlocked, d, ctx)?)
            })?;
            Ok(Value::Null)
        }),
        cmd!("timeline.rateStretch", "Rate Stretch", [], None, r#"{"clip":id,"edge":"in|out","delta":ticks,"linked":bool?}"#, has_seq, |s, p| {
            let c = clip_p(p, "clip").ok_or_else(|| bad("timeline.rateStretch", "need `clip`"))?;
            let edge = if str_p(p, "edge") == Some("in") { Edge::In } else { Edge::Out };
            let d = p
                .get("delta")
                .and_then(Value::as_i64)
                .map(Tick)
                .or_else(|| p.get("deltaFrames").and_then(Value::as_i64).map(|f| s.sequence_rate().tick_of(f)))
                .unwrap_or_default();
            let clips = with_links_p(s, p, c);
            let sp = s.edit_sequence("Rate Stretch", |q, ctx, _| Ok(edit::rate_stretch_items(q, &clips, edge, d, ctx)?))?;
            Ok(json!({"speed": sp}))
        }),
        cmd!("timeline.razor", "Razor", [], None, r#"{"time":ticks,"track":"V1"|id?,"clip":id?}"#, has_seq, |s, p| {
            // a time between frames cuts on the nearest frame, as the Razor tool does
            let t = s.sequence_rate().snap_nearest(time_p(s, p, "").unwrap_or(s.playhead()));
            let tr = track_p(s, p, "track", "timeline.razor")?;
            let clip = clip_p(p, "clip");
            let n = if let Some(c) = clip {
                let clips = with_links(s, &[c]);
                s.edit_sequence("Razor", |q, ctx, _| Ok(edit::razor_items(q, &clips, t, ctx)))?
            } else {
                let tracks: Vec<TrackId> = tr.into_iter().collect();
                s.edit_sequence("Razor", |q, ctx, _| Ok(edit::razor(q, &tracks, t, ctx)))?
            };
            Ok(json!({"cuts": n.len()}))
        }),
        cmd!(
            "timeline.setTrack",
            "Track Settings",
            [],
            None,
            r#"{"track":"V1"|id,"locked":bool?,"syncLock":bool?,"enabled":bool?,"muted":bool?,"solo":bool?,"name":str?,"volumeDb":f64?,"pan":f64?,"label":"Violet|Iris|…"|""|null?}"#,
            has_seq,
            |s, p| {
                let tr = track_p(s, p, "track", "timeline.setTrack")?.ok_or_else(|| bad("timeline.setTrack", "need `track`"))?;
                // colour label: a label name, or "" / "None" / null for no colour
                let label = match p.get("label") {
                    None => None,
                    Some(Value::Null) => Some(None),
                    Some(Value::String(n)) if n.is_empty() || n.eq_ignore_ascii_case("none") => Some(None),
                    Some(v) => Some(Some(v.as_str().and_then(Label::from_name).ok_or_else(|| bad("timeline.setTrack", format!("unknown label {v}")))?)),
                };
                let p = p.clone();
                s.edit_sequence("Track Settings", |q, _, _| {
                    let t = q.track_mut(tr).ok_or(filmcraft_edit::EditError::NoTrack(tr))?;
                    if let Some(v) = bool_p(&p, "locked") {
                        t.locked = v;
                    }
                    if let Some(v) = bool_p(&p, "syncLock") {
                        t.sync_lock = v;
                    }
                    if let Some(v) = bool_p(&p, "enabled") {
                        t.enabled = v;
                    }
                    if let Some(v) = bool_p(&p, "muted") {
                        t.muted = v;
                    }
                    if let Some(v) = bool_p(&p, "solo") {
                        t.solo = v;
                    }
                    if let Some(v) = str_p(&p, "name") {
                        t.name = v.to_string();
                    }
                    if let Some(v) = f64_p(&p, "volumeDb") {
                        t.volume_db = v;
                    }
                    if let Some(v) = f64_p(&p, "pan") {
                        t.pan = v.clamp(-100.0, 100.0);
                    }
                    if let Some(l) = label {
                        t.label = l;
                    }
                    Ok(())
                })?;
                Ok(Value::Null)
            }
        ),
        cmd!("timeline.setTargeting", "Track Targeting", [], None, r#"{"track":"V1"|id,"targeted":bool?,"sourcePatch":bool?}"#, has_seq, |s, p| {
            let tr = track_p(s, p, "track", "timeline.setTargeting")?.ok_or_else(|| bad("timeline.setTargeting", "need `track`"))?;
            let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
            let mut tg = s.targeting();
            let is_video = s.active_sequence().is_some_and(|q| q.video_tracks.iter().any(|t| t.id == tr));
            if let Some(on) = bool_p(p, "targeted") {
                tg.targeted.retain(|t| *t != tr);
                if on {
                    tg.targeted.push(tr);
                }
            }
            if let Some(on) = bool_p(p, "sourcePatch") {
                let slot = if is_video { &mut tg.video_dest } else { &mut tg.audio_dest };
                *slot = if on {
                    Some(tr)
                } else if *slot == Some(tr) {
                    None
                } else {
                    *slot
                };
            }
            s.state.targeting.insert(seq_id, tg);
            Ok(Value::Null)
        }),
        // ================= Effects =================
        cmd!("effects.apply", "Apply Effect", [], None, r#"{"clips":[id]?,"effect":"gaussian_blur|Gaussian Blur|…"}"#, has_seq, |s, p| {
            let name = str_p(p, "effect").ok_or_else(|| bad("effects.apply", "need `effect`"))?;
            let def = resolve_effect_name(s, p, name).ok_or_else(|| bad("effects.apply", format!("unknown effect `{name}`")))?;
            if filmcraft_project::graphic::is_layer_id(def.id) {
                return Err(bad("effects.apply", "graphic layers are added with graphics.newText / graphics.newShape"));
            }
            if matches!(def.kind, filmcraft_project::EffectKind::VideoTransition | filmcraft_project::EffectKind::AudioTransition) {
                let mut q = p.clone();
                q["effect"] = json!(def.id);
                return apply_transition(s, &q, if def.kind == filmcraft_project::EffectKind::VideoTransition { TrackKind::Video } else { TrackKind::Audio });
            }
            let clips = clips_p(s, p);
            if clips.is_empty() {
                return Err(bad("effects.apply", "select clips first"));
            }
            let is_audio = def.kind == filmcraft_project::EffectKind::Audio;
            // Audio effects belong on audio clips. A video clip in an A/V pair is retargeted to
            // its linked audio so double-click / drop on the picture still applies Parametric EQ.
            let clips = if is_audio { audio_effect_targets(s, &clips) } else { clips };
            if clips.is_empty() {
                return Err(bad("effects.apply", "audio effects need an audio clip (or a video clip with linked audio)"));
            }
            let (fw, fh) = s.active_sequence().map(|q| (q.settings.width, q.settings.height)).unwrap_or((1920, 1080));
            let label = format!("Apply {}", def.name);
            // standard effects run on the clip's source picture, so "auto" points (the centre) are
            // measured in it, not in the sequence frame
            let source_sizes: std::collections::BTreeMap<ClipId, (u32, u32)> = s
                .active_sequence()
                .map(|q| clips.iter().filter_map(|c| q.find_item(*c).and_then(|(_, i)| s.project.source_size(i.item)).map(|sz| (*c, sz))).collect())
                .unwrap_or_default();
            // Answer `{"applied":[{"clip","index","effect"}]}`: where each instance landed, so an
            // agent can address it (`effects.setParam`, `effects.remove`) without a `sequence_inspect`
            // round trip, as `timeline.place` answers with its clips (#1545).
            let applied = s.edit_sequence(&label, |q, _, _| {
                let mut applied = Vec::new();
                for t in q.all_tracks_mut() {
                    if (t.kind == TrackKind::Audio) != is_audio {
                        continue;
                    }
                    for i in t.items.iter_mut().filter(|i| clips.contains(&i.id)) {
                        let mut inst = def.instance();
                        let size = source_sizes.get(&i.id).copied().unwrap_or((fw, fh));
                        // intrinsic effects (Motion) are laid out in the sequence frame, as `reset_params` does
                        let frame = if def.intrinsic { (fw, fh) } else { size };
                        resolve_auto_points(&mut inst, frame, size);
                        // at the end of the stack, as in Premiere, so the indices already
                        // handed out (graphics.list effectIndex…) stay valid (#1879); the
                        // renderer applies the intrinsic ones after the standard ones anyway
                        i.effects.push(inst);
                        let pos = i.effects.len() - 1;
                        applied.push(json!({"clip": i.id.0, "index": pos, "effect": def.id}));
                    }
                }
                // a video effect on only audio clips changes nothing: refuse before the edit commits an empty undo step
                if applied.is_empty() {
                    return Err(bad("effects.apply", format!("`{}` does not apply to the selected clips", def.name)));
                }
                Ok(applied)
            })?;
            let mut applied = applied;
            let mut out = json!({});
            // Deinterlace works on the decoded source frame: say what it does for each clip (rule 15)
            if def.id == filmcraft_render::deinterlace::EFFECT_ID {
                let status: Vec<Value> =
                    applied.iter().filter_map(|entry| entry["clip"].as_u64().and_then(|c| crate::clip_ops::deinterlace_status(s, ClipId(c)))).collect();
                // what each new instance does: a second enabled one is not used
                if let Some(q) = s.active_sequence() {
                    for entry in &mut applied {
                        let found = entry["clip"].as_u64().zip(entry["index"].as_u64()).and_then(|(c, i)| Some((q.find_item(ClipId(c))?.1, i as usize)));
                        if let Some((it, i)) = found {
                            let notes: Vec<String> = crate::clip_ops::deinterlace_instance_notes(s, it, i).iter().map(|n| n.text()).collect();
                            entry["notes"] = json!(notes);
                        }
                    }
                }
                out["status"] = json!(status);
            }
            out["applied"] = json!(applied);
            Ok(out)
        }),
        cmd!("effects.remove", "Remove Effect", [], None, r#"{"clip":id,"index":n}"#, has_seq, |s, p| {
            let c = clip_p(p, "clip").ok_or_else(|| bad("effects.remove", "need `clip`"))?;
            let idx = u64_p(p, "index").ok_or_else(|| bad("effects.remove", "need `index`"))? as usize;
            // the selected effect: where it is, and its selection once the effect at `idx` is gone
            let effects = s.active_sequence().and_then(|q| q.find_item(c)).map(|(_, it)| it.effects.clone()).unwrap_or_default();
            let sel = s.state.selected_effect.clone().filter(|e| e.clip == c).and_then(|e| e.index(&effects));
            let after = sel.filter(|i| *i != idx).and_then(|i| {
                let mut rest = effects;
                if idx < rest.len() {
                    rest.remove(idx);
                }
                crate::EffectSel::of(c, &rest, if i > idx { i - 1 } else { i })
            });
            s.edit_sequence("Remove Effect", |q, _, _| {
                let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
                if it.effects.get(idx).and_then(|e| e.def()).is_some_and(|d| d.intrinsic) {
                    return Err(EngineError::Other("intrinsic effects cannot be removed".into()));
                }
                if idx < it.effects.len() {
                    it.effects.remove(idx);
                }
                Ok(())
            })?;
            if sel.is_some() {
                s.state.selected_effect = after;
            }
            Ok(Value::Null)
        }),
        CommandSpec {
            id: "effects.select",
            label: "Select Effect",
            menu: &[],
            shortcut: None,
            params: r#"{"clip":id,"effect":index|id}|{"none":true}"#,
            enabled: has_seq,
            run: select_effect,
            journal: false,
            named: crate::commands::NamedKeys::NONE,
        },
        cmd!(
            "effects.setParam",
            "Set Effect Parameter",
            [],
            None,
            r##"{"clip":id,"effect":"motion"|index,"param":str,"mask":n?,"value":num|[x,y]|"#rrggbb"|bool|path|"option name" (a choice accepts its zero-based index or option name and returns the index, e.g. point_count "3" returns 2),"time":ticks? (where the keyframe goes when the parameter is animated, kept there even outside the clip; default: the playhead, pinned to the clip; a parameter that is not animated gets a new static value whatever the time),"keyframe":bool? (true: write a keyframe at `time` and animate the parameter),"interp":"linear|bezier|autoBezier|continuousBezier|hold|easeIn|easeOut"? (new keys only),"with":[id]? (other clips of the sequence that change by the same amount in the same undo step: a number or point moves by the difference, held inside the parameter's range, so a clip near the limit can move less; other values are copied; a Motion or Opacity that is switched off on such a clip is switched on; not with `mask`; a clip that is on a locked track, lacks the effect or the parameter, whose value cannot take the change, or, for an edit with neither an explicit time (`time`, `frame`, `seconds` or `timecode`) nor `keyframe: true`, whose parameter is animated and the playhead is outside the clip, is left alone and listed under `skipped` in the result; a malformed list or an id of no clip in the sequence is an error),"merge":bool|key?,"begin":bool?}"##,
            has_seq,
            |s, p| {
                let c = clip_p(p, "clip").ok_or_else(|| bad("effects.setParam", "need `clip`"))?;
                let pid = str_p(p, "param").ok_or_else(|| bad("effects.setParam", "need `param`"))?.to_string();
                let val = p.get("value").cloned().ok_or_else(|| bad("effects.setParam", "need `value`"))?;
                let eff = p.get("effect").cloned().unwrap_or(json!("motion"));
                let keyframe = bool_p(p, "keyframe").unwrap_or(false);
                // `with`: other clips that take the same change (#4603), each once and never `clip`
                let with_ids: Vec<u64> = match p.get("with") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .map(|v| v.as_u64().ok_or_else(|| bad("effects.setParam", "`with` elements must be integer clip ids")))
                        .collect::<Result<_>>()?,
                    Some(_) => return Err(bad("effects.setParam", "`with` must be an array of clip ids")),
                };
                if !with_ids.is_empty() {
                    // one pass over the sequence finds every id
                    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
                    let wanted: std::collections::HashSet<u64> = with_ids.iter().copied().collect();
                    let present: std::collections::HashSet<u64> =
                        seq.all_tracks().flat_map(|t| t.items.iter()).map(|i| i.id.0).filter(|id| wanted.contains(id)).collect();
                    if let Some(missing) = with_ids.iter().find(|id| !present.contains(id)) {
                        return Err(bad("effects.setParam", format!("`with` names clip {missing}, which is not in the active sequence")));
                    }
                }
                let mut seen = std::collections::HashSet::from([c]);
                let with: Vec<ClipId> = with_ids.into_iter().map(ClipId).filter(|oc| seen.insert(*oc)).collect();
                if !with.is_empty() && p.get("mask").is_some_and(|m| !m.is_null()) {
                    return Err(bad("effects.setParam", "`with` cannot be combined with `mask`"));
                }
                let with_set: std::collections::HashSet<ClipId> = with.iter().copied().collect();
                let interp = str_p(p, "interp").map(parse_interpolation);
                // an explicit `time` outside the clip keeps its keyframe there, before the start as after
                // the end, so a ramp across a cut keeps its slope (#1055); the playhead is pinned to the clip
                let at = time_p(s, p, "");
                let ph = s.playhead();
                let pq = p.clone();
                // `merge`: a drag of one parameter is one undo step (#201), and a key makes one of a
                // drag that changes several (the Program monitor's handles); `begin` starts a new one
                let merge = match p.get("merge") {
                    Some(Value::String(key)) => Some(format!("setParam:{}:{key}", c.0)),
                    _ => bool_p(p, "merge").unwrap_or(false).then(|| format!("setParam:{}:{eff}:{pid}:{}", c.0, p.get("mask").unwrap_or(&Value::Null))),
                };
                if bool_p(p, "begin").unwrap_or(false) {
                    s.history.merge_key = None;
                }
                // #4817: a drag's first write pushes the project as the drag found it, and the rest
                // fold into that step, so the companions move by the whole drag's change from where
                // they started. Dragging down and back up then leaves them where they were, even
                // where they clamped on the way: Opacity 10 % beside 100 % goes to 0 % and back.
                let merged = merge
                    .as_deref()
                    .is_some_and(|k| s.history.merge_key.as_deref() == Some(k) && s.history.undo.last().is_some_and(|u| u.0 == "Change Effect Parameter"));
                let before = if merged { s.history.undo.last().map(|u| u.1.clone()) } else { None };
                let start_seq = before.as_deref().and_then(|p| s.state.active_sequence.and_then(|id| p.sequence(id)));
                // where the effect is, to stop a running Warp Stabilizer analysis if another of its
                // parameters changes (the analysis flag itself was cleared by the edit)
                let effect_at = match &eff {
                    Value::Number(n) => n.as_u64().map(|n| n as usize),
                    Value::String(sid) => s.active_sequence().and_then(|q| q.find_item(c)).and_then(|(_, it)| it.effects.iter().position(|e| &e.effect == sid)),
                    _ => None,
                };
                // One resolved mask selector for the checks and for `target_param`: an empty or
                // otherwise malformed `mask` targets the effect's own parameter in both, instead
                // of being "present" to the checks and "absent" to the edit.
                let mask_arg = u64_p(p, "mask").map(|m| m as usize);
                let stops_stabilizer = pid != "stabilize" && mask_arg.is_none();
                // switching the flag off stops a running analysis (the stored one stays, so on again
                // works while it is usable); on needs an analysis to show, so the next check can refuse it
                let stabilize_off = pid == "stabilize" && mask_arg.is_none() && val.as_bool() == Some(false);
                let stabilize_on = pid == "stabilize" && mask_arg.is_none() && val.as_bool() == Some(true);
                let (keyframes, value, skipped) = s.edit_sequence_as("Change Effect Parameter", merge.as_deref(), |q, _, _| {
                    let rate = q.settings.frame_rate;
                    let fps = rate.as_f64();
                    let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
                    let ready = |it: &filmcraft_project::TrackItem, idx: usize| {
                        let e = &it.effects[idx];
                        let (method, detailed) = crate::stabilizer::method_of_effect(e);
                        e.analysis.as_ref().is_some_and(|a| {
                            filmcraft_render::vfx::analysis_usable(a, filmcraft_render::vfx::clip_key(it), method, detailed, fps, it.duration.seconds())
                        })
                    };
                    if stabilize_on {
                        let at_idx = match &eff {
                            Value::Number(n) => n.as_u64().map(|n| n as usize),
                            Value::String(sid) => it.effects.iter().position(|e| &e.effect == sid),
                            _ => None,
                        };
                        if let Some(i) = at_idx.filter(|i| it.effects.get(*i).is_some_and(|e| e.effect == "warp_stabilizer"))
                            && !ready(it, i)
                        {
                            return Err(bad("effects.setParam", "Warp Stabilizer has no analysis for this clip and its settings: run effects.stabilize"));
                        }
                    }
                    let t_edit = at.unwrap_or_else(|| it.playhead_edit_time(ph, rate));
                    let mt = it.effect_time_at(t_edit);
                    let tail = tail_end_time(it, at, t_edit, rate);
                    let idx = match &eff {
                        Value::Number(n) => n.as_u64().and_then(|i| usize::try_from(i).ok()).filter(|&i| i < it.effects.len()),
                        Value::String(sid) => it.effects.iter().position(|e| &e.effect == sid),
                        _ => None,
                    }
                    .ok_or_else(|| bad("effects.setParam", "no such effect on clip"))?;
                    let eff_id = it.effects.get(idx).ok_or_else(|| bad("effects.setParam", "no such effect on clip"))?.effect.clone();
                    let eff_nth = it.effects.get(..idx).map_or(0, |before| before.iter().filter(|e| e.effect == eff_id).count());
                    let e = it.effects.get_mut(idx).ok_or_else(|| bad("effects.setParam", "no such effect on clip"))?;
                    if !e.param_applies(&pid) {
                        return Err(bad(
                            "effects.setParam",
                            format!("`{pid}` applies to new Lens Distortion instances only; this one was saved before it existed and ignores it"),
                        ));
                    }
                    // Warp Stabilizer runs only while its Stabilize flag is set: changing any other
                    // parameter stops the analysis (the caller cancels the job) and needs the
                    // Stabilize button again, as Premiere does.
                    if e.effect == "warp_stabilizer"
                        && pid != "stabilize"
                        && mask_arg.is_none()
                        && let Some(sp) = e.param_mut("stabilize")
                    {
                        sp.value = filmcraft_project::ParamValue::Bool(false);
                        sp.keyframes.clear();
                        // the old analysis belongs to the parameters that were stabilised; a new
                        // Stabilize press analyses again
                        e.analysis = None;
                    }
                    let def = crate::masks::target_def(e, &pq, &pid);
                    // a choice takes its option name as well as its index, as transition parameters do
                    let val = match (def.map(|d| &d.kind), &val) {
                        (Some(filmcraft_project::ParamKind::Choice(opts)), Value::String(name)) => {
                            let i = opts
                                .iter()
                                .position(|o| o.eq_ignore_ascii_case(name))
                                .ok_or_else(|| bad("effects.setParam", format!("`{pid}` must be one of {opts:?}")))?;
                            json!(i)
                        }
                        (Some(filmcraft_project::ParamKind::Choice(opts)), Value::Number(n)) => {
                            let i = n
                                .as_u64()
                                .filter(|i| (*i as usize) < opts.len())
                                .ok_or_else(|| bad("effects.setParam", format!("`{pid}` must be one of {opts:?}")))?;
                            json!(i)
                        }
                        _ => val.clone(),
                    };
                    if keyframe && def.is_some_and(|d| !d.animatable) {
                        return Err(bad("effects.setParam", format!("`{pid}` cannot be animated")));
                    }
                    // by the resolved effect, so an index switches Motion and Opacity on as their names do
                    if matches!(eff_id.as_str(), "opacity" | "motion") {
                        e.enabled = true;
                    }
                    // instances saved before a parameter existed get it from the definition
                    if !e.params.contains_key(&pid)
                        && let Some(d) = e.def().and_then(|d| d.param(&pid))
                    {
                        e.params.insert(pid.clone(), filmcraft_project::Param::new(d.default.clone()));
                    }
                    let motion_legacy = e.effect == "motion" && pid == "uniform_scale";
                    // Graphic layers still render saved keys on parameters marked non-animatable.
                    let graphic_layer = filmcraft_project::graphic::is_layer(e);
                    let (keyframes, v, old) = {
                        let prm = crate::masks::target_param(e, &pq, &pid).ok_or_else(|| bad("effects.setParam", format!("no param `{pid}`")))?;
                        let v = json_to_param(&prm.value, &val).ok_or_else(|| bad("effects.setParam", "value has the wrong type"))?;
                        // the parameter's hard range, which `effects.list` publishes: a value outside it
                        // (a factor where a percentage is meant, #2679) is refused, not saved
                        if let (Some(filmcraft_project::ParamKind::Float { min, max, .. }), ParamValue::Float(x)) = (def.map(|d| &d.kind), &v)
                            && !(*min..=*max).contains(x)
                        {
                            return Err(bad("effects.setParam", format!("`{pid}` must be between {min} and {max}, got {x}")));
                        }
                        let old = prm.value_at(mt);
                        move_tail_key_to(prm, mt, tail);
                        let before = prm.keyframes.len();
                        if keyframe {
                            // the stopwatch and the value in one step
                            prm.put_keyframe(mt, v.clone());
                        } else if def.is_some_and(|d| !d.animatable) && !motion_legacy && !graphic_layer {
                            // a static write to a non-animatable parameter replaces any stray saved keys
                            prm.keyframes.clear();
                            prm.value = v.clone();
                        } else {
                            prm.set_at(mt, v.clone());
                        }
                        if let Some(interp) = interp
                            && prm.keyframes.len() > before
                            && let Ok(i) = prm.keyframes.binary_search_by_key(&mt, |k| k.time)
                        {
                            prm.keyframes[i].interp = interp;
                        }
                        (prm.keyframes.len(), v, old)
                    };
                    let accepted_value = param_value_to_json(&v);
                    apply_ultra_key_setting(e, &pid, &v);
                    // the value each clip started the drag with (#4817); the current value when this
                    // is not a drag that folds into an earlier step
                    let p0 = start_seq.and_then(|seq| effect_param_value_at(seq, c, &eff_id, eff_nth, &pid, at, ph)).unwrap_or(old);
                    // #4603: the other selected clips change by the same amount, in the same step.
                    // The tracks are visited once, for the clips and for the drag's starting values.
                    let mut skipped: Vec<(ClipId, &'static str)> = Vec::new();
                    if !with_set.is_empty() {
                        let baselines: std::collections::HashMap<ClipId, ParamValue> = start_seq
                            .map(|seq| {
                                seq.all_tracks()
                                    .flat_map(|t| t.items.iter())
                                    .filter(|i| with_set.contains(&i.id))
                                    .filter_map(|i| effect_param_value_in(i, seq.settings.frame_rate, &eff_id, eff_nth, &pid, at, ph).map(|b| (i.id, b)))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let value_playhead = (at.is_none() && !keyframe).then_some(ph);
                        let edit = CompanionEdit { effect_id: &eff_id, nth: eff_nth, pid: &pid, keyframe, value_playhead, new: &v, old: &p0 };
                        for t in q.all_tracks_mut() {
                            let locked = t.locked;
                            for oit in t.items.iter_mut().filter(|i| with_set.contains(&i.id)) {
                                let oc = oit.id;
                                if locked {
                                    skipped.push((oc, "its track is locked"));
                                    continue;
                                }
                                let o_edit = at.unwrap_or_else(|| oit.playhead_edit_time(ph, rate));
                                let omt = oit.effect_time_at(o_edit);
                                let otail = tail_end_time(oit, at, o_edit, rate);
                                if let Err(why) = edit.apply(oit, omt, otail, baselines.get(&oc).cloned()) {
                                    skipped.push((oc, why));
                                }
                            }
                        }
                        skipped.sort_by_key(|(oc, _)| oc.0);
                    }
                    Ok((keyframes, accepted_value, skipped))
                })?;
                // Only a committed edit may stop the running analysis: a request the edit refuses
                // (an unanimated `stabilize` with `keyframe: true`) leaves the job running.
                if (stabilize_off || stops_stabilizer)
                    && let Some(idx) = effect_at
                {
                    crate::stabilizer::cancel(s, c, idx);
                }
                // 0 keyframes: the value is static (`time` was not used)
                let mut out = json!({"keyframes": keyframes, "param": pid, "value": value});
                // Deinterlace works on the decoded source frame: say what it does for the clip (rule 15)
                // the instance the edit named, found as the edit found it
                let deinterlace_at = s.active_sequence().and_then(|q| q.find_item(c)).and_then(|(_, it)| {
                    let i = match &eff {
                        Value::Number(n) => n.as_u64().unwrap_or(0) as usize,
                        Value::String(id) => it.effects.iter().position(|e| &e.effect == id)?,
                        _ => return None,
                    };
                    it.effects.get(i).is_some_and(|e| e.effect == filmcraft_render::deinterlace::EFFECT_ID).then_some(i)
                });
                if let Some(i) = deinterlace_at
                    && let Some(status) = crate::clip_ops::deinterlace_status(s, c)
                    && let Some(it) = s.active_sequence().and_then(|q| q.find_item(c).map(|(_, it)| it))
                {
                    use filmcraft_render::deinterlace::{EFFECT_ID, shows_param};
                    let first_enabled = it.effects.iter().position(|e| e.enabled && e.effect == EFFECT_ID);
                    // the edited instance's own notes: none for a disabled one, NotUsed for a later
                    // enabled one, the clip's status notes for the one that is used
                    out["notes"] = json!(crate::clip_ops::deinterlace_instance_notes(s, it, i).iter().map(|n| n.text()).collect::<Vec<_>>());
                    out["status"] = status;
                    // Motion Threshold is stored whatever the method, but only Motion Adaptive reads it
                    if pid == "threshold"
                        && first_enabled == Some(i)
                        && !shows_param(&it.effects[i], "threshold")
                        && let Some(notes) = out["notes"].as_array_mut()
                    {
                        notes.push(json!("Motion Threshold applies to Motion Adaptive only."));
                    }
                }
                if !with.is_empty() {
                    // the clips of `with` that were left alone, and why
                    out["skipped"] = skipped.into_iter().map(|(oc, why)| json!({"clip": oc.0, "reason": why})).collect();
                }
                Ok(out)
            }
        ),
        cmd!(
            "effects.toggleAnimation",
            "Toggle Animation",
            [],
            None,
            r#"{"clip":id,"effect":str|index,"param":str,"mask":n?,"interp":"linear|bezier|autoBezier|continuousBezier|hold|easeIn|easeOut"?}"#,
            has_seq,
            |s, p| {
                let c = clip_p(p, "clip").ok_or_else(|| bad("effects.toggleAnimation", "need `clip`"))?;
                let pid = str_p(p, "param").ok_or_else(|| bad("effects.toggleAnimation", "need `param`"))?.to_string();
                let eff = p.get("effect").cloned().unwrap_or(json!("motion"));
                let interp = str_p(p, "interp").map(parse_interpolation);
                let ph = s.playhead();
                s.edit_sequence("Toggle Animation", |q, _, _| {
                    let rate = q.settings.frame_rate;
                    let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
                    let mt = it.effect_time_at(it.playhead_edit_time(ph, rate));
                    let e = match &eff {
                        Value::Number(n) => it.effects.get_mut(n.as_u64().unwrap_or(0) as usize),
                        Value::String(sid) => it.effects.iter_mut().find(|e| &e.effect == sid),
                        _ => None,
                    }
                    .ok_or_else(|| bad("effects.toggleAnimation", "no such effect"))?;
                    if !e.param_applies(&pid) {
                        return Err(bad(
                            "effects.toggleAnimation",
                            format!("`{pid}` applies to new Lens Distortion instances only; this one was saved before it existed and ignores it"),
                        ));
                    }
                    // a parameter an older instance lacks (added to the effect later) starts from the
                    // value it renders with (`missing_value`), without touching an existing one
                    if p.get("mask").is_none_or(Value::is_null)
                        && !e.params.contains_key(&pid)
                        && let Some(v) = e.def().and_then(|d| d.param(&pid)).map(|d| e.missing_value(d).clone())
                    {
                        e.params.insert(pid.clone(), filmcraft_project::Param::new(v));
                    }
                    // a parameter that can't be animated gets no keyframes, as `effects.setParam` refuses them
                    // (a mask's own parameters have no definition); stray keys it already has can still go
                    let animatable = u64_p(p, "mask").is_some() || e.def().and_then(|d| d.param(&pid)).is_none_or(|d| d.animatable);
                    // A graphic layer renders its keys at the playhead even for a parameter marked
                    // non-animatable, so removing a stray key must keep the rendered value.
                    let layer = filmcraft_project::graphic::is_layer(e);
                    let fill_alpha = u64_p(p, "mask").is_none() && e.effect == "lens_distortion" && pid == "fill_alpha";
                    let prm = crate::masks::target_param(e, p, &pid).ok_or_else(|| bad("effects.toggleAnimation", "no such param"))?;
                    if (!animatable || fill_alpha) && prm.keyframes.is_empty() {
                        return Err(bad("effects.toggleAnimation", format!("`{pid}` cannot be animated")));
                    }
                    if animatable || layer {
                        prm.toggle_animation(mt);
                    } else {
                        prm.toggle_animation_keep_static(mt);
                    }
                    if let Some(interp) = interp
                        && let Some(key) = prm.keyframes.first_mut()
                    {
                        key.interp = interp;
                    }
                    Ok(())
                })?;
                Ok(Value::Null)
            }
        ),
        cmd!("effects.toggleEnabled", "Toggle Effect", [], None, r#"{"clip":id,"index":n}"#, has_seq, |s, p| {
            let c = clip_p(p, "clip").ok_or_else(|| bad("effects.toggleEnabled", "need `clip`"))?;
            let idx = u64_p(p, "index").unwrap_or(0) as usize;
            s.edit_sequence("Toggle Effect", |q, _, _| {
                let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
                if let Some(e) = it.effects.get_mut(idx) {
                    e.enabled = !e.enabled;
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        cmd!("effects.reset", "Reset Effect", [], None, r#"{"clip":id,"index":n}"#, has_seq, |s, p| {
            let c = clip_p(p, "clip").ok_or_else(|| bad("effects.reset", "need `clip`"))?;
            let idx = u64_p(p, "index").unwrap_or(0) as usize;
            let frame = s.active_sequence().map(|q| (q.settings.width, q.settings.height)).unwrap_or((1920, 1080));
            let source = s.active_sequence().and_then(|q| q.find_item(c)).and_then(|(_, i)| s.project.source_size(i.item)).unwrap_or(frame);
            let ph = s.playhead();
            s.edit_sequence("Reset Effect", |q, _, _| {
                let rate = q.settings.frame_rate;
                let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
                let t_edit = it.playhead_edit_time(ph, rate);
                let (mt, tail) = (it.effect_time_at(t_edit), tail_end_time(it, None, t_edit, rate));
                if let Some(e) = it.effects.get_mut(idx) {
                    reset_params(e, None, frame, source, mt, tail);
                }
                Ok(())
            })?;
            crate::stabilizer::cancel(s, c, idx);
            Ok(Value::Null)
        }),
        cmd!("effects.resetParam", "Reset Parameter", [], None, r#"{"clip":id,"effect":str|index,"param":str}"#, has_seq, |s, p| {
            let c = clip_p(p, "clip").ok_or_else(|| bad("effects.resetParam", "need `clip`"))?;
            let pid = str_p(p, "param").ok_or_else(|| bad("effects.resetParam", "need `param`"))?.to_string();
            let eff = p.get("effect").cloned().unwrap_or(json!("motion"));
            let effect_at = match &eff {
                Value::Number(n) => n.as_u64().map(|n| n as usize),
                Value::String(sid) => s.active_sequence().and_then(|q| q.find_item(c)).and_then(|(_, it)| it.effects.iter().position(|e| &e.effect == sid)),
                _ => None,
            };
            let frame = s.active_sequence().map(|q| (q.settings.width, q.settings.height)).unwrap_or((1920, 1080));
            let source = s.active_sequence().and_then(|q| q.find_item(c)).and_then(|(_, i)| s.project.source_size(i.item)).unwrap_or(frame);
            let ph = s.playhead();
            s.edit_sequence("Reset Parameter", |q, _, _| {
                let rate = q.settings.frame_rate;
                let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
                let t_edit = it.playhead_edit_time(ph, rate);
                let (mt, tail) = (it.effect_time_at(t_edit), tail_end_time(it, None, t_edit, rate));
                let e = match &eff {
                    Value::Number(n) => it.effects.get_mut(n.as_u64().unwrap_or(0) as usize),
                    Value::String(sid) => it.effects.iter_mut().find(|e| &e.effect == sid),
                    _ => None,
                }
                .ok_or_else(|| bad("effects.resetParam", "no such effect on clip"))?;
                if !reset_params(e, Some(&pid), frame, source, mt, tail) {
                    return Err(bad("effects.resetParam", format!("no param `{pid}`")));
                }
                Ok(())
            })?;
            if let Some(idx) = effect_at {
                crate::stabilizer::cancel(s, c, idx);
            }
            Ok(Value::Null)
        }),
        cmd!(
            "effects.addKeyframe",
            "Add/Remove Keyframe",
            [],
            None,
            r#"{"clip":id,"effect":str|index,"param":str,"mask":n?,"time":ticks?,"interp":"linear|bezier|autoBezier|continuousBezier|hold|easeIn|easeOut"?}"#,
            has_seq,
            |s, p| { keyframe_op(s, p, "add") }
        ),
        cmd!("effects.deleteKeyframe", "Delete Keyframe", [], None, r#"{"clip":id,"effect":str|index,"param":str,"mediaTime":ticks}"#, has_seq, |s, p| {
            keyframe_op(s, p, "delete")
        }),
        cmd!(
            "effects.deleteKeyframes",
            "Delete Keyframes",
            [],
            None,
            r#"{"keyframes":[{"clip":id,"effect":index,"param":str,"mask":n?,"time":mediaTicks}]}"#,
            has_seq,
            crate::keyframe_move::delete_many
        ),
        cmd!(
            "effects.moveKeyframe",
            "Move Keyframe",
            [],
            None,
            r#"{"clip":id,"effect":str|index,"param":str,"mediaTime":ticks,"to":ticks,"value":any?,"merge":bool?,"begin":bool?}"#,
            has_seq,
            |s, p| keyframe_op(s, p, "move")
        ),
        cmd!(
            "effects.moveKeyframes",
            "Move Keyframes",
            [],
            None,
            r#"{"keyframes":[{"clip":id,"effect":index,"param":str,"mask":n?,"time":mediaTicks}],"delta":timelineTicks,"copy":bool?}"#,
            has_seq,
            crate::keyframe_move::move_many
        ),
        cmd!(
            "effects.setInterpolation",
            "Keyframe Interpolation",
            [],
            None,
            r#"{"clip":id,"effect":str|index,"param":str,"mediaTime":ticks,"interpolation":"linear|bezier|autoBezier|continuousBezier|hold|easeIn|easeOut"}|{"keyframes":[{"clip":id,"effect":index,"param":str,"mask":n?,"time":mediaTicks}],"interpolation":str}"#,
            has_seq,
            |s, p| if p.get("keyframes").is_some() { crate::keyframe_move::interpolate_many(s, p) } else { keyframe_op(s, p, "interp") }
        ),
        cmd!(
            "effects.setKeyframe",
            "Edit Keyframe",
            [],
            None,
            r#"{"clip":id,"effect":str|index,"param":str,"mediaTime":ticks,"value":any?,"inInfluence":0..1?,"outInfluence":0..1?,"merge":bool?,"begin":bool?}"#,
            has_seq,
            |s, p| keyframe_op(s, p, "set")
        ),
        cmd!(
            "effects.setVolumes",
            "Change Volume",
            [],
            None,
            r#"{"levels":[{"clip":id,"mediaTime":ticks?,"value":dB}],"merge":bool|key?,"begin":bool?} (the Volume level of several clips as one undo step: the keyframe at `mediaTime`, or without it the level of a clip that is not animated)"#,
            has_seq,
            set_volumes
        ),
        // ================= Project panel =================
        cmd!("project.select", "Select Project Items", [], None, r#"{"items":[id]}"#, always, |s, p| {
            s.state.project_selection =
                p.get("items").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_u64().map(ItemId)).collect()).unwrap_or_default();
            Ok(Value::Null)
        }),
        cmd!("project.delete", "Clear", [], Some("Delete"), r#"{"items":[id]?}"#, has_project_selection, |s, p| {
            let asked: Vec<ItemId> = p
                .get("items")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_u64().map(ItemId)).collect())
                .unwrap_or_else(|| s.state.project_selection.clone());
            // A bin named here goes with everything in it, as in the Project panel of any editor.
            let root = s.project.root.id;
            let named: Vec<filmcraft_project::BinId> =
                asked.iter().map(|i| filmcraft_project::BinId(i.0)).filter(|b| *b != root && s.project.root.find_bin(*b).is_some()).collect();
            // a bin inside another named bin goes with that one
            let bins: Vec<filmcraft_project::BinId> = named
                .iter()
                .copied()
                .filter(|b| !named.iter().any(|o| o != b && s.project.root.find_bin(*o).is_some_and(|o| o.find_bin(*b).is_some())))
                .collect();
            let mut items: Vec<ItemId> = asked.iter().copied().filter(|i| !named.contains(&filmcraft_project::BinId(i.0))).collect();
            for b in &bins {
                if let Some(bin) = s.project.root.find_bin(*b) {
                    bin.all_items(&mut items);
                }
            }
            items.sort_by_key(|i| i.0);
            items.dedup();
            let mut used = std::collections::HashSet::new();
            for it in s.project.sequences().filter(|it| !items.contains(&it.id)) {
                if let Some(q) = it.as_sequence() {
                    for t in q.all_tracks() {
                        for clip in t
                            .items
                            .iter()
                            .filter(|clip| !items.contains(&clip.item) || s.project.item(clip.item).is_some_and(|item| matches!(item.kind, ItemKind::Media(_))))
                        {
                            // Preserve the whole valid file-backed chain, not just its root.
                            if !s.project.resolve_media(clip.item).is_some_and(|(_, media, _)| matches!(media.media, MediaRef::File { .. })) {
                                continue;
                            }
                            let mut id = clip.item;
                            for _ in 0..16 {
                                used.insert(id);
                                match s.project.item(id).map(|item| &item.kind) {
                                    Some(ItemKind::Subclip { parent, .. }) => id = *parent,
                                    _ => break,
                                }
                            }
                        }
                    }
                }
            }
            let mut gone = Vec::new();
            let mut offlined = Vec::new();
            let mut retained_subclips = Vec::new();
            for i in items {
                let keep = used.contains(&i)
                    && s.project.item(i).and_then(filmcraft_project::ProjectItem::as_media).is_some_and(|m| matches!(m.media, MediaRef::File { .. }));
                if keep {
                    offlined.push(i);
                } else if used.contains(&i) && s.project.item(i).is_some_and(|item| matches!(item.kind, ItemKind::Subclip { .. })) {
                    retained_subclips.push(i);
                } else {
                    gone.push(i);
                }
            }
            s.edit("Clear", |pr, st| {
                for i in &offlined {
                    if let Some(m) = pr.item_mut(*i).and_then(filmcraft_project::ProjectItem::as_media_mut) {
                        m.offline = true;
                    }
                }
                for b in &bins {
                    pr.root.remove_bin(*b);
                }
                for i in offlined.iter().chain(&retained_subclips) {
                    if pr.root.parent_of(*i).is_none() {
                        pr.root.children.push(filmcraft_project::BinEntry::Item(*i));
                    }
                }
                for i in &gone {
                    pr.items.remove(i);
                    pr.root.remove_item(*i);
                }
                let invalid_take_sources: std::collections::HashSet<ItemId> = pr
                    .items
                    .values()
                    .filter_map(filmcraft_project::ProjectItem::as_script)
                    .flat_map(|doc| doc.slates.iter().flat_map(|slate| &slate.takes))
                    .filter_map(|take| take.source)
                    .filter(|source| {
                        !pr.item(*source).is_some_and(|item| match &item.kind {
                            ItemKind::Media(_) => true,
                            ItemKind::Subclip { .. } => pr.resolve_media(*source).is_some(),
                            ItemKind::Sequence(sequence) => sequence.multicam.is_some(),
                            _ => false,
                        })
                    })
                    .collect();
                for it in pr.items.values_mut() {
                    if let Some(doc) = it.as_script_mut() {
                        for source in gone.iter().chain(&offlined).chain(&retained_subclips).chain(&invalid_take_sources) {
                            doc.unbind_source(*source);
                        }
                    }
                }
                let seq_ids: Vec<ItemId> = pr.sequences().map(|q| q.id).collect();
                for sid in seq_ids {
                    if let Some(q) = pr.sequence_mut(sid) {
                        for t in q.all_tracks_mut() {
                            t.items.retain(|x| !gone.contains(&x.item));
                        }
                    }
                }
                st.project_selection.clear();
                Ok(())
            })?;
            for i in gone.iter().chain(&offlined) {
                s.media.remove(*i);
            }
            crate::relink::refresh(s);
            s.fix_state();
            Ok(json!({"items": gone.len(), "bins": bins.len(), "offline": offlined.len()}))
        }),
        cmd!("project.moveToBin", "Move to Bin", [], None, r#"{"items":[id|binId]?,"bin":binId|null}"#, always, |s, p| {
            let items: Vec<ItemId> = match p.get("items").and_then(Value::as_array) {
                Some(a) => a.iter().filter_map(|v| v.as_u64().map(ItemId)).collect(),
                None => s.state.project_selection.clone(),
            };
            if items.is_empty() {
                return Err(bad("project.moveToBin", "need `items` (or a Project panel selection)"));
            }
            let bin = u64_p(p, "bin").map(filmcraft_project::BinId);
            let moved = s.edit("Move to Bin", |pr, _| pr.move_to_bin(&items, bin).ok_or_else(|| bad("project.moveToBin", "no such bin")))?;
            Ok(json!({"moved": moved}))
        }),
        cmd!("project.setMarks", "Set Source In/Out", [], None, r#"{"item":id,"in":ticks?|null,"out":ticks?|null}"#, always, |s, p| {
            let id = item_p(p, "item").or(s.state.source_item).ok_or_else(|| bad("project.setMarks", "need `item`"))?;
            let p = p.clone();
            s.edit("Mark", |pr, _| {
                let it = pr.item_mut(id).ok_or_else(|| bad("project.setMarks", "no such item"))?;
                // an ordinary In/Out replaces that side's split points
                if p.get("in").is_some() {
                    it.split.video_in = None;
                    it.split.audio_in = None;
                }
                if p.get("out").is_some() {
                    it.split.video_out = None;
                    it.split.audio_out = None;
                }
                if let Some(m) = it.as_media_mut() {
                    if let Some(v) = p.get("in") {
                        m.mark_in = v.as_i64().map(Tick);
                    }
                    if let Some(v) = p.get("out") {
                        m.mark_out = v.as_i64().map(Tick);
                    }
                } else if let Some(q) = it.as_sequence_mut() {
                    // a sequence loaded in the Source Monitor is marked like a clip: these are the
                    // sequence's own In and Out
                    if let Some(v) = p.get("in") {
                        q.mark_in = v.as_i64().map(Tick);
                        q.split.video_in = None;
                        q.split.audio_in = None;
                    }
                    if let Some(v) = p.get("out") {
                        q.mark_out = v.as_i64().map(Tick);
                        q.split.video_out = None;
                        q.split.audio_out = None;
                    }
                }
                Ok(())
            })?;
            Ok(Value::Null)
        }),
        // ================= Queries =================
        query!("command.list", "List Commands", "{}", |s, _| {
            Ok(Value::Array(
                command_specs()
                    .iter()
                    .map(|c| {
                        let bound = s.shortcuts.for_command(c.id);
                        let all: Vec<&str> = bound.iter().map(|b| b.0.as_str()).collect();
                        json!({"id": c.id, "label": c.label, "menu": c.menu, "shortcut": s.shortcuts.primary(c.id), "shortcuts": all, "defaultShortcut": c.shortcut, "params": c.params, "enabled": (c.enabled)(s).is_ok()})
                    })
                    .collect(),
            ))
        }),
        query!("project.inspect", "Inspect Project", "{}", |s, _| Ok(crate::commands::inspect_project(s))),
        query!("sequence.inspect", "Inspect Sequence", r#"{"item":id?,"from":ticks|time?,"to":ticks|time?}"#, |s, p| {
            let id = item_p(p, "item").or(s.state.active_sequence).ok_or(EngineError::NoSequence)?;
            let q = s.project.sequence(id).ok_or(EngineError::NoSequence)?;
            let window = inspect_window(p, q)?;
            Ok(inspect_sequence(s, id, q, window))
        }),
        query!("state.inspect", "Inspect Editor State", "{}", |s, _| Ok(serde_json::to_value(&s.state).unwrap_or_default())),
        query!(
            "effects.list",
            "List Effects",
            r#"{"kind":"Video"|"Audio"|"VideoTransition"|"AudioTransition"?,"folder":"Video Transitions/Wipe"?,"detail":bool?}"#,
            |_, p| Ok(list_effects(p))
        ),
        query!("history.list", "List History", "{}", |s, _| Ok(
            json!({"undo": s.history.undo.iter().map(|h| &h.0).collect::<Vec<_>>(), "redo": s.history.redo.iter().map(|h| &h.0).collect::<Vec<_>>()})
        )),
    ];
    crate::sequence_tools::splice(&mut v);
    v.extend(crate::captions::commands());
    v.extend(crate::settings::commands());
    v.extend(crate::mixer::commands());
    v.extend(crate::multicam::commands());
    v.extend(crate::essential_sound::commands());
    v.extend(crate::color::commands());
    v.extend(crate::raw_settings::commands());
    v.extend(crate::graphics::commands());
    v.extend(crate::graphic_templates::commands());
    v.extend(crate::shortcuts::commands());
    v.extend(crate::relink::commands());
    v.extend(crate::proxies::commands());
    v.extend(crate::project_manager::commands());
    v.extend(crate::masks::commands());
    v.extend(crate::stabilizer::commands());
    #[cfg(not(target_arch = "wasm32"))]
    v.extend([
        CommandSpec {
            enabled: crate::folder_recovery::available,
            ..query!("project.recoveryVersions", "Sequence Recovery…", r#"{"before":int?}"#, Session::recovery_versions)
        },
        CommandSpec {
            enabled: crate::folder_recovery::available,
            ..query!("project.recoverySequences", "List Saved Sequences", r#"{"revision":str}"#, Session::recovery_sequences)
        },
        cmd!(
            "project.restoreSequenceCopy",
            "Restore Copy",
            [],
            None,
            r#"{"revision":str,"sequence":id}"#,
            crate::folder_recovery::available,
            Session::restore_sequence_copy
        ),
        CommandSpec {
            enabled: crate::folder_recovery::available,
            ..query!("project.recoveryRetention", "Bin Backup Limits…", "{}", Session::recovery_retention)
        },
        cmd!(
            "project.configureRetention",
            "Apply Backup Limits",
            [],
            None,
            r#"{"previous":object,"policy":object}"#,
            crate::folder_recovery::available,
            Session::configure_retention
        ),
        CommandSpec {
            enabled: crate::folder_recovery::available,
            ..query!("project.previewCleanup", "Preview Backup Cleanup…", "{}", Session::preview_cleanup)
        },
        cmd!("project.cleanUpBackups", "Clean Up Backups", [], None, r#"{"confirmation":str}"#, crate::folder_recovery::available, Session::clean_up_backups),
    ]);
    v.extend(crate::presets::commands());
    v.extend(crate::export_tools::commands());
    v.extend(crate::transcript::commands());
    v.extend(crate::panels::commands());
    v.extend(crate::scopes::commands());
    v.extend(crate::remix::commands());
    v.extend(crate::voiceover::commands());
    v.extend(crate::narration::commands());
    v.extend(crate::keyboard::commands());
    v.extend(crate::project_panel::commands());
    v.extend(crate::media_browser::commands());
    v.extend(crate::recent_projects::commands());
    v.extend(crate::paste_media::commands());
    v.extend(crate::script_commands::commands());
    v.extend(crate::marker_find::commands());
    // Edit ▸ Label ▸ <colour>, Paste Attributes, subclips, Video / Audio Options, Replace With Clip…
    // and their menu order
    crate::clip_ops::apply_layout(&mut v);
    // Search Bin, Find, Project Settings, Scene Edit Detection, Normalize Mix Track… (M3.11)
    crate::project_tools::apply_layout(&mut v);
    // Markers ▸ Add Colored Marker ▸ <color>, after the Add Marker commands
    crate::marker_color_commands::insert(&mut v);
    v.shrink_to_fit();
    v
}

/// Put `e`'s parameters (all of them, or only `only`) back to their defaults, as Premiere's reset
/// buttons do: a parameter that is not animated gets its default as its static value, and an
/// animated one keeps its keyframes and gets the default as a keyframe at media time `mt` (on the
/// clip's last frame, `tail` also names a key to replace, see [`move_tail_key_to`]).
/// Masks are left alone. Returns whether any parameter was reset. "Auto" points are centred as
/// when the effect was added: a standard effect's in the clip's `source` picture it runs on.
fn reset_params(e: &mut filmcraft_project::EffectInstance, only: Option<&str>, frame: (u32, u32), source: (u32, u32), mt: Tick, tail: Option<Tick>) -> bool {
    let Some(d) = e.def() else { return false };
    let mut fresh = d.instance();
    if e.effect == "light_leaks" && !e.uses_light_leak_washes() {
        for pd in &d.params {
            if let Some(param) = fresh.params.get_mut(pd.id) {
                param.value = e.missing_value(pd).clone();
            }
        }
    }
    if e.effect == "fft_filter"
        && !e.uses_linear_fft_hz()
        && let Some(pd) = d.param("interp")
        && let Some(param) = fresh.params.get_mut(pd.id)
    {
        param.value = e.missing_value(pd).clone();
    }
    resolve_auto_points(&mut fresh, if d.intrinsic { frame } else { source }, source);
    // A graphic layer renders saved keys even on parameters marked non-animatable; reset them at
    // `mt` without creating animation where none exists.
    let graphic_layer = filmcraft_project::graphic::is_layer(e);
    let mut any = false;
    for (id, prm) in fresh.params {
        // a hidden flag such as `reference_sign` is not a parameter: it stays as the instance has it
        if only.is_some_and(|o| o != id) || d.param(&id).is_none() || !e.param_applies(&id) {
            continue;
        }
        any = true;
        match e.params.get_mut(&id) {
            Some(old)
                if (d.param(&id).is_some_and(|p| p.animatable) || (e.effect == "motion" && id == "uniform_scale") || graphic_layer) && old.is_animated() =>
            {
                move_tail_key_to(old, mt, tail);
                old.set_at(mt, prm.value);
            }
            _ => {
                e.params.insert(id, prm);
            }
        }
    }
    // any reset of Warp Stabilizer changes what was analysed: the flag goes off and the analysis
    // goes with it, so the button has to be pressed again
    if any {
        crate::stabilizer::clear_analysis(e);
    }
    any
}

/// The `interpolation` parameter; a missing or unknown name is linear.
pub(crate) fn interpolation_p(p: &Value) -> filmcraft_project::Interpolation {
    str_p(p, "interpolation").map(parse_interpolation).unwrap_or_default()
}

fn parse_interpolation(name: &str) -> filmcraft_project::Interpolation {
    match name.to_ascii_lowercase().as_str() {
        "bezier" => filmcraft_project::Interpolation::Bezier,
        "autobezier" => filmcraft_project::Interpolation::AutoBezier,
        "continuousbezier" => filmcraft_project::Interpolation::ContinuousBezier,
        "hold" => filmcraft_project::Interpolation::Hold,
        "easein" => filmcraft_project::Interpolation::EaseIn,
        "easeout" => filmcraft_project::Interpolation::EaseOut,
        _ => filmcraft_project::Interpolation::Linear,
    }
}

/// `effects.addKeyframe` / `deleteKeyframe` / `moveKeyframe` / `setKeyframe` / `setKeyframeInterpolation`.
/// An explicit `time` keeps its place, outside the clip too (#1055, as in `effects.setParam`); only
/// the playhead fallback is held on the clip's last frame (`TrackItem::playhead_edit_time`). `add` replies `{added, mediaTime}`:
/// whether it added the keyframe or (it is a toggle) removed the one there, and the media time of
/// that keyframe. On the clip's last frame, adding beside a key saved on the last tick moves that key
/// to the frame's start instead (also `added`). `delete` replies `{removed}`: whether a keyframe sat exactly at `mediaTime`.
fn keyframe_op(s: &mut Session, p: &Value, op: &str) -> Result<Value> {
    let c = clip_p(p, "clip").ok_or_else(|| bad("keyframe", "need `clip`"))?;
    let pid = str_p(p, "param").ok_or_else(|| bad("keyframe", "need `param`"))?.to_string();
    let eff = p.get("effect").cloned().unwrap_or(json!("motion"));
    let at = time_p(s, p, "");
    let playhead = s.playhead();
    let mtime = p.get("mediaTime").and_then(Value::as_i64).map(Tick);
    let to = p.get("to").and_then(Value::as_i64).map(Tick);
    let label = match op {
        "add" => "Add Keyframe",
        "delete" => "Delete Keyframe",
        "move" => "Move Keyframe",
        "set" => "Edit Keyframe",
        _ => "Keyframe Interpolation",
    };
    // a keyframe dragged on the timeline is one undo step, like a dragged value
    let merge = merge_key_p(p, || format!("keyframe:{op}:{}:{eff}:{pid}:{}", c.0, p.get("mask").unwrap_or(&Value::Null)));
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    s.edit_sequence_as(label, merge.as_deref(), |q, _, _| {
        let mut reply = Value::Null;
        let rate = q.settings.frame_rate;
        let (_, it) = q.find_item_mut(c).ok_or(filmcraft_edit::EditError::NoItem(c))?;
        let t_edit = at.unwrap_or_else(|| it.playhead_edit_time(playhead, rate));
        let (mt_now, tail) = (it.effect_time_at(t_edit), tail_end_time(it, at, t_edit, rate));
        let e = match &eff {
            Value::Number(n) => it.effects.get_mut(n.as_u64().unwrap_or(0) as usize),
            Value::String(sid) => it.effects.iter_mut().find(|e| &e.effect == sid),
            _ => None,
        }
        .ok_or_else(|| bad("keyframe", "no such effect"))?;
        // the parameter's hard range, as `effects.setParam` checks it
        let range = crate::masks::target_def(e, p, &pid).and_then(|d| match d.kind {
            filmcraft_project::ParamKind::Float { min, max, .. } => Some((min, max)),
            _ => None,
        });
        // `v` as a value of the kind of `like`, and refused outside the range
        let typed = |like: &ParamValue, v: &Value| json_to_param(like, v).ok_or_else(|| bad("keyframe", "value has the wrong type"));
        let in_range = |v: ParamValue| match (range, &v) {
            (Some((min, max)), ParamValue::Float(x)) if !(min..=max).contains(x) => {
                Err(bad("keyframe", format!("`{pid}` must be between {min} and {max}, got {x}")))
            }
            _ => Ok(v),
        };
        // a stored keyframe can be outside the range and keeps the value it has; a new one has no stored value to keep
        let allowed = |stored: &ParamValue, v: &Value| {
            let v = typed(stored, v)?;
            if v == *stored { Ok(v) } else { in_range(v) }
        };
        // whether the parameter may be animated, as `effects.setParam` checks it (a mask's own parameters have no definition)
        let animatable = u64_p(p, "mask").is_some() || e.def().and_then(|d| d.param(&pid)).is_none_or(|d| d.animatable);
        let layer = filmcraft_project::graphic::is_layer(e);
        let fill_alpha = u64_p(p, "mask").is_none() && e.effect == "lens_distortion" && pid == "fill_alpha";
        let prm = crate::masks::target_param(e, p, &pid).ok_or_else(|| bad("keyframe", "no such param"))?;
        match op {
            "add" => {
                // a parameter that can't be animated gets no new keyframe; one already there can still be removed
                // a key saved on the last tick is this frame's key: it comes to where the panels read
                let moved = move_tail_key_to(prm, mt_now, tail);
                // Toggle an existing key off even on Fill Alpha, which otherwise takes no keys.
                if (!animatable || fill_alpha) && !prm.keyframes.iter().any(|k| k.time == mt_now) {
                    return Err(bad("keyframe", format!("`{pid}` cannot be animated")));
                }
                // toggle: remove if a keyframe sits at the playhead, else add. Fill Alpha and other parameters
                // that take no keys (graphic layers aside) toggle a moved one off like any other
                let takes_keys = animatable || layer;
                let added = (moved && takes_keys && !fill_alpha)
                    || !if takes_keys { prm.remove_keyframe_at(mt_now) } else { prm.remove_keyframe_at_keep_static(mt_now) };
                if added {
                    if !moved {
                        prm.add_keyframe(mt_now);
                    }
                    let value = p.get("value");
                    let interp = str_p(p, "interp").map(parse_interpolation);
                    if (value.is_some() || interp.is_some())
                        && let Ok(i) = prm.keyframes.binary_search_by_key(&mt_now, |k| k.time)
                    {
                        let key = &mut prm.keyframes[i];
                        if let Some(v) = value {
                            key.value = in_range(typed(&key.value, v)?)?;
                        }
                        if let Some(interp) = interp {
                            key.interp = interp;
                        }
                    }
                }
                reply = json!({"added": added, "mediaTime": mt_now.0});
            }
            "delete" => {
                let at = mtime.ok_or_else(|| bad("keyframe", "need `mediaTime`"))?;
                let removed = if animatable || layer { prm.remove_keyframe_at(at) } else { prm.remove_keyframe_at_keep_static(at) };
                reply = json!({"removed": removed});
            }
            "move" => {
                let from = mtime.ok_or_else(|| bad("keyframe", "need `mediaTime`"))?;
                let to = to.ok_or_else(|| bad("keyframe", "need `to`"))?;
                if let Some(i) = prm.keyframes.iter().position(|k| k.time == from) {
                    let mut k = prm.keyframes.remove(i);
                    k.time = to;
                    if let Some(v) = p.get("value") {
                        k.value = allowed(&k.value, v)?;
                    }
                    prm.keyframes.retain(|x| x.time != to);
                    let at = prm.keyframes.partition_point(|x| x.time < to);
                    prm.keyframes.insert(at, k);
                }
            }
            "set" => {
                let at = mtime.ok_or_else(|| bad("keyframe", "need `mediaTime`"))?;
                let k = prm.keyframes.iter_mut().find(|k| k.time == at).ok_or_else(|| bad("keyframe", "no keyframe at that time"))?;
                if let Some(v) = p.get("value") {
                    k.value = allowed(&k.value, v)?;
                }
                if let Some(x) = f64_p(p, "inInfluence") {
                    k.in_influence = x.clamp(0.01, 1.0);
                }
                if let Some(x) = f64_p(p, "outInfluence") {
                    k.out_influence = x.clamp(0.01, 1.0);
                }
            }
            _ => {
                let at = mtime.unwrap_or(mt_now);
                let k = prm.keyframes.iter_mut().find(|k| k.time == at).ok_or_else(|| bad("keyframe", "no keyframe at that time"))?;
                k.interp = interpolation_p(p);
            }
        }
        Ok(reply)
    })
}

/// `effects.setVolumes`: several clips' Volume levels as one edit, all or nothing.
fn set_volumes(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "effects.setVolumes";
    let levels = p.get("levels").and_then(Value::as_array).ok_or_else(|| bad(CMD, "need `levels`"))?;
    let levels: Vec<(ClipId, Option<Tick>, f64)> = levels
        .iter()
        .map(|l| {
            let clip = clip_p(l, "clip").ok_or_else(|| bad(CMD, "each level needs `clip`"))?;
            let time = match l.get("mediaTime") {
                None | Some(Value::Null) => None,
                Some(t) => Some(Tick(t.as_i64().ok_or_else(|| bad(CMD, "`mediaTime` must be ticks"))?)),
            };
            Ok((clip, time, f64_p(l, "value").ok_or_else(|| bad(CMD, "each level needs `value`"))?))
        })
        .collect::<Result<_>>()?;
    let merge = merge_key_p(p, || "setVolumes".to_owned());
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    s.edit_sequence_as("Change Volume", merge.as_deref(), |q, _, _| {
        for (clip, time, value) in levels {
            let (_, it) = q.find_item_mut(clip).ok_or(filmcraft_edit::EditError::NoItem(clip))?;
            let effect = it.effect_mut("volume").ok_or_else(|| bad(CMD, format!("clip {} has no Volume", clip.0)))?;
            if let Some(filmcraft_project::ParamKind::Float { min, max, .. }) = effect.def().and_then(|d| d.param("level")).map(|d| &d.kind)
                && !(*min..=*max).contains(&value)
            {
                return Err(bad(CMD, format!("`value` must be between {min} and {max}, got {value}")));
            }
            let level = effect.param_mut("level").ok_or_else(|| bad(CMD, format!("clip {} has no Volume", clip.0)))?;
            let slot = match time {
                Some(at) => level.keyframes.iter_mut().find(|k| k.time == at).map(|k| &mut k.value).ok_or_else(|| bad(CMD, "no keyframe at that time"))?,
                None if level.is_animated() => return Err(bad(CMD, format!("the Volume of clip {} is animated: name a keyframe with `mediaTime`", clip.0))),
                None => &mut level.value,
            };
            *slot = ParamValue::Float(value);
        }
        Ok(Value::Null)
    })
}

/// The active sequence's In to Out (Out inclusive; the whole sequence when neither is set).
pub(crate) fn in_out_range(s: &Session) -> Result<TimeRange> {
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let a = q.mark_in.unwrap_or(Tick::ZERO);
    let b = marked_end(q.mark_out, q.settings.frame_rate).unwrap_or(q.duration());
    if b <= a {
        return Err(EngineError::Other("In point is after Out point".into()));
    }
    Ok(TimeRange::from_bounds(a, b))
}

fn mark(s: &mut Session, p: &Value, is_in: bool) -> Result<Value> {
    let target_source = str_p(p, "target") == Some("source");
    if target_source {
        let item = s.state.source_item.ok_or_else(|| EngineError::Other("no source clip".into()))?;
        let t = source_mark_time(s, p, item);
        let key = if is_in { "in" } else { "out" };
        return s.execute("project.setMarks", json!({"item": item.0, key: t.0}));
    }
    let t = time_p(s, p, "").unwrap_or(s.playhead());
    s.edit_sequence(if is_in { "Mark In" } else { "Mark Out" }, |q, _, _| {
        if is_in {
            q.mark_in = Some(t);
            q.split.video_in = None;
            q.split.audio_in = None;
            if q.mark_out.is_some_and(|o| o < t) {
                q.mark_out = None;
            }
        } else {
            q.mark_out = Some(t);
            q.split.video_out = None;
            q.split.audio_out = None;
            if q.mark_in.is_some_and(|i| i > t) {
                q.mark_in = None;
            }
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

/// Set Work Area Bar In / Out Point: the work area starts (`is_in`) or ends at `time`, else at the
/// playhead. An In point at or after the end moves the end to the end of the sequence, or to one
/// frame after the In point when the In point is at or past the end of the sequence; an Out point
/// at or before the start moves the start to 0. With no work area yet, the other end is the end
/// or the start of the sequence.
fn set_work_area_point(s: &mut Session, p: &Value, is_in: bool) -> Result<Value> {
    let cmd = if is_in { "sequence.setWorkAreaIn" } else { "sequence.setWorkAreaOut" };
    let t = sequence_time_p(s, p, "", cmd)?.unwrap_or(s.playhead());
    let fd = s.sequence_rate().frame_duration();
    let seq = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (start, end) = seq.work_area.map(|w| (w.start, w.end())).unwrap_or((Tick::ZERO, seq.duration()));
    let (start, end) = if is_in {
        (t, if end > t { end } else { seq.duration().max(t + fd) })
    } else {
        if t <= Tick::ZERO {
            return Err(bad(cmd, "the Out point must be after the start of the sequence"));
        }
        (if start < t { start } else { Tick::ZERO }, t)
    };
    s.edit_sequence(if is_in { "Set Work Area Bar In Point" } else { "Set Work Area Bar Out Point" }, |q, _, _| {
        q.work_area = Some(TimeRange::from_bounds(start, end));
        Ok(())
    })?;
    Ok(json!({"start": start.0, "end": end.0}))
}

/// Decodes caller JSON using the stored parameter as a type template.
pub(crate) fn json_to_param(template: &ParamValue, v: &Value) -> Option<ParamValue> {
    Some(match template {
        ParamValue::Float(_) => ParamValue::Float(v.as_f64()?),
        ParamValue::Vec2(_) => {
            let a = v.as_array()?;
            ParamValue::Vec2(filmcraft_geom::Vec2::new(a.first()?.as_f64()?, a.get(1)?.as_f64()?))
        }
        ParamValue::Color(_) => match v {
            Value::String(s) => ParamValue::Color(filmcraft_color::parse_hex(s)?),
            Value::Array(a) => {
                let c = [
                    a.first()?.as_f64()? as f32,
                    a.get(1)?.as_f64()? as f32,
                    a.get(2)?.as_f64()? as f32,
                    a.get(3).and_then(Value::as_f64).unwrap_or(1.0) as f32,
                ];
                // a finite f64 such as 1e300 saturates to an infinite f32, which a saved project cannot reload
                if !c.iter().all(|x| x.is_finite()) {
                    return None;
                }
                ParamValue::Color(c)
            }
            _ => return None,
        },
        ParamValue::Bool(_) => ParamValue::Bool(v.as_bool()?),
        ParamValue::Choice(_) => ParamValue::Choice(u32::try_from(v.as_u64()?).ok()?),
        ParamValue::Text(_) => ParamValue::Text(v.as_str()?.to_string()),
        ParamValue::Path(_) => ParamValue::Path(crate::masks::path_from_json(v)?),
        ParamValue::Curve(_) => {
            let pts: Vec<[f32; 2]> = v.as_array()?.iter().filter_map(|p| Some([p.get(0)?.as_f64()? as f32, p.get(1)?.as_f64()? as f32])).collect();
            // a finite f64 such as 1e300 saturates to an infinite f32, which a saved project cannot reload
            if !pts.iter().flatten().all(|x| x.is_finite()) {
                return None;
            }
            ParamValue::Curve(pts)
        }
    })
}

/// Encode the accepted parameter value in the JSON shape returned to command callers.
fn param_value_to_json(value: &ParamValue) -> Value {
    match value {
        ParamValue::Float(value) => json!(value),
        ParamValue::Vec2(value) => json!([value.x, value.y]),
        ParamValue::Color(value) => json!(value),
        ParamValue::Bool(value) => json!(value),
        ParamValue::Choice(value) => json!(value),
        ParamValue::Text(value) => json!(value),
        ParamValue::Curve(value) => json!(value),
        ParamValue::Path(value) => crate::masks::path_to_json(value),
    }
}

fn copy_selection(s: &mut Session) {
    let Some(q) = s.active_sequence() else { return };
    let sel = with_links(s, &s.state.selection);
    let min = sel.iter().filter_map(|c| q.find_item(*c).map(|(_, i)| i.start)).min().unwrap_or_default();
    let max = sel.iter().filter_map(|c| q.find_item(*c).map(|(_, i)| i.end())).max().unwrap_or_default();
    // Copy Paste Includes Sequence Markers: the markers inside the copied span go along
    let markers: Vec<Marker> = if s.state.copy_paste_sequence_markers {
        q.markers.iter().filter(|m| m.start >= min && m.start < max).map(|m| Marker { start: m.start - min, ..m.clone() }).collect()
    } else {
        Vec::new()
    };
    let mut clip = Vec::new();
    // transitions go along with their clips: those whose every clip is copied (#3450)
    let mut transitions = Vec::new();
    let copied = |c: Option<ClipId>| c.is_none_or(|c| sel.contains(&c));
    for (kind, tracks) in [(TrackKind::Video, &q.video_tracks), (TrackKind::Audio, &q.audio_tracks)] {
        for (ti, t) in tracks.iter().enumerate() {
            for i in t.items.iter().filter(|i| sel.contains(&i.id)) {
                let mut c = i.clone();
                c.start -= min;
                clip.push((kind, ti, c));
            }
            for x in t.transitions.iter().filter(|x| (x.from.is_some() || x.to.is_some()) && copied(x.from) && copied(x.to)) {
                transitions.push((kind, ti, Transition { start: x.start - min, ..x.clone() }));
            }
        }
    }
    set_clipboard(&mut s.state, (clip, markers));
    s.state.clipboard_transitions = transitions;
}

/// Timeline clips (track kind, track index, item) and the sequence markers that go with them.
type Clipboard = (Vec<(TrackKind, usize, filmcraft_project::TrackItem)>, Vec<Marker>);

fn set_clipboard(st: &mut crate::EditorState, (clips, markers): Clipboard) {
    st.clipboard = clips;
    st.clipboard_markers = markers;
    st.clipboard_transitions.clear();
    st.caption_clipboard.clear();
    st.clipboard_copies += 1;
    st.attribute_choice = None;
}

/// Put a Lift or Extract cut on the clipboard; returns how many clips it holds (0 leaves the
/// clipboard as it was).
fn store_cut(s: &mut Session, cut: Option<Clipboard>) -> usize {
    let Some(cut) = cut else { return 0 };
    let copied = cut.0.len();
    set_clipboard(&mut s.state, cut);
    copied
}

/// Add Edit at `t`, a time on a frame, on the clips `wanted` accepts. A video clip whose own edge
/// is between frames stays whole when the cut would leave less than a frame of it on either side.
/// Audio is cut anyway: its pieces may be shorter than a frame.
fn add_edit(q: &mut filmcraft_project::Sequence, t: Tick, ctx: &mut edit::EditCtx, wanted: impl Fn(TrackId, ClipId) -> bool) -> Vec<ClipId> {
    let rate = q.settings.frame_rate;
    let frame = rate.frame_at(t);
    let (before, after) = (rate.tick_of(frame.saturating_sub(1)), rate.tick_of(frame.saturating_add(1)));
    let clips: Vec<ClipId> = q
        .all_tracks()
        .filter_map(|tr| {
            let i = tr.item_at(t).filter(|i| wanted(tr.id, i.id))?;
            (tr.kind == TrackKind::Audio || (i.start <= before && after <= i.end())).then_some(i.id)
        })
        .collect();
    edit::razor_items(q, &clips, t, ctx)
}

/// What Lift and Extract put on the clipboard, as in Premiere (#3019): the clips of the unlocked
/// `tracks` (the targeted ones) in `range`, cut at its edges and held the way Copy holds them.
/// Extract also cuts sync-locked tracks only to keep them in sync; that material is not copied.
/// Reads the sequence before the edit; None when the range has no clips on those tracks.
fn cut_range(q: &filmcraft_project::Sequence, tracks: &[TrackId], range: TimeRange, ctx: &mut edit::EditCtx, with_markers: bool) -> Option<Clipboard> {
    let mut links = std::collections::HashMap::new();
    let mut clips = Vec::new();
    for (kind, list) in [(TrackKind::Video, &q.video_tracks), (TrackKind::Audio, &q.audio_tracks)] {
        for (ti, t) in list.iter().enumerate().filter(|(_, t)| !t.locked && tracks.contains(&t.id)) {
            let mut t = t.clone();
            edit::split_track_at(&mut t, range.start, ctx, &mut links);
            edit::split_track_at(&mut t, range.end(), ctx, &mut links);
            clips.extend(t.items.into_iter().filter(|i| i.start >= range.start && i.end() <= range.end()).map(|i| (kind, ti, i)));
        }
    }
    let min = clips.iter().map(|c| c.2.start).min()?;
    let max = clips.iter().map(|c| c.2.end()).max()?;
    for c in &mut clips {
        c.2.start -= min;
    }
    let markers = if with_markers {
        q.markers.iter().filter(|m| m.start >= min && m.start < max).map(|m| Marker { start: m.start - min, ..m.clone() }).collect()
    } else {
        Vec::new()
    };
    Some((clips, markers))
}

/// Paste the clipboard at the playhead (`insert` ripples later clips right instead of
/// overwriting). Caption clipboards go to the caption track. Pasted clips get fresh ids, links
/// and groups of their own, are selected, and the playhead moves to their end.
fn paste(s: &mut Session, insert: bool) -> Result<Value> {
    if !s.state.caption_clipboard.is_empty() {
        return crate::captions::paste(s, insert);
    }
    let at = s.playhead();
    let mut clip = s.state.clipboard.clone();
    for (kind, _, item) in &mut clip {
        if *kind == TrackKind::Audio {
            crate::clip_ops::fit_to_tracks(&s.project, item);
        }
    }
    let markers = if s.state.copy_paste_sequence_markers { s.state.clipboard_markers.clone() } else { Vec::new() };
    let transitions = s.state.clipboard_transitions.clone();
    let end = s.edit_sequence(if insert { "Paste Insert" } else { "Paste" }, |q, ctx, st| {
        let mut placements = Vec::new();
        let mut links = std::collections::HashMap::new();
        // pasted clips get groups of their own, as their links: sharing the originals' group
        // would select (and so drag or delete) the originals with them
        let mut groups = std::collections::HashMap::new();
        let mut new_ids = std::collections::HashMap::new();
        for (kind, ti, item) in clip {
            let tracks = q.tracks(kind);
            let Some(t) = tracks.get(ti).or(tracks.last()) else { continue };
            let mut it = item.clone();
            it.id = ClipId(ctx.alloc());
            new_ids.insert(item.id, it.id);
            it.start += at;
            if let Some(l) = it.link {
                it.link = Some(*links.entry(l).or_insert_with(|| ctx.alloc()));
            }
            if let Some(g) = it.group {
                it.group = Some(*groups.entry(g).or_insert_with(|| ctx.alloc()));
            }
            placements.push((t.id, it));
        }
        let end = placements.iter().map(|p| p.1.end()).max().unwrap_or(at);
        let ids = if insert { edit::insert(q, placements, ctx)? } else { edit::overwrite(q, placements, ctx)? };
        // the copied transitions go onto the pasted clips, on the track those clips landed on
        for (_, _, x) in &transitions {
            let from = x.from.and_then(|c| new_ids.get(&c).copied());
            let to = x.to.and_then(|c| new_ids.get(&c).copied());
            let tracks: Vec<TrackId> = [from, to].into_iter().flatten().filter_map(|c| q.find_item(c).map(|(t, _)| t)).collect();
            let Some(&track) = tracks.first() else { continue };
            if tracks.len() != [x.from, x.to].into_iter().flatten().count() || tracks.iter().any(|t| *t != track) {
                continue;
            }
            let Some(t) = q.track_mut(track) else { continue };
            t.transitions.push(Transition { id: TransitionId(ctx.alloc()), start: x.start + at, from, to, ..x.clone() });
            t.sort();
        }
        if insert && st.ripple_sequence_markers {
            crate::sequence_tools::ripple_markers(&mut q.markers, at, end - at);
        }
        for m in &markers {
            q.markers.push(Marker { id: MarkerId(ctx.alloc()), start: m.start + at, ..m.clone() });
        }
        q.markers.sort_by_key(|m| m.start);
        st.selection = ids;
        Ok(end)
    })?;
    s.set_playhead(end);
    Ok(Value::Null)
}

/// Select `item` in the Project panel and ask the UI to show it there.
fn reveal_in_project(s: &mut Session, item: ItemId) -> Result<Value> {
    s.project.item(item).ok_or_else(|| EngineError::Other("that clip's source is not in the project".into()))?;
    s.state.project_selection = vec![item];
    s.events.push(crate::Event::RevealInProject(item));
    Ok(json!({"item": item.0}))
}

/// The name Nest… offers: the first unused "Nested Sequence NN".
pub fn next_nested_name(s: &Session) -> String {
    (1..=s.project.items.len().saturating_add(1))
        .map(|k| format!("Nested Sequence {k:02}"))
        .find(|n| !s.project.items.values().any(|i| &i.name == n))
        .unwrap_or_else(|| "Nested Sequence".to_string())
}

fn nest(s: &mut Session, p: &Value) -> Result<Value> {
    let seq_id = s.state.active_sequence.ok_or(EngineError::NoSequence)?;
    let sel = with_links(s, &s.state.selection.clone());
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?.clone();
    let name = str_p(p, "name").filter(|n| !n.trim().is_empty()).map(str::to_string).unwrap_or_else(|| next_nested_name(s));
    let mut items: Vec<(TrackKind, usize, filmcraft_project::TrackItem)> = Vec::new();
    // transitions go into the nest with their clips: those whose clips are all nested
    let mut transitions: Vec<(TrackKind, usize, filmcraft_project::Transition)> = Vec::new();
    for (k, ts) in [(TrackKind::Video, &q.video_tracks), (TrackKind::Audio, &q.audio_tracks)] {
        // clips on a locked track stay where they are (they cannot be removed from it)
        for (ti, t) in ts.iter().enumerate().filter(|(_, t)| !t.locked) {
            for i in t.items.iter().filter(|i| sel.contains(&i.id)) {
                items.push((k, ti, i.clone()));
            }
            let nested = |c: Option<ClipId>| c.is_none_or(|c| sel.contains(&c));
            for trn in t.transitions.iter().filter(|x| (x.from.is_some() || x.to.is_some()) && nested(x.from) && nested(x.to)) {
                transitions.push((k, ti, trn.clone()));
            }
        }
    }
    if items.is_empty() {
        return Err(EngineError::Other("nothing selected".into()));
    }
    let start = items.iter().map(|i| i.2.start).min().unwrap_or_default();
    let end = items.iter().map(|i| i.2.end()).max().unwrap_or_default();
    let span = TimeRange::new(start, end - start);
    let tracks_of = |kind: TrackKind| -> Vec<usize> {
        let mut v: Vec<usize> = items.iter().filter(|i| i.0 == kind).map(|i| i.1).collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let (video_tracks, audio_tracks) = (tracks_of(TrackKind::Video), tracks_of(TrackKind::Audio));
    // Premiere (26.5.2): the nest is a linked picture + sound pair only when the selected sound is
    // on one track and that track is free for the nest's whole length. With sound on several
    // tracks, or another clip in the way on its track, the nest is picture only: the selected sound
    // stays where it is in this sequence, and a copy of it goes into the nest.
    let sound_blocked = |ai: usize| q.audio_tracks.get(ai).is_none_or(|t| t.items.iter().any(|i| !sel.contains(&i.id) && i.range().overlaps(&span)));
    let video_only = !video_tracks.is_empty() && (audio_tracks.len() > 1 || audio_tracks.first().is_some_and(|ai| sound_blocked(*ai)));
    let (lowest_v, lowest_a) = (video_tracks.first().copied(), audio_tracks.first().copied().filter(|_| !video_only));
    // In the nest, picture tracks keep their positions (V1 up to the highest one used). Sound
    // tracks do not: A1 is always there, and the other tracks used follow it in order
    // (A1 + A3 become A1, A2; A3 alone becomes an empty A1 and A2).
    let nv = video_tracks.last().map_or(1, |i| i + 1);
    let audio_at: std::collections::HashMap<usize, usize> =
        audio_tracks.iter().filter(|i| **i != 0).enumerate().map(|(n, i)| (*i, n + 1)).chain(std::iter::once((0, 0))).collect();
    let na = audio_at.values().max().map_or(1, |i| i + 1);
    let nested_track = |k: TrackKind, ti: usize| if k == TrackKind::Audio { audio_at.get(&ti).copied().unwrap_or(ti) } else { ti };
    // what leaves this sequence: everything nested, less the sound that stays behind
    let removed: Vec<ClipId> = items.iter().filter(|i| !(video_only && i.0 == TrackKind::Audio)).map(|i| i.2.id).collect();
    let stays = |k: TrackKind| video_only && k == TrackKind::Audio;
    let r = s.edit("Nest", |pr, st| {
        let nid = pr.new_sequence(&name, q.settings.clone(), nv, na, None);
        // copies of clips and transitions that also stay behind need ids of their own
        let fresh_clips: std::collections::HashMap<ClipId, ClipId> = items.iter().filter(|i| stays(i.0)).map(|i| (i.2.id, ClipId(pr.alloc_id()))).collect();
        let fresh_transitions: Vec<Option<u64>> = transitions.iter().map(|t| stays(t.0).then(|| pr.alloc_id())).collect();
        let copy = |c: ClipId| fresh_clips.get(&c).copied().unwrap_or(c);
        {
            let nq = pr.sequence_mut(nid).ok_or(EngineError::NoSequence)?;
            // tracks take the name and channel layout of the track their clips came from
            for (tr, src) in nq.video_tracks.iter_mut().zip(&q.video_tracks) {
                tr.name = src.name.clone();
            }
            for (from, to) in &audio_at {
                if let (Some(tr), Some(src)) = (nq.audio_tracks.get_mut(*to), q.audio_tracks.get(*from)) {
                    tr.channels = src.channels;
                    if from == to {
                        tr.name = src.name.clone();
                    }
                }
            }
            for (k, ti, it) in &items {
                let mut it = it.clone();
                it.id = copy(it.id);
                it.start -= start;
                nq.tracks_mut(*k).get_mut(nested_track(*k, *ti)).ok_or(EngineError::NoSequence)?.items.push(it);
            }
            for ((k, ti, trn), fresh) in transitions.iter().zip(&fresh_transitions) {
                let mut trn = trn.clone();
                if let Some(id) = fresh {
                    trn.id = filmcraft_project::TransitionId(*id);
                }
                (trn.from, trn.to) = (trn.from.map(copy), trn.to.map(copy));
                trn.start -= start;
                nq.tracks_mut(*k).get_mut(nested_track(*k, *ti)).ok_or(EngineError::NoSequence)?.transitions.push(trn);
            }
            for t in nq.all_tracks_mut() {
                t.sort();
            }
            nq.check().map_err(EngineError::Other)?;
        }
        let rate = q.settings.frame_rate;
        // the nest shows its sequence from the beginning, for the length of what was nested
        let whole = TimeRange::new(Tick::ZERO, span.duration);
        let mut v =
            pr.make_track_item(nid, TrackKind::Video, start, whole, rate).ok_or_else(|| EngineError::Other("cannot place the nested sequence".into()))?;
        for e in &mut v.effects {
            resolve_auto_points(e, (q.settings.width, q.settings.height), (q.settings.width, q.settings.height));
        }
        let a = pr.make_track_item(nid, TrackKind::Audio, start, whole, rate).ok_or_else(|| EngineError::Other("cannot place the nested sequence".into()))?;
        let (link, new_video, new_audio) = (pr.alloc_id(), pr.alloc_id(), pr.alloc_id());
        let seq = pr.sequence_mut(seq_id).ok_or(EngineError::NoSequence)?;
        edit::delete_items(seq, &removed);
        // sound left behind has lost its picture: it is no longer linked
        if video_only {
            let links: Vec<u64> = items.iter().filter(|i| i.0 == TrackKind::Video).filter_map(|i| i.2.link).collect();
            for it in seq.audio_tracks.iter_mut().flat_map(|t| t.items.iter_mut()) {
                if it.link.is_some_and(|l| links.contains(&l)) {
                    it.link = None;
                }
            }
        }
        // Where the nest goes, as Premiere Pro 26.5.2 places it (about 35 nests observed). With L
        // the lowest video track of the selection and `a` the number of the highest audio track
        // holding selected sound, the picture takes the lowest track T from L up such that
        //   1. T is free of other clips for the nest's whole length, and
        //   2. so is every video track numbered from T up to a - 1 that the selection had clips on.
        // If no track will do, a new one is added on top. So the nest never lands on another clip,
        // and it can be pushed above an unselected clip that shares a track with the selection
        // when the sound sits on a higher-numbered track. The sound of a linked nest is on the one
        // track its clips came from, which is free (a selection of sound alone moves up to the
        // first free track).
        let highest_sound = audio_tracks.last().map_or(0, |i| i + 1);
        let mut ids = Vec::new();
        for (kind, lowest, mut clip, new_track) in [(TrackKind::Video, lowest_v, v, new_video), (TrackKind::Audio, lowest_a, a, new_audio)] {
            let Some(lowest) = lowest else { continue };
            let tracks = seq.tracks_mut(kind);
            let clear = |i: usize| tracks.get(i).is_some_and(|t| !t.locked && edit::track_range_empty(t, span));
            let selection_clear = |t: usize| kind != TrackKind::Video || video_tracks.iter().filter(|i| **i >= t && **i + 1 < highest_sound).all(|i| clear(*i));
            let free = (lowest..tracks.len()).find(|t| clear(*t) && selection_clear(*t));
            let at = match free {
                Some(i) => i,
                None => {
                    let (word, n) = (if kind == TrackKind::Video { "Video" } else { "Audio" }, tracks.len() + 1);
                    tracks.push(filmcraft_project::Track::new(TrackId(new_track), kind, format!("{word} {n}")));
                    tracks.len() - 1
                }
            };
            clip.link = (lowest_v.is_some() && lowest_a.is_some()).then_some(link);
            ids.push(clip.id);
            let t = tracks.get_mut(at).ok_or(EngineError::NoSequence)?;
            t.items.push(clip);
            t.sort();
        }
        seq.check().map_err(EngineError::Other)?;
        // like Premiere: nothing stays selected in the timeline; the new sequence is selected in the Project panel
        st.selection.clear();
        st.project_selection = vec![nid];
        Ok((nid, ids))
    });
    r.map(|(n, ids)| json!({"sequence": n.0, "clips": ids.iter().map(|c| c.0).collect::<Vec<_>>()}))
}

/// `effects.list`: every effect definition with its Effects-panel folder (optionally filtered by
/// kind or folder prefix); `detail` adds each parameter's label, type, default and choices.
fn list_effects(p: &Value) -> Value {
    let kind = str_p(p, "kind");
    let folder = str_p(p, "folder");
    let detail = p.get("detail").and_then(Value::as_bool).unwrap_or(false);
    let out = filmcraft_project::effect_defs()
        .iter()
        .filter(|d| kind.is_none_or(|k| format!("{:?}", d.kind).eq_ignore_ascii_case(k)))
        .filter(|d| folder.is_none_or(|f| d.category.join("/").starts_with(f)))
        .map(|d| {
            let mut v = json!({
                "id": d.id,
                "name": d.name,
                "kind": format!("{:?}", d.kind),
                "category": d.category,
                "folder": d.category.get(1),
                "path": d.category.join("/"),
                "params": d.params.iter().map(|p| p.id).collect::<Vec<_>>(),
                "badges": {"accelerated": d.accelerated, "float32": d.float32, "yuv": d.yuv},
            });
            if detail {
                v["paramInfo"] = Value::Array(d.params.iter().map(param_info).collect());
            }
            v
        })
        .collect();
    Value::Array(out)
}

fn param_info(p: &filmcraft_project::ParamDef) -> Value {
    use filmcraft_project::ParamKind as K;
    let mut j = json!({"id": p.id, "label": p.label, "animatable": p.animatable, "default": serde_json::to_value(&p.default).unwrap_or_default()});
    let ty = match &p.kind {
        K::Choice(opts) => {
            j["options"] = json!(opts);
            "choice"
        }
        K::Float { min, max, unit, .. } => {
            j["min"] = json!(min);
            j["max"] = json!(max);
            j["unit"] = json!(unit);
            "float"
        }
        K::Point => "point",
        K::Color => "color",
        K::Bool => "bool",
        K::Angle => "angle",
        K::Text => "text",
        K::Curve { .. } => "curve",
        K::Wheel => "wheel",
        K::Path => "path",
    };
    j["type"] = json!(ty);
    j
}

/// Set transition parameters from a JSON object (`{"direction": 1}` or `{"direction": "From East"}`,
/// colours as `"#rrggbb"` or `[r,g,b]`, points as `[x,y]`). Floats are clamped to their range.
fn set_transition_params(e: &mut filmcraft_project::EffectInstance, params: &Value, cmd: &str) -> Result<()> {
    use filmcraft_project::{ParamKind as K, ParamValue as V};
    let Some(obj) = params.as_object() else { return Err(bad(cmd, "`params` must be an object")) };
    let def = e.def().ok_or_else(|| bad(cmd, "unknown transition"))?;
    for (k, v) in obj {
        let pd = def.param(k).ok_or_else(|| bad(cmd, format!("`{}` has no param `{k}`", def.name)))?;
        let val = match (&pd.kind, v) {
            (K::Float { .. }, Value::Number(n)) if k == "tile_count" && e.effect == "mosaic_transition" => {
                V::Float(n.as_f64().ok_or_else(|| bad(cmd, "invalid tile count"))?.round())
            }
            (K::Choice(opts), Value::String(sv)) => {
                V::Choice(opts.iter().position(|o| o.eq_ignore_ascii_case(sv)).ok_or_else(|| bad(cmd, format!("`{k}` must be one of {opts:?}")))? as u32)
            }
            _ => json_to_param(&pd.default, v).ok_or_else(|| bad(cmd, format!("`{k}`: value has the wrong type")))?,
        };
        let val = match (&pd.kind, val) {
            (K::Choice(opts), V::Choice(c)) if c as usize >= opts.len() => return Err(bad(cmd, format!("`{k}` must be < {}", opts.len()))),
            // Counts are discrete. Other zero-decimal controls can still have meaningful fractions.
            (K::Float { min, max, .. }, V::Float(f))
                if k == "seed" || matches!((e.effect.as_str(), k.as_str()), ("flicker", "hold_frames") | ("roll_3d", "rolls")) =>
            {
                V::Float(f.round().clamp(*min, *max))
            }
            (K::Float { min, max, .. }, V::Float(f)) => V::Float(f.clamp(*min, *max)),
            (_, v) => v,
        };
        match e.param_mut(k) {
            Some(prm) => prm.value = val,
            None => {
                e.params.insert(k.clone(), filmcraft_project::Param::new(val));
            }
        }
    }
    Ok(())
}

/// A JSON list of transition ids (or one id).
fn transition_ids_p(v: &Value) -> Option<Vec<TransitionId>> {
    match v {
        Value::Array(a) => a.iter().map(|x| x.as_u64().map(TransitionId)).collect(),
        x => x.as_u64().map(|i| vec![TransitionId(i)]),
    }
}

/// `effects.select`: the effect selected in Effect Controls (`effect`: index, or the id of the
/// clip's first effect of that kind). It replaces the mask selection.
fn select_effect(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "effects.select";
    if bool_p(p, "none") == Some(true) {
        s.state.selected_effect = None;
        return Ok(Value::Null);
    }
    let clip = clip_p(p, "clip").ok_or_else(|| bad(CMD, "need `clip` (or `none`)"))?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let (_, it) = q.find_item(clip).ok_or_else(|| bad(CMD, "no such clip"))?;
    let effect = match p.get("effect") {
        Some(Value::Number(n)) => n.as_u64().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < it.effects.len()),
        Some(Value::String(id)) => it.effects.iter().position(|e| &e.effect == id),
        _ => None,
    }
    .ok_or_else(|| bad(CMD, "no such effect on clip"))?;
    s.state.selected_effect = crate::EffectSel::of(clip, &it.effects, effect);
    s.state.selected_mask = None;
    Ok(Value::Null)
}

/// `timeline.select {"transitions": […]}`: select transitions (clicking one in the Timeline). It
/// replaces the clip, edit point and caption selections, as a clip selection replaces it.
fn select_transitions(s: &mut Session, ids: &Value, add: bool, toggle: bool) -> Result<Value> {
    const CMD: &str = "timeline.select";
    let ids = transition_ids_p(ids).ok_or_else(|| bad(CMD, "`transitions` is a list of transition ids"))?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    if let Some(missing) = ids.iter().find(|id| !q.all_tracks().any(|t| t.transitions.iter().any(|x| x.id == **id))) {
        return Err(bad(CMD, format!("no transition {}", missing.0)));
    }
    if toggle {
        for id in ids {
            match s.state.transition_selection.iter().position(|x| *x == id) {
                Some(i) => {
                    s.state.transition_selection.remove(i);
                }
                None => s.state.transition_selection.push(id),
            }
        }
    } else if add {
        for id in ids {
            if !s.state.transition_selection.contains(&id) {
                s.state.transition_selection.push(id);
            }
        }
    } else {
        s.state.transition_selection = ids;
    }
    s.state.selection.clear();
    s.state.caption_selection.clear();
    s.state.gap_selection = None;
    s.state.edit_points.clear();
    s.state.trim_shift = Default::default();
    Ok(json!({"selection": [], "transitionSelection": s.state.transition_selection.iter().map(|t| t.0).collect::<Vec<_>>()}))
}

/// Remove transitions in one undo step and drop them from the selection.
fn remove_transitions(s: &mut Session, ids: &[TransitionId], label: &str) -> Result<Value> {
    let ids = ids.to_vec();
    let n = s.edit_sequence(label, |q, _, st| {
        let n = edit::transitions::remove(q, &ids)?;
        st.transition_selection.retain(|x| !ids.contains(x));
        Ok(n)
    })?;
    Ok(json!({"removed": n}))
}

/// `timeline.selectGap`: select the gap on `track` at `time` (clicking empty space between
/// clips, #648, #668). It replaces the clip, transition, caption and edit point selections, as
/// in Premiere Pro. Empty time after a track's last clip is not a gap.
fn select_gap(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "timeline.selectGap";
    let track = track_p(s, p, "track", CMD)?.ok_or_else(|| bad(CMD, "need `track`"))?;
    let t = time_p(s, p, "").ok_or_else(|| bad(CMD, "need `time`, `frame` or `seconds`"))?;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let tr = q.track(track).ok_or_else(|| bad(CMD, format!("no track {}", track.0)))?;
    if tr.locked {
        return Err(EngineError::Edit(edit::EditError::Locked));
    }
    let range = edit::through::track_gaps(tr).into_iter().find(|g| g.contains(t)).ok_or_else(|| bad(CMD, "there is no gap there"))?;
    s.state.gap_selection = Some(crate::GapSelection { track, range });
    s.state.selection.clear();
    s.state.caption_selection.clear();
    s.state.transition_selection.clear();
    s.state.edit_points.clear();
    s.state.trim_shift = Default::default();
    Ok(json!({"track": track.0, "start": range.start.0, "end": range.end().0}))
}

/// Close the selected gap (Delete, Backspace or Ripple Delete on a gap).
fn ripple_delete_gap(s: &mut Session, g: crate::GapSelection) -> Result<Value> {
    let still = s.active_sequence().and_then(|q| q.track(g.track)).is_some_and(|tr| edit::through::track_gaps(tr).contains(&g.range));
    if !still {
        s.state.gap_selection = None;
        return Err(EngineError::Other("the selected gap is no longer there".into()));
    }
    close_gap(s, g.track, g.range.start)?;
    s.state.gap_selection = None;
    Ok(json!({"closed": g.range.duration.0}))
}

/// `sequence.closeGap` with no gap selected: every span where no track has anything, between In
/// and Out (the whole sequence without them), closes in one undo step (#1986).
fn close_sequence_gaps(s: &mut Session) -> Result<Value> {
    let within = in_out_range(s)?;
    let gaps = s.active_sequence().map(|q| crate::sequence_extras::sequence_gaps(q, Some(within))).unwrap_or_default();
    let Some(first) = gaps.first().copied() else {
        return Err(bad("sequence.closeGap", "no gaps to close"));
    };
    s.edit_sequence("Close Gap", |q, _, st| {
        // a locked track would stay put while everything else moved past it
        if q.all_tracks().any(|t| t.locked && t.items.iter().any(|i| i.start >= first.end())) {
            return Err(edit::EditError::Locked.into());
        }
        for g in gaps.iter().rev() {
            crate::sequence_extras::close_sequence_gap(q, *g, st.ripple_sequence_markers);
        }
        Ok(())
    })?;
    let closed = gaps.iter().fold(Tick::ZERO, |sum, g| sum + g.duration);
    Ok(json!({"gaps": gaps.len(), "closed": closed.0}))
}

/// `sequence.closeGap`: ripple the gap on `track` at `t` closed (one undo step, "Ripple Delete").
fn close_gap(s: &mut Session, tr: TrackId, t: Tick) -> Result<()> {
    s.edit_sequence("Ripple Delete", |q, _, st| {
        let before: Vec<(ClipId, Tick)> = q.track(tr).map(|x| x.items.iter().map(|i| (i.id, i.start)).collect()).unwrap_or_default();
        edit::close_gap(q, tr, t)?;
        if st.ripple_sequence_markers {
            // the gap ended where the first clip that moved started
            let moved = before
                .iter()
                .filter_map(|(id, old)| q.find_item(*id).filter(|(_, i)| i.start != *old).map(|(_, i)| (*old, *old - i.start)))
                .min_by_key(|m| m.0);
            if let Some((end, len)) = moved {
                crate::sequence_tools::ripple_markers(&mut q.markers, end, -len);
            }
        }
        Ok(())
    })
}

/// `sequence.setTransition`: edit an applied transition (Effect Controls, the Timeline): its
/// settings, Reverse, and where it sits. `effect` replaces the effect with fresh defaults on
/// the existing span. `duration` / `frames` resize it the way its alignment
/// says (Center at Cut and Custom Start: both ends; Start at Cut: the end; End at Cut: the
/// beginning), `align` re-aligns it on its cut, `start` moves it (dragging it over the cut; with
/// `duration`, dragging one edge). One undo step; with `merge`, a drag's steps share one.
fn set_transition(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "sequence.setTransition";
    let id = p.get("transition").and_then(Value::as_u64).ok_or_else(|| bad(CMD, "need `transition`"))?;
    let tid = TransitionId(id);
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    let rate = q.settings.frame_rate.sane();
    let frame = rate.frame_duration();
    let found = q.all_tracks().find_map(|tr| tr.transitions.iter().find(|x| x.id == tid).map(|x| (tr, x)));
    let (track, cur) = found.ok_or_else(|| bad(CMD, format!("no transition {id}")))?;
    let mut cur = cur.clone();
    if let Some(name) = str_p(p, "effect") {
        if track.locked {
            return Err(edit::EditError::Locked.into());
        }
        let kind = match track.kind {
            TrackKind::Video => filmcraft_project::EffectKind::VideoTransition,
            TrackKind::Audio => filmcraft_project::EffectKind::AudioTransition,
        };
        let def = filmcraft_project::vtransition::find_transition(name, kind).ok_or_else(|| bad(CMD, format!("unknown transition `{name}` for this track")))?;
        cur.effect = def.instance();
        cur.reverse = false;
    }
    let (lo, cut, hi) = edit::transitions::bounds(track, &cur).ok_or_else(|| bad(CMD, "the transition's clips are gone"))?;
    // times outside the clips it joins are refused before any frame arithmetic (hostile input)
    let room = Tick(hi.0.saturating_sub(lo.0));
    let duration = match (p.get("frames").and_then(Value::as_i64), p.get("duration").and_then(Value::as_i64)) {
        (Some(_), Some(_)) => return Err(bad(CMD, "give `duration` or `frames`, not both")),
        (Some(f), None) if (1..=10_000_000).contains(&f) && rate.tick_of(f) <= room => Some(rate.tick_of(f)),
        (None, Some(d)) if d > 0 && d <= room.0 => Some(rate.snap_nearest(Tick(d)).max(frame)),
        (Some(_), None) | (None, Some(_)) => return Err(bad(CMD, "a transition lasts at least one frame and can't extend past the clips it joins")),
        (None, None) => None,
    };
    let align = match str_p(p, "align") {
        Some(a) => Some(edit::transitions::Alignment::parse(a).ok_or_else(|| bad(CMD, format!("`align` is center, start or end, not `{a}`")))?),
        None => None,
    };
    let start = match p.get("start").and_then(Value::as_i64) {
        Some(t) if (lo.0..=hi.0).contains(&t) => Some(rate.snap_nearest(Tick(t))),
        Some(_) => return Err(bad(CMD, "a transition can't extend past the clips it joins")),
        None => None,
    };
    if start.is_some() && align.is_some() {
        return Err(bad(CMD, "give `start` or `align`, not both"));
    }
    let span = if duration.is_some() || align.is_some() || start.is_some() {
        let d = duration.unwrap_or(cur.duration);
        let st = match start {
            Some(st) => st,
            None => {
                let al = align.unwrap_or_else(|| edit::transitions::alignment(&cur, cut, frame));
                edit::transitions::start_for(q, tid, d, al, frame, |t| rate.snap(t)).ok_or_else(|| bad(CMD, format!("no transition {id}")))?
            }
        };
        Some((st, d))
    } else {
        None
    };
    if p.get("reset").and_then(Value::as_bool).unwrap_or(false)
        && let Some(def) = cur.effect.def()
    {
        cur.effect = def.instance();
    }
    if let Some(params) = p.get("params") {
        set_transition_params(&mut cur.effect, params, CMD)?;
    }
    if let Some(r) = p.get("reverse").and_then(Value::as_bool) {
        cur.reverse = r;
    }
    let name = cur.effect.def().map_or("Transition", |d| d.name).to_string();
    if bool_p(p, "begin").unwrap_or(false) {
        s.history.merge_key = None;
    }
    let merge = merge_key_p(p, || format!("setTransition:{id}"));
    let after = s.edit_sequence_as(&format!("Edit {name}"), merge.as_deref(), |q, _, _| {
        if let Some((st, d)) = span {
            edit::transitions::set_span(q, tid, st, d, frame, frame)?;
        }
        let mut after = None;
        for tr in q.video_tracks.iter_mut().chain(q.audio_tracks.iter_mut()) {
            if let Some(x) = tr.transitions.iter_mut().find(|x| x.id == tid) {
                x.effect = cur.effect.clone();
                x.reverse = cur.reverse;
                after = Some((x.start, x.duration));
            }
        }
        Ok(after)
    })?;
    let (st, d) = after.unwrap_or((cur.start, cur.duration));
    let al = s
        .active_sequence()
        .and_then(|q| {
            q.all_tracks().find_map(|tr| tr.transitions.iter().find(|x| x.id == tid).and_then(|x| edit::transitions::bounds(tr, x).map(|b| (x.clone(), b.1))))
        })
        .map(|(x, cut)| edit::transitions::alignment(&x, cut, frame).id());
    Ok(json!({"transition": id, "effect": cur.effect.effect, "reverse": cur.reverse, "start": st.0, "duration": d.0, "align": al}))
}

fn apply_transition(s: &mut Session, p: &Value, kind: TrackKind) -> Result<Value> {
    if p.get("clip").is_none()
        && let Some(r) = crate::sequence_extras::apply_to_selection(s, p, kind)?
    {
        return Ok(r);
    }
    let (track, tr) = preview_transition(s, p, kind)?;
    let label = format!("Apply {}", tr.effect.def().map_or("Transition", |d| d.name));
    let id = s.edit_sequence(&label, |q, ctx, _| Ok(edit::add_transition(q, track, tr, ctx)?))?;
    Ok(json!({"transition": id.0}))
}

/// Plan an applied transition without editing the project or allocating an id.
/// Uses the same `effect`, `clip`, `edge`, `align`, `frames` and settings as transition
/// application, so a drag preview shows the exact range that release will commit.
pub fn preview_transition(s: &Session, p: &Value, kind: TrackKind) -> Result<(TrackId, Transition)> {
    let eff_id = str_p(p, "effect")
        .map(str::to_string)
        .unwrap_or_else(|| if kind == TrackKind::Video { s.state.default_video_transition.clone() } else { s.state.default_audio_transition.clone() });
    let ekind = if kind == TrackKind::Video { filmcraft_project::EffectKind::VideoTransition } else { filmcraft_project::EffectKind::AudioTransition };
    let def = filmcraft_project::vtransition::find_transition(&eff_id, ekind).ok_or_else(|| bad("transition", format!("unknown transition `{eff_id}`")))?;
    let mut instance = def.instance();
    if let Some(params) = p.get("params") {
        set_transition_params(&mut instance, params, "transition")?;
    }
    let reverse = p.get("reverse").and_then(Value::as_bool).unwrap_or(false);
    let rate = s.sequence_rate();
    // Settings ▸ Timeline ▸ Video / Audio Transition Default Duration
    let dur = match p.get("frames").and_then(Value::as_i64) {
        Some(frames) => rate.tick_of(frames),
        None if kind == TrackKind::Video => s.prefs.timeline.video_transition_duration(rate),
        None => s.prefs.timeline.audio_transition_duration(rate),
    };
    let t = s.playhead();
    let clip = clip_p(p, "clip");
    let edge = str_p(p, "edge").map(str::to_string);
    let targeted = s.targeting().targeted;
    let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
    // Find (track, from, to, cut) at the playhead (nearest edit on targeted tracks) or at a clip edge.
    let mut found = None;
    for tr in q.tracks(kind).iter().filter(|tr| clip.is_some() || targeted.contains(&tr.id)) {
        let items = &tr.items;
        for (i, it) in items.iter().enumerate() {
            if let Some(c) = clip
                && it.id != c
            {
                continue;
            }
            let prev = i.checked_sub(1).map(|j| &items[j]).filter(|pv| pv.end() == it.start);
            let next = items.get(i + 1).filter(|nx| nx.start == it.end());
            let use_in = match edge.as_deref() {
                Some("in") => true,
                Some("out") => false,
                _ => (t - it.start).abs() <= (t - it.end()).abs(),
            };
            if clip.is_none() && !(it.start == t || it.end() == t || (it.start - t).abs() < rate.tick_of(3) || (it.end() - t).abs() < rate.tick_of(3)) {
                continue;
            }
            found = Some(if use_in { (tr.id, prev.map(|x| x.id), Some(it.id), it.start) } else { (tr.id, Some(it.id), next.map(|x| x.id), it.end()) });
            break;
        }
        if found.is_some() {
            break;
        }
    }
    let (track, from, to, cut) = found.ok_or_else(|| EngineError::Other("no edit point at the playhead on targeted tracks".into()))?;
    if q.track(track).is_some_and(|tr| tr.locked) {
        return Err(edit::EditError::Locked.into());
    }
    // A transition has to fit the clips around its cut: `edit::transitions::set_span` keeps that
    // invariant when one is resized, but nothing limited the duration when a transition was
    // created, so a default longer than a short clip can hold went in unchecked (#3455). Clamp
    // the planned duration to the same limit: a centered crossfade spends half on each side of
    // the cut, a fade to/from nothing spends it all on its one side.
    let (lo, hi) = {
        let track_ref = q.track(track).ok_or_else(|| EngineError::Other("no track at the edit point".into()))?;
        let f = from.and_then(|c| track_ref.item(c));
        let n = to.and_then(|c| track_ref.item(c));
        match (f, n) {
            (Some(f), Some(n)) => (f.start, n.end()),
            (None, Some(n)) => (n.start, n.end()),
            (Some(f), None) => (f.start, f.end()),
            (None, None) => return Err(EngineError::Other("the edit point has no clip to transition on".into())),
        }
    };
    let room = if from.is_some() && to.is_some() {
        (cut - lo).min(hi - cut).mul_ratio(2, 1)
    } else if to.is_some() {
        hi - cut
    } else {
        cut - lo
    };
    let dur = dur.min(room);
    if dur < rate.tick_of(1) {
        return Err(bad("transition", "no room for a transition at this cut: the clip(s) around it are shorter than a frame"));
    }
    // Where the transition sits on the cut: Center at Cut (default), Start at Cut (its start on
    // the cut) or End at Cut (its end on the cut). A one-sided fade keeps its clip edge.
    let align = match str_p(p, "align") {
        Some(a) => edit::transitions::Alignment::parse(a).ok_or_else(|| bad("transition", format!("`align` is center, start or end, not `{a}`")))?,
        None => edit::transitions::Alignment::Center,
    };
    let (start, align) = if from.is_some() && to.is_some() {
        match align {
            edit::transitions::Alignment::Start => (cut, TransitionAlign::StartAtCut),
            edit::transitions::Alignment::End => (cut - dur, TransitionAlign::EndAtCut),
            _ => (cut - dur.mul_ratio(1, 2), TransitionAlign::CenterAtCut),
        }
    } else if to.is_some() {
        (cut, TransitionAlign::StartAtCut)
    } else {
        (cut - dur, TransitionAlign::EndAtCut)
    };
    let tr = Transition { id: TransitionId(0), effect: instance, start: rate.snap(start), duration: dur, from, to, align, reverse };
    Ok((track, tr))
}

/// JSON description of the project (bins, items) for agents.
pub fn inspect_project(s: &Session) -> Value {
    let p = &s.project;
    fn bin(b: &filmcraft_project::Bin, p: &filmcraft_project::Project) -> Value {
        json!({
            "id": b.id.0,
            "name": b.name,
            "children": b.children.iter().map(|c| match c {
                filmcraft_project::BinEntry::Item(i) => {
                    let it = p.item(*i);
                    json!({"item": i.0, "name": it.map(|x| x.name.clone()), "type": it.map(|x| x.type_label()), "duration": it.map(|x| x.duration().0), "label": it.map(|x| x.label.name()), "customLabelColor": it.and_then(|x| x.custom_label_color)})
                }
                filmcraft_project::BinEntry::Bin(b) => bin(b, p),
            }).collect::<Vec<_>>()
        })
    }
    json!({
        "name": p.name,
        "path": s.path,
        "dirty": s.is_dirty(),
        "revision": s.revision,
        "root": bin(&p.root, p),
        "activeSequence": s.state.active_sequence.map(|i| i.0),
        "sourceItem": s.state.source_item.map(|i| i.0),
    })
}

/// The `from`/`to` span a `sequence.inspect` call is limited to (ticks or time objects; an open end
/// reaches the start of the sequence or the end of time), or `None` for the whole sequence.
fn inspect_window(p: &Value, q: &filmcraft_project::Sequence) -> Result<Option<(Tick, Tick)>> {
    let (rate, df) = (q.settings.frame_rate, q.settings.drop_frame);
    let from = tick_or_time_p(p, "from", rate, df, "sequence.inspect")?;
    let to = tick_or_time_p(p, "to", rate, df, "sequence.inspect")?;
    if from.is_none() && to.is_none() {
        return Ok(None);
    }
    let (from, to) = (from.unwrap_or(Tick::ZERO), to.unwrap_or(Tick(i64::MAX)));
    if from >= to {
        return Err(bad("sequence.inspect", "`from` must be before `to`"));
    }
    Ok(Some((from, to)))
}

/// Whether `start`..`start + duration` touches the window; a zero-length span (a point marker) counts at its start.
fn in_window(window: Option<(Tick, Tick)>, start: Tick, duration: Tick) -> bool {
    window.is_none_or(|(from, to)| start < to && start.0.saturating_add(duration.0.max(1)) > from.0)
}

/// The sequence as JSON; with a `window`, only the clips, transitions and markers that touch it.
pub fn inspect_sequence(s: &Session, id: ItemId, q: &filmcraft_project::Sequence, window: Option<(Tick, Tick)>) -> Value {
    let rate = q.settings.frame_rate;
    let tr = |t: &filmcraft_project::Track| {
        json!({
            "id": t.id.0, "name": t.name, "locked": t.locked, "syncLock": t.sync_lock, "enabled": t.enabled, "muted": t.muted, "solo": t.solo,
            "label": t.label.map(|l| l.name()),
            "items": t.items.iter().filter(|i| in_window(window, i.start, i.duration)).map(|i| json!({
                "clip": i.id.0, "item": i.item.0, "name": i.name, "start": i.start.0, "duration": i.duration.0,
                "startFrame": rate.frame_at(i.start), "durationFrames": rate.frame_at(i.duration), "sourceIn": i.source_in.0, "speed": i.speed, "reverse": i.reverse, "maintainPitch": i.maintain_pitch,
                "end": i.end().0, "endFrame": rate.frame_at(i.end()), "sourceOut": i.source_out().0, "gainDb": i.gain_db,
                "enabled": i.enabled, "link": i.link, "label": i.label.name(), "customLabelColor": i.custom_label_color,
                "effects": i.effects.iter().map(|e| json!({"effect": e.effect, "enabled": e.enabled, "masks": e.masks.len(), "params": e.params.iter().map(|(k, p)| (k.clone(), json!({"value": format!("{:?}", p.value), "keyframes": p.keyframes.len()}))).collect::<serde_json::Map<_, _>>()})).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "transitions": t.transitions.iter().filter(|x| in_window(window, x.start, x.duration)).map(|x| json!({"id": x.id.0, "effect": x.effect.effect, "start": x.start.0, "duration": x.duration.0, "from": x.from.map(|c| c.0), "to": x.to.map(|c| c.0), "reverse": x.reverse, "align": filmcraft_edit::transitions::bounds(t, x).map(|b| filmcraft_edit::transitions::alignment(x, b.1, rate.frame_duration()).id()), "params": x.effect.params.iter().map(|(k, v)| (k.clone(), serde_json::to_value(&v.value).unwrap_or_default())).collect::<serde_json::Map<_, _>>()})).collect::<Vec<_>>(),
        })
    };
    // the frames export renders, a partial last frame included
    let (f0, f1) = filmcraft_export::frame_span(rate, TimeRange::new(Tick::ZERO, q.export_end(Tick::ZERO)));
    json!({
        "id": id.0,
        "name": s.project.item(id).map(|i| i.name.clone()),
        "settings": q.settings,
        "duration": q.duration().0,
        "durationFrames": f1 - f0,
        "playhead": s.state.playheads.get(&id).map(|t| t.0),
        "in": q.mark_in.map(|t| t.0),
        "out": q.mark_out.map(|t| t.0),
        "split": q.split,
        "window": window.map(|(from, to)| json!({"from": from.0, "to": to.0})),
        "markers": q.markers.iter().filter(|m| in_window(window, m.start, m.duration)).map(|m| json!({"id": m.id.0, "start": m.start.0, "duration": m.duration.0, "kind": format!("{:?}", m.kind), "name": m.name, "comment": m.comment, "color": m.color_value(), "author": m.author, "url": m.url})).collect::<Vec<_>>(),
        "video": q.video_tracks.iter().map(tr).collect::<Vec<_>>(),
        "audio": q.audio_tracks.iter().map(tr).collect::<Vec<_>>(),
        "selection": s.state.selection.iter().map(|c| c.0).collect::<Vec<_>>(),
        "transitionSelection": s.state.transition_selection.iter().map(|t| t.0).collect::<Vec<_>>(),
        "gapSelection": s.state.gap_selection.map(|g| json!({"track": g.track.0, "start": g.range.start.0, "end": g.range.end().0})),
    })
}

/// Seconds → ticks helper for callers.
pub fn secs(s: f64) -> Tick {
    Tick((s * TICKS_PER_SECOND as f64).round() as i64)
}

// ---------- project files ----------

/// Serialize the project in the current schema and write it (atomically) to `path`. `adopt` =
/// Save / Save As (the file becomes the project's path and the project is clean); otherwise Save a
/// Copy. The first save over a file upgraded from an older schema keeps the original as
/// `<name> (schema vN backup).fcproj`.
/// A project is named after its file (as in Premiere): `/a/b/Trailer v2.fcproj` → `Trailer v2`.
fn project_name_for(path: &str) -> Option<String> {
    let stem = std::path::Path::new(path).file_stem()?.to_string_lossy().to_string();
    (!stem.is_empty()).then_some(stem)
}

fn name_project(p: &mut filmcraft_project::Project, name: String) {
    p.root.name.clone_from(&name);
    p.name = name;
}

fn write_project(s: &mut Session, path: &str, adopt: bool) -> Result<Value> {
    let t0 = web_time::Instant::now();
    #[cfg(not(target_arch = "wasm32"))]
    if crate::folder_edit::is_manifest(path) {
        if adopt && s.path.as_deref() == Some(path) {
            return s.save_folder(path);
        }
        return Err(EngineError::Other("Save a standard copy as .fcproj, outside the project folder".into()));
    }
    // Save As renames the project after its new file (not an edit: no undo step, not dirty).
    let mut renamed_from = None;
    if adopt
        && let Some(name) = project_name_for(path)
        && s.project.name != name
    {
        let p = std::sync::Arc::make_mut(&mut s.project);
        renamed_from = Some((p.name.clone(), p.root.name.clone()));
        name_project(p, name);
    }
    // what is open (sequence tabs, how each is shown) goes into the file beside the project
    let view = s.project_view();
    // media paths are stored relative to the file when they can be (#3067): the session's project
    // keeps its own paths
    let stored = crate::doc_path::project_for_document(&s.project, Some(path), |p| s.media.follow(p));
    let bytes = filmcraft_format::encode_with_view(&stored, Some(&view), false);
    let mut backup = None;
    let written = (|| -> Result<()> {
        if adopt && s.path.as_deref() == Some(path) && s.loaded_schema < filmcraft_format::SCHEMA_VERSION {
            let b = schema_backup_path(path, s.loaded_schema);
            if s.services.read_file(&b).is_err()
                && let Ok(old) = s.services.read_file_bounded(path, filmcraft_format::MAX_PROJECT_BYTES)
            {
                s.services.write_file(&b, &old).map_err(|e| EngineError::Other(format!("{b}: {e}")))?;
                backup = Some(b);
            }
        }
        s.services.write_file(path, &bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))
    })();
    if let Err(e) = written {
        // nothing was saved: the project keeps its name
        if let Some((name, root)) = renamed_from {
            let p = std::sync::Arc::make_mut(&mut s.project);
            p.name = name;
            p.root.name = root;
        }
        return Err(e);
    }
    if adopt {
        #[cfg(not(target_arch = "wasm32"))]
        {
            s.folder = None;
        }
        s.path = Some(path.to_string());
        s.previews_follow_path();
        s.note_recent_project();
        s.saved_revision = s.revision;
        s.loaded_schema = filmcraft_format::SCHEMA_VERSION;
    }
    Ok(json!({"path": path, "bytes": bytes.len(), "ms": t0.elapsed().as_secs_f64() * 1000.0, "backup": backup}))
}

/// The folder the file `path` is in, as [`Services::list_dir`](crate::Services::list_dir) takes it.
fn parent_folder(path: &str) -> String {
    std::path::Path::new(path).parent().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `file.newProject`. With a `path`, the project starts saved there: named after the file, which must be new, in a folder
/// that exists. The open project stays until that file is written.
fn new_project(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_p(p, "path").map(str::to_string);
    #[cfg(not(target_arch = "wasm32"))]
    if path.as_deref().is_some_and(crate::folder_edit::is_manifest) {
        return Err(bad("file.newProject", "create a standard .fcproj first"));
    }
    let name = match &path {
        Some(path) => project_name_for(path).ok_or_else(|| bad("file.newProject", "`path` needs a file name"))?,
        None => str_p(p, "name").unwrap_or("Untitled").to_string(),
    };
    let project = filmcraft_project::Project::new(&name);
    let taken = |path: &str| EngineError::Other(format!("{path}: a file with this name already exists"));
    let no_folder = |path: &str| EngineError::Other(format!("{}: there is no folder here", parent_folder(path)));
    if let Some(path) = &path {
        // Checked before the open project's unsaved changes are copied. A folder the host can't list is left to the write.
        if s.services.file_size(path).is_ok() {
            return Err(taken(path));
        }
        if let Some(Err(e)) = s.services.list_dir(&parent_folder(path))
            && matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
        {
            return Err(no_folder(path));
        }
    }
    let snapshot = snapshot_if_dirty(s, bool_p(p, "force").unwrap_or(false))?;
    if let Some(path) = &path {
        // The folder can be gone by now: it isn't made again.
        s.services.write_file_new_in_folder(path, &filmcraft_format::encode(&project, false)).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => taken(path),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => no_folder(path),
            _ => EngineError::Other(format!("{path}: {e}")),
        })?;
    }
    crate::masks::discard_jobs(s);
    if path.is_some() {
        // as opening the file does
        install_project(s, project, path.clone(), true);
        s.note_recent_project();
    } else {
        s.project = std::sync::Arc::new(project);
        s.begin_document();
        s.history = Default::default();
        s.history.limit = 200;
        s.state = crate::Session::default().state;
        if s.path.take().is_some() {
            s.previews.reset_temp();
        }
        s.revision += 1;
        s.saved_revision = s.revision;
        s.events.push(crate::Event::ProjectChanged { revision: s.revision });
    }
    // the project as `project_inspect` names it (#1545: an agent needs no extra round trip)
    Ok(json!({"name": name, "revision": s.revision, "snapshot": snapshot, "path": path}))
}

fn schema_backup_path(path: &str, schema: u32) -> String {
    let stem = path.strip_suffix(".fcproj").unwrap_or(path);
    format!("{stem} (schema v{schema} backup).fcproj")
}

/// Make `proj` the session's project (fresh history, media pool and editor state).
pub(crate) fn install_project(s: &mut Session, proj: Project, path: Option<String>, clean: bool) {
    install_with_migration(s, proj, path, clean, |_| {});
}

fn install_with_migration(s: &mut Session, mut proj: Project, path: Option<String>, clean: bool, before_change: impl FnOnce(&Project)) {
    // analyses of the project that was open must not outlive it
    filmcraft_render::vfx::clear_stabilizer_cache();
    // Stored paths become the files they name at load; what cannot be followed keeps its stored
    // path and the pool refuses it (#3067).
    crate::doc_path::absolutize(&mut proj, path.as_deref(), crate::doc_path::FindMedia::of(s));
    let proxies = s.media.use_proxies();
    s.media = std::sync::Arc::new(crate::MediaPool::default());
    s.media.set_use_proxies(proxies);
    s.offline = Default::default();
    let first = proj.sequences().next().map(|i| i.id);
    s.media.add_stored(&proj, path.as_deref());
    // Projects saved before stills applied EXIF Orientation keep a portrait still's
    // unturned size and the anchors baked from it (#4613).
    crate::still_migration::migrate_legacy_still_sizes(&mut proj, &s.media, &*s.services, before_change);
    s.project = std::sync::Arc::new(proj);
    s.begin_document();
    s.history = Default::default();
    s.history.limit = 200;
    // The new pool opens every file anew: what is there now is what the project reads. Reads
    // made for the project before are no longer anything its history can bring back. What the
    // project saved of each file is the last read of it, which the watcher's first look compares
    // the file with; a file a proxy's record needs is read anew in a job, and the proxy is read
    // only once that read proves it current.
    s.forget_reads();
    let items: Vec<ItemId> = s.project.items.keys().copied().collect();
    s.note_saved_reads(&items);
    s.read_anew(&items);
    s.state = crate::Session::default().state;
    s.state.active_sequence = first;
    s.state.open_sequences = first.into_iter().collect();
    if let Some(p) = &path
        && !cfg!(target_arch = "wasm32")
    {
        s.previews.set_dir(Some(crate::project_tools::previews_dir_for(&s.project, p, &s.prefs.auto_save.scratch_folders)));
    }
    s.path = path;
    s.revision += 1;
    // A recovered project is unsaved: its saved revision is one that never existed.
    s.saved_revision = if clean { s.revision } else { 0 };
    s.loaded_schema = filmcraft_format::SCHEMA_VERSION;
    s.events.push(crate::Event::ProjectChanged { revision: s.revision });
    crate::project_tools::warn_untrusted_scratch(s);
}

fn open_project(s: &mut Session, path: &str, discard: bool) -> Result<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    if crate::folder_edit::is_manifest(path) {
        if !s.project_folders {
            return Err(EngineError::Other("Opening a project folder requires --experimental-project-folders".into()));
        }
        let (folder, loaded) =
            filmcraft_format::project_folder::FolderSnapshot::open(std::path::Path::new(path)).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
        // Compare against resolved media paths, but never treat an in-memory repair
        // as published. Only a project needing migration requires a separate baseline.
        let mut baseline = None;
        let mut result = install_loaded(s, path, discard, loaded, |p| baseline = Some(p.clone()))?;
        result["folderRevision"] = json!(folder.revision());
        s.attach_folder(folder, baseline);
        return Ok(result);
    }
    let loaded = crate::project_import::read(&*s.services, path)?;
    install_loaded(s, path, discard, loaded, |_| {})
}

fn install_loaded(s: &mut Session, path: &str, discard: bool, loaded: filmcraft_format::Loaded, before_change: impl FnOnce(&Project)) -> Result<Value> {
    let (from, migrated) = (loaded.schema_version, loaded.migrated());
    // after the target is read, so rotating the versions cannot remove what is being opened (#3621)
    let snapshot = snapshot_if_dirty(s, discard)?;
    // the snapshot's rotation may have removed the very version being opened: then nothing backs it
    // and it stays unsaved
    let backed = snapshot.is_none() || s.services.file_size(path).is_ok();
    crate::masks::discard_jobs(s);
    install_with_migration(s, loaded.project, Some(path.to_string()), backed, before_change);
    if let Some(view) = loaded.view {
        s.restore_project_view(view);
    }
    // the frontend shows the project's active sequence (with its own view, when one was restored)
    if let Some(seq) = s.state.active_sequence {
        s.events.push(crate::Event::OpenSequence(seq));
    }
    s.note_recent_project();
    s.loaded_schema = from;
    if migrated {
        s.toast(format!("Upgraded project from schema v{from} to v{}; the original is kept as a backup when you save", filmcraft_format::SCHEMA_VERSION));
    }
    let missing = crate::relink::on_open(s);
    Ok(json!({"path": path, "schemaVersion": from, "migrated": migrated, "missingMedia": missing, "snapshot": snapshot}))
}

/// Load a recovery candidate (newest when `id` is None) as the current, unsaved project.
fn recover(s: &mut Session, id: Option<&str>) -> Result<Value> {
    let per = s.persistence.as_ref().ok_or_else(|| EngineError::Other("recovery is not running".into()))?;
    let idx = match id {
        Some(id) => per.candidates.iter().position(|c| c.id == id).ok_or_else(|| bad("file.recover", format!("no recovery session `{id}`")))?,
        None => 0,
    };
    let c = per.candidates.get(idx).cloned().ok_or_else(|| bad("file.recover", "no recovery session"))?;
    let saved_at = per.local_time(c.meta.saved_unix);
    let loaded = crate::autosave::load_candidate(&c).map_err(EngineError::Other)?;
    install_project(s, loaded.project, c.meta.project_path.clone(), false);
    // Resolve media against the source first. Recovery owns no live folder revision.
    #[cfg(not(target_arch = "wasm32"))]
    if s.path.as_deref().is_some_and(crate::folder_edit::is_manifest) {
        s.path = None;
        s.previews.reset_temp();
    }
    if let Some(seq) = s.state.active_sequence {
        s.events.push(crate::Event::OpenSequence(seq));
    }
    crate::relink::on_open(s);
    // Our own journal must hold the recovered state before the old one is deleted.
    s.sync_persistence();
    let per = s.persistence.as_mut().ok_or_else(|| EngineError::Other("recovery is not running".into()))?;
    let preserve = |reason: String| {
        EngineError::Other(format!(
            "Recovered project is open, but its new recovery copy was not confirmed: {reason}. The original recovery copy is retained; save the project or use Save As."
        ))
    };
    if per.flush().map_err(preserve)? != Some(s.revision) {
        return Err(preserve("journal revision does not match the recovered project".into()));
    }
    // The worker has published both files, but atomic_write only syncs directories
    // best-effort. Confirm both the entries and their new session directory before
    // retiring the last recoverable copy. Ordinary autosaves need no extra I/O.
    #[cfg(unix)]
    for dir in [&per.session_dir, &crate::autosave::recovery_root(&per.data_dir)] {
        std::fs::File::open(dir).and_then(|file| file.sync_all()).map_err(|e| preserve(format!("syncing {}: {e}", dir.display())))?;
    }
    crate::autosave::discard_candidate(&c).map_err(|e| {
        EngineError::Other(format!(
            "Recovered project is open and its new recovery copy is confirmed, but the old recovery folder could not be fully removed: {e}. The recovery candidate remains listed; some old files may already be gone. Save the project or use Save As before retrying; if the original recovery copy remains intact, running recovery again can overwrite unsaved edits."
        ))
    })?;
    per.candidates.remove(idx);
    s.toast(format!("Recovered unsaved changes to {} from {saved_at}", c.meta.project_name));
    Ok(json!({"id": c.id, "name": c.meta.project_name, "path": s.path, "savedAt": saved_at, "revision": c.meta.revision}))
}

/// Before a dirty project is replaced, write it to the auto-save versions synchronously (also when it was
/// never saved) so it can be brought back through `file.listAutoSaves`. Returns the snapshot's path, or
/// `None` when the project has no unsaved changes. When the unsaved changes cannot be kept, the
/// replacement is refused unless `force` (here `discard`) says to drop them; with it a snapshot is still taken
/// when it can be, and a failure to take it is ignored (#3621).
fn snapshot_if_dirty(s: &mut Session, discard: bool) -> Result<Option<String>> {
    // The browser has no auto-save folder; replacing a project there works as before (documented in project-files.md).
    if cfg!(target_arch = "wasm32") || !s.is_dirty() {
        return Ok(None);
    }
    match snapshot_dirty(s) {
        Ok(Some(path)) => {
            // remembered, so `file.listAutoSaves` may list the replaced project's versions from there
            if let Some(dir) = std::path::Path::new(&path).parent().map(std::path::Path::to_path_buf) {
                // a folder used again is the newest one again, so the limit drops the folders left longest
                s.snapshot_dirs.retain(|d| *d != dir);
                s.snapshot_dirs.push(dir);
                let extra = s.snapshot_dirs.len().saturating_sub(16);
                s.snapshot_dirs.drain(..extra);
            }
            // not after the user chose to discard the changes (Don't Save): the copy is only a precaution then
            if !discard {
                s.toast(format!("Kept the unsaved changes to \u{201c}{}\u{201d} as an auto-save version: {path}", s.project.name));
            }
            Ok(Some(path))
        }
        Ok(None) if discard => Ok(None),
        Ok(None) => Err(EngineError::UnsavedChanges(
            "the project has unsaved changes and nowhere to keep a copy of them: save it first, or pass {\"force\": true} to discard them".into(),
        )),
        Err(_) if discard => Ok(None),
        Err(e) => Err(EngineError::UnsavedChanges(format!("{e}; save the project first, or pass {{\"force\": true}} to discard its unsaved changes"))),
    }
}

fn snapshot_dirty(s: &Session) -> Result<Option<String>> {
    // Without a project path or a data directory there is nowhere that is not the working directory.
    if s.path.is_none() && s.persistence.is_none() {
        return Ok(None);
    }
    // an auto-save the worker has under way finishes first, so it cannot land after (and over) this one
    if let Some(per) = &s.persistence {
        let _ = per.flush();
    }
    let dir = auto_save_dir(s);
    let name = auto_save_name(s);
    let now = crate::autosave::unix_now();
    let offset = s.persistence.as_ref().map_or(0, |p| (p.local_offset)(now));
    // Media paths are stored for the auto-save folder the way the auto-save worker stores them, so the
    // snapshot opens with its media wherever the project file is (#3621).
    let dst = dir.join(filmcraft_format::autosave::auto_save_name(&name, now, offset));
    let bytes = filmcraft_format::encode(&crate::doc_path::project_for_document(&s.project, dst.to_str(), |p| s.media.follow(p)), false);
    let max = usize::try_from(s.prefs.auto_save.max_versions).unwrap_or(usize::MAX).max(1);
    // The auto-save worker can write and rotate this folder while the snapshot is taken (`flush` is no write
    // barrier), and with a short version limit its rotation could remove the snapshot just written. So the
    // snapshot is checked after rotating and taken again when it is gone, a few times, before giving up.
    for _ in 0..4 {
        // never replaces a version there (a name in use gets the next collision number, which sorts after it);
        // it rotates nothing itself, since pruning must not fail the snapshot
        let path = filmcraft_format::autosave::write_auto_save(&dir, &name, now, offset, &bytes, usize::MAX)
            .map_err(|e| EngineError::Other(format!("could not snapshot the unsaved project before replacing it: {e}")))?;
        // Pruning old versions is best effort: a lost race with the worker's rotation must not stop the replacement
        let _ = filmcraft_format::autosave::rotate(&dir, &name, max);
        if path.exists() {
            return Ok(Some(path.to_string_lossy().into_owned()));
        }
    }
    Err(EngineError::Other("could not snapshot the unsaved project: its copy kept being removed by the auto-save rotation".into()))
}

/// Where auto-saves of the current project go.
fn auto_save_dir(s: &Session) -> std::path::PathBuf {
    if s.path.is_some()
        && let Some(d) =
            crate::project_tools::trusted_scratch(s.project.settings.scratch.auto_save.as_deref(), s.path.as_deref(), &s.prefs.auto_save.scratch_folders)
    {
        return d;
    }
    match (&s.path, &s.persistence) {
        (Some(p), _) => filmcraft_format::autosave::auto_save_dir(std::path::Path::new(p)),
        (None, Some(per)) => per.data_dir.join(filmcraft_format::autosave::AUTO_SAVE_DIR),
        (None, None) => std::path::PathBuf::from(filmcraft_format::autosave::AUTO_SAVE_DIR),
    }
}

fn auto_save_name(s: &Session) -> String {
    s.path.as_deref().and_then(|p| std::path::Path::new(p).file_stem()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| s.project.name.clone())
}

#[cfg(test)]
mod lookup_tests {
    use super::{command_specs, find};

    #[test]
    fn indexed_commands_match_the_first_registry_entry() {
        for spec in command_specs() {
            let first = command_specs().iter().find(|c| c.id == spec.id);
            assert!(find(spec.id).zip(first).is_some_and(|(actual, expected)| std::ptr::eq(actual, expected)), "{}", spec.id);
        }
        assert!(find("not.a.registered.command").is_none());
    }
}

#[cfg(test)]
mod import_resume_tests {
    use super::resume_import;
    use crate::Session;
    use filmcraft_project::{IngestAction, IngestSettings, ItemId};
    use std::sync::Arc;

    #[test]
    fn an_expired_replace_import_does_not_replace_the_edited_project_again() {
        use serde_json::json;

        let root = tempfile::tempdir().unwrap();
        let wav = root.path().join("voice.wav");
        std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 4800], 1, 48_000)).unwrap();
        let path = wav.to_string_lossy().into_owned();
        let args = |id: &str| json!({"paths": [path.clone()], "replace": true, "force": true, "importId": id});
        let mut s = Session::default();
        s.execute("file.import", args("x")).unwrap();
        s.import_progress.remove("x");
        Arc::make_mut(&mut s.project).name = "Edited".into();
        let epoch = s.document_epoch;
        let err = s.execute("file.import", args("x")).unwrap_err();
        assert!(err.to_string().contains("already replaced"), "{err}");
        assert_eq!(s.document_epoch, epoch, "the open project was replaced again");
        assert_eq!(s.project.name, "Edited");
        s.execute("file.import", args("y")).unwrap();
        assert_ne!(s.document_epoch, epoch, "a fresh importId must still replace");
    }

    #[test]
    fn a_failed_replace_import_without_a_snapshot_can_be_retried() {
        use serde_json::json;

        let root = tempfile::tempdir().unwrap();
        let wav = root.path().join("voice.wav");
        let path = wav.to_string_lossy().into_owned();
        let args = json!({"paths": [path], "replace": true, "force": true, "importId": "x"});
        let mut s = Session::default();
        s.execute("file.import", args.clone()).unwrap_err();
        let epoch = s.document_epoch;
        std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 4800], 1, 48_000)).unwrap();
        let out = s.execute("file.import", args).unwrap();
        assert_eq!(out["items"].as_array().map(Vec::len), Some(1), "the retry must import the file: {out}");
        assert_eq!(s.document_epoch, epoch, "the retry replaced the project again");
    }

    #[test]
    fn resumed_import_keeps_original_ingest_settings() {
        let mut s = Session::default();
        let original = IngestSettings { enabled: true, action: IngestAction::Copy, destination: Some("/original".into()), preset: String::new() };
        let mut changed = original.clone();
        changed.action = IngestAction::Transcode;
        changed.destination = Some("/changed".into());
        Arc::make_mut(&mut s.project).settings.ingest = changed;
        s.import_progress.insert(
            "resume-1".into(),
            crate::ImportProgress {
                epoch: s.document_epoch,
                completed: Default::default(),
                post_errors: Vec::new(),
                transcription_errors: Default::default(),
                ingest: serde_json::Value::Null,
                invalidated: Default::default(),
                snapshot: None,
                ingest_settings: original.clone(),
                destination: None,
            },
        );
        let resumed = resume_import(&mut s, Some("resume-1"));
        assert_eq!(resumed.ingest_settings, Some(original), "a retry must keep the ingest settings the import started with");
    }

    #[test]
    fn a_resumed_import_refuses_a_destination_bin_that_was_replaced() {
        let mut s = Session::default();
        let bin = s.execute("file.newBin", serde_json::json!({"name": "Rushes"})).unwrap()["bin"].as_u64().unwrap();
        let instance = super::bin_instance(&s, filmcraft_project::BinId(bin)).unwrap();
        let progress = |destination| crate::ImportProgress {
            epoch: s.document_epoch,
            completed: Default::default(),
            post_errors: Vec::new(),
            transcription_errors: Default::default(),
            ingest: serde_json::Value::Null,
            invalidated: Default::default(),
            snapshot: None,
            ingest_settings: IngestSettings::default(),
            destination,
        };
        // The import started with another bin that had this id (undone, and a new bin took it).
        let replaced = progress(Some((bin, instance.wrapping_add(1))));
        s.import_progress.insert("resume-bin".into(), replaced);
        let args = serde_json::json!({"paths": ["/nowhere/a.wav"], "bin": bin, "importId": "resume-bin"});
        let err = s.execute("file.import", args).unwrap_err().to_string();
        assert!(err.contains("another destination bin"), "{err}");
        assert!(s.import_progress.contains_key("resume-bin"), "the completed part is kept, not imported again");
    }

    #[test]
    fn a_resumed_import_starts_ingest_only_while_project_settings_allow_it() {
        use super::resumed_ingest_settings;
        let original = IngestSettings { enabled: true, action: IngestAction::Copy, destination: Some("/original".into()), preset: String::new() };
        let changed = IngestSettings { enabled: true, action: IngestAction::Transcode, destination: Some("/changed".into()), preset: String::new() };
        // Still on: the action and destination the import started with.
        assert_eq!(resumed_ingest_settings(Some(original.clone()), &changed), original);
        // Turned off while the import waited: no new ingest work starts.
        let off = IngestSettings { enabled: false, ..changed.clone() };
        assert!(!resumed_ingest_settings(Some(original.clone()), &off).enabled, "turning Ingest off must stop new work");
        // Turned on after an import that started with it off: the current settings apply.
        let started_off = IngestSettings { enabled: false, ..original };
        assert_eq!(resumed_ingest_settings(Some(started_off), &changed), changed);
        // A fresh import uses the current settings.
        assert_eq!(resumed_ingest_settings(None, &off), off);
    }

    #[test]
    fn a_transcript_edited_while_transcription_waits_is_not_overwritten_on_retry() {
        use super::transcribe_imported;
        use serde_json::json;

        let root = tempfile::tempdir().unwrap();
        let wav = root.path().join("voice.wav");
        std::fs::write(&wav, filmcraft_media::wav::write_wav16(&[0.1; 4800], 1, 48_000)).unwrap();
        let mut s = Session::default();
        let path = wav.to_string_lossy().into_owned();
        let imported = s.execute("file.import", json!({"paths": [path.clone()]})).unwrap();
        let id = imported["items"][0].as_u64().unwrap();
        s.prefs.media_analysis.auto_transcribe = true;
        s.prefs.media_analysis.auto_transcribe_scope = "allImported".into();
        let mine = json!({"language": "en", "words": [{"text": "mine", "start": 0, "end": 1000}]});
        s.execute("transcript.set", json!({"item": id, "transcript": mine})).unwrap();
        let before = s.project.transcripts.get(&ItemId(id)).cloned();
        let mut completed: std::collections::HashMap<String, serde_json::Value> = std::collections::HashMap::from([(
            path,
            json!({"items": [id], "transcriptionPending": [id], "transcriptionPendingRevisions": {id.to_string(): 0}}),
        )]);
        let mut errors = std::collections::BTreeMap::from([(id, "transcription: failed".to_string())]);
        let mut messages = Vec::new();
        transcribe_imported(&mut s, &[], vec![id], &mut errors, &mut completed, &[], &mut messages);
        assert!(Arc::ptr_eq(&before.unwrap(), s.project.transcripts.get(&ItemId(id)).unwrap()), "the user's transcript was overwritten");
        assert!(
            completed.values().all(|part| part.get("transcriptionPending").is_none() && part.get("transcriptionPendingRevisions").is_none()),
            "the edited item is no longer pending"
        );
        assert!(errors.is_empty() && messages.is_empty(), "the user's edit cleared the saved transcription error: {errors:?} {messages:?}");
    }
}
