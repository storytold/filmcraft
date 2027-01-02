//! Commands for native lined scripts. Text import accepts content, not a filesystem path.

use std::sync::Arc;

use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{
    BinId, Caption, CaptionFormat, CaptionTrack, ClipId, ItemId, ItemKind, Label, Marker, MarkerId, MarkerKind, MediaIdentity, MediaRef, ParamValue, Project,
    ScriptClipLink, ScriptColor, ScriptDocument, ScriptElement, ScriptLine, ScriptLineColor, ScriptLineId, ScriptMark, ScriptMarkId, ScriptMediaLink,
    ScriptMode, ScriptOutputStamp, ScriptSlate, ScriptSlateId, ScriptTake, ScriptTakeId, Sequence, Track, TrackId, TrackKind,
};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, ItemPlacement, NamedKeys, always, bad, place_item};
use crate::{Result, Session};

type Run = fn(&mut Session, &Value) -> Result<Value>;

fn spec(id: &'static str, label: &'static str, params: &'static str, run: Run, journal: bool) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal, named: NamedKeys::NONE }
}

fn id(p: &Value, key: &str, cmd: &str) -> Result<u64> {
    p.get(key).and_then(Value::as_u64).filter(|n| *n > 0).ok_or_else(|| bad(cmd, format!("need a positive `{key}` ID")))
}

fn text<'a>(p: &'a Value, key: &str, cmd: &str, max_bytes: usize) -> Result<&'a str> {
    p.get(key).and_then(Value::as_str).filter(|s| s.len() <= max_bytes).ok_or_else(|| bad(cmd, format!("need `{key}` text of at most {max_bytes} bytes")))
}

fn script_mut<'a>(project: &'a mut Project, item: ItemId, cmd: &str) -> Result<&'a mut ScriptDocument> {
    project.item_mut(item).and_then(filmcraft_project::ProjectItem::as_script_mut).ok_or_else(|| bad(cmd, "item is not a Script"))
}

fn script<'a>(project: &'a Project, item: ItemId, cmd: &str) -> Result<&'a ScriptDocument> {
    project.item(item).and_then(filmcraft_project::ProjectItem::as_script).ok_or_else(|| bad(cmd, "item is not a Script"))
}

fn source_identity(project: &Project, source: ItemId) -> Option<MediaIdentity> {
    project.resolve_media(source).and_then(|(_, clip, _)| clip.identity)
}

pub(crate) fn allowed_source(project: &Project, source: ItemId, cmd: &str) -> Result<(String, Option<MediaIdentity>)> {
    let Some(it) = project.item(source) else { return Err(bad(cmd, "source item does not exist")) };
    match &it.kind {
        ItemKind::Media(_) => {}
        ItemKind::Subclip { .. } if project.resolve_media(source).is_some() => {}
        ItemKind::Subclip { .. } => return Err(bad(cmd, "subclip source cannot be resolved")),
        ItemKind::Sequence(seq) if seq.multicam.is_some() => {}
        _ => return Err(bad(cmd, "source must be a media clip, subclip, or multicamera source sequence")),
    }
    Ok((it.name.clone(), source_identity(project, source)))
}

fn item(p: &Value, cmd: &str) -> Result<ItemId> {
    Ok(ItemId(id(p, "item", cmd)?))
}

fn create(s: &mut Session, p: &Value, import: bool) -> Result<Value> {
    let cmd = if import { "script.importText" } else { "script.create" };
    let name = text(p, "name", cmd, 256)?.trim();
    if name.is_empty() {
        return Err(bad(cmd, "name must not be empty"));
    }
    let doc = if import {
        let markdown = match p.get("format").and_then(Value::as_str) {
            None | Some("plain") => false,
            Some("markdown") => true,
            Some(other) => return Err(bad(cmd, format!("unknown format `{other}` (use `plain` or `markdown`)"))),
        };
        let body = text(p, "text", cmd, ScriptDocument::MAX_TEXT_BYTES)?;
        if markdown { ScriptDocument::from_markdown(body) } else { ScriptDocument::from_text(body) }.map_err(|e| bad(cmd, e))?
    } else {
        let mut doc = ScriptDocument::new();
        for _ in 0..=ScriptDocument::LEADING_SETUP_ROWS {
            let id = ScriptLineId(doc.alloc_id().map_err(|e| bad(cmd, e))?);
            doc.lines.push(ScriptLine {
                id,
                text: String::new(),
                element: None,
                scene: None,
                page: None,
                role: None,
                target_seconds: None,
                media: None,
                shot: false,
            });
        }
        doc
    };
    let count = doc.lines.len();
    let bin = p.get("bin").and_then(Value::as_u64).map(BinId);
    let added = s.edit(if import { "Import Script Text" } else { "New Script" }, |project, state| {
        if let Some(bin) = bin
            && project.root.find_bin(bin).is_none()
        {
            return Err(bad(cmd, "bin does not exist"));
        }
        let added = project.add_item(name, Label::Blue, ItemKind::Script(Arc::new(doc)), bin);
        state.project_selection = vec![added];
        Ok(added)
    })?;
    Ok(json!({"item":added.0,"lines":count}))
}

fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let item = item(p, "script.inspect")?;
    let it = s.project.item(item).ok_or_else(|| bad("script.inspect", "item does not exist"))?;
    let doc = it.as_script().ok_or_else(|| bad("script.inspect", "item is not a Script"))?;
    Ok(json!({"item":item.0,"name":it.name,"document":doc}))
}

#[derive(Clone, Deserialize, Serialize)]
struct ScriptSection {
    lines: Vec<ScriptLine>,
    slates: Vec<ScriptSlate>,
}

fn copy_section(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.copySection";
    let doc = script(&s.project, item(p, cmd)?, cmd)?;
    let start = ScriptLineId(id(p, "startLine", cmd)?);
    let end = ScriptLineId(id(p, "endLine", cmd)?);
    let (first, last) = doc.line_range(start, end).ok_or_else(|| bad(cmd, "selected lines must exist in script order"))?;
    let selected: std::collections::BTreeSet<_> = p
        .get("slates")
        .and_then(Value::as_array)
        .ok_or_else(|| bad(cmd, "need a list of selected setup IDs"))?
        .iter()
        .map(|value| value.as_u64().filter(|id| *id > 0).map(ScriptSlateId).ok_or_else(|| bad(cmd, "invalid setup ID")))
        .collect::<Result<_>>()?;
    if selected.iter().any(|id| !doc.slates.iter().any(|slate| slate.id == *id)) {
        return Err(bad(cmd, "selected setup does not exist"));
    }
    let lines = doc.lines[first..=last].to_vec();
    let positions: std::collections::BTreeMap<_, _> = doc.lines.iter().enumerate().map(|(i, line)| (line.id, i)).collect();
    let inside = |line: ScriptLineId| positions.get(&line).is_some_and(|i| (first..=last).contains(i));
    let mut slates = Vec::new();
    for slate in doc.slates.iter().filter(|slate| selected.contains(&slate.id)) {
        let mut copied = slate.clone();
        copied.takes = slate
            .takes
            .iter()
            .filter_map(|take| {
                let a = *positions.get(&take.start_line)?;
                let b = *positions.get(&take.end_line)?;
                let overlap_start = a.max(first);
                let overlap_end = b.min(last);
                if overlap_start > overlap_end {
                    return None;
                }
                let mut take = take.clone();
                take.start_line = doc.lines[overlap_start].id;
                take.end_line = doc.lines[overlap_end].id;
                take.marks.retain(|mark| inside(mark.line));
                take.offscreen_lines.retain(|line| inside(*line));
                take.line_colors.retain(|entry| inside(entry.line));
                Some(take)
            })
            .collect();
        if copied.takes.is_empty() {
            continue;
        }
        copied.thumbnail_line = Some(copied.thumbnail_line.filter(|line| inside(*line)).unwrap_or(copied.takes[0].start_line));
        slates.push(copied);
    }
    serde_json::to_value(ScriptSection { lines, slates }).map_err(|error| bad(cmd, error.to_string()))
}

fn paste_section(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.pasteSection";
    let item = item(p, cmd)?;
    let after = p.get("afterLine").filter(|v| !v.is_null()).map(|_| id(p, "afterLine", cmd).map(ScriptLineId)).transpose()?;
    let section: ScriptSection = serde_json::from_value(p.get("section").cloned().ok_or_else(|| bad(cmd, "need a Script section"))?)
        .map_err(|error| bad(cmd, format!("invalid Script section: {error}")))?;
    if section.lines.is_empty() {
        return Err(bad(cmd, "section has no lines"));
    }
    let mut fragment = ScriptDocument { next_id: u64::MAX, lines: section.lines.clone(), slates: section.slates.clone(), ..ScriptDocument::default() };
    fragment.validate().map_err(|error| bad(cmd, format!("invalid Script section: {error}")))?;
    let (first, last) = s.edit("Paste Script Section", |project, _| {
        let mut draft = script(project, item, cmd)?.clone();
        let insert_at = match after {
            Some(line) => draft.line_index(line).ok_or_else(|| bad(cmd, "paste row does not exist"))? + 1,
            None => draft.lines.len(),
        };
        let mut line_ids = std::collections::BTreeMap::new();
        for line in &mut fragment.lines {
            let old = line.id;
            line.id = ScriptLineId(draft.alloc_id().map_err(|error| bad(cmd, error))?);
            line_ids.insert(old, line.id);
            if let Some(link) = &mut line.media
                && link.source.is_some_and(|source| allowed_source(project, source, cmd).is_err())
            {
                link.source = None;
            }
        }
        let first = fragment.lines.first().map(|line| line.id.0).unwrap_or_default();
        let last = fragment.lines.last().map(|line| line.id.0).unwrap_or_default();
        for slate in &mut fragment.slates {
            slate.id = ScriptSlateId(draft.alloc_id().map_err(|error| bad(cmd, error))?);
            slate.thumbnail_line = slate.thumbnail_line.and_then(|line| line_ids.get(&line).copied());
            for take in &mut slate.takes {
                take.id = ScriptTakeId(draft.alloc_id().map_err(|error| bad(cmd, error))?);
                take.start_line = *line_ids.get(&take.start_line).ok_or_else(|| bad(cmd, "take start is missing"))?;
                take.end_line = *line_ids.get(&take.end_line).ok_or_else(|| bad(cmd, "take end is missing"))?;
                if take.source.is_some_and(|source| allowed_source(project, source, cmd).is_err()) {
                    take.source = None;
                }
                for mark in &mut take.marks {
                    mark.id = ScriptMarkId(draft.alloc_id().map_err(|error| bad(cmd, error))?);
                    mark.line = *line_ids.get(&mark.line).ok_or_else(|| bad(cmd, "mark line is missing"))?;
                }
                for line in &mut take.offscreen_lines {
                    *line = *line_ids.get(line).ok_or_else(|| bad(cmd, "off-screen line is missing"))?;
                }
                for entry in &mut take.line_colors {
                    entry.line = *line_ids.get(&entry.line).ok_or_else(|| bad(cmd, "color line is missing"))?;
                }
            }
        }
        draft.lines.splice(insert_at..insert_at, fragment.lines.iter().cloned());
        draft.slates.extend(fragment.slates.iter().cloned());
        draft.validate().map_err(|error| bad(cmd, error))?;
        *script_mut(project, item, cmd)? = draft;
        Ok((first, last))
    })?;
    Ok(json!({"startLine":first,"endLine":last}))
}

/// Paste plain text either into a row's character selection or after selected rows.
/// Stable IDs keep later rows and their editorial annotations attached while rows shift.
fn paste_text(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.pasteText";
    let item = item(p, cmd)?;
    let pasted = text(p, "text", cmd, ScriptDocument::MAX_TEXT_BYTES)?.replace("\r\n", "\n").replace('\r', "\n");
    if pasted.is_empty() {
        return Err(bad(cmd, "there is no text to paste"));
    }
    let line = p.get("line").filter(|v| !v.is_null()).map(|_| id(p, "line", cmd).map(ScriptLineId)).transpose()?;
    let after = p.get("afterLine").filter(|v| !v.is_null()).map(|_| id(p, "afterLine", cmd).map(ScriptLineId)).transpose()?;
    if line.is_some() && after.is_some() {
        return Err(bad(cmd, "choose an edited row or an insertion row, not both"));
    }
    let mut draft = script(&s.project, item, cmd)?.clone();
    let (insert_at, rows, caret, original) = if let Some(line) = line {
        let index = draft.line_index(line).ok_or_else(|| bad(cmd, "line does not exist"))?;
        let base = text(p, "baseText", cmd, ScriptDocument::MAX_LINE_BYTES)?;
        let offset = |key| p.get(key).and_then(Value::as_u64).and_then(|v| usize::try_from(v).ok()).ok_or_else(|| bad(cmd, "need character selection offsets"));
        let start = offset("start")?;
        let end = offset("end")?;
        if start > end || end > base.chars().count() {
            return Err(bad(cmd, "paste selection is outside the edited line"));
        }
        let byte = |at| base.char_indices().nth(at).map_or(base.len(), |(byte, _)| byte);
        let combined_size = base.len().checked_add(pasted.len()).ok_or_else(|| bad(cmd, "paste size overflow"))?;
        if combined_size > ScriptDocument::MAX_TEXT_BYTES {
            return Err(bad(cmd, "pasted text exceeds the 4 MiB limit"));
        }
        let combined = format!("{}{}{}", &base[..byte(start)], pasted, &base[byte(end)..]);
        let caret = pasted.rsplit('\n').next().map_or(0, |last| last.chars().count()) + if pasted.contains('\n') { 0 } else { start };
        (index, combined, caret, Some(line))
    } else {
        let index = match after {
            Some(line) => draft.line_index(line).ok_or_else(|| bad(cmd, "paste row does not exist"))?.saturating_add(1),
            None => draft.lines.len(),
        };
        (index, pasted, 0, None)
    };
    let count = rows.split('\n').count();
    let added = count.saturating_sub(usize::from(original.is_some()));
    if draft.lines.len().saturating_add(added) > ScriptDocument::MAX_LINES {
        return Err(bad(cmd, "pasted text exceeds the 50,000-line limit"));
    }
    let mut created = Vec::with_capacity(count);
    let mut element = original.and_then(|_| draft.lines[insert_at].element);
    for (index, row) in rows.split('\n').enumerate() {
        if row.len() > ScriptDocument::MAX_LINE_BYTES {
            return Err(bad(cmd, "a pasted script line exceeds the 16 KiB limit"));
        }
        let id = if index == 0
            && let Some(id) = original
        {
            id
        } else {
            ScriptLineId(draft.alloc_id().map_err(|e| bad(cmd, e))?)
        };
        let old = original.filter(|_| index == 0).map(|_| &draft.lines[insert_at]);
        created.push(ScriptLine {
            id,
            text: row.to_owned(),
            element,
            scene: old.and_then(|line| line.scene.clone()),
            page: old.and_then(|line| line.page.clone()),
            role: old.and_then(|line| line.role.clone()),
            target_seconds: old.and_then(|line| line.target_seconds),
            media: old.and_then(|line| line.media.clone()),
            shot: old.is_some_and(|line| line.shot),
        });
        element = element.map(ScriptElement::following);
    }
    let first = created.first().ok_or_else(|| bad(cmd, "there is no text to paste"))?.id;
    let last = created.last().ok_or_else(|| bad(cmd, "there is no text to paste"))?;
    let result = json!({"startLine":first.0,"endLine":last.id.0,"text":last.text,"at":caret,"addedRows":added});
    if let Some(original) = original {
        for take in draft.slates.iter_mut().flat_map(|slate| &mut slate.takes) {
            if take.end_line == original {
                take.end_line = last.id;
            }
        }
    }
    draft.lines.splice(insert_at..insert_at.saturating_add(usize::from(original.is_some())), created);
    draft.validate().map_err(|error| bad(cmd, error))?;
    s.edit("Paste Script Text", |project, _| {
        *script_mut(project, item, cmd)? = draft;
        Ok(())
    })?;
    Ok(result)
}

fn edit_line(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.editLine";
    let item = item(p, cmd)?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    let value = text(p, "text", cmd, ScriptDocument::MAX_LINE_BYTES)?.to_owned();
    s.edit("Edit Script Line", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let old = doc.lines.iter().find(|row| row.id == line).ok_or_else(|| bad(cmd, "line does not exist"))?.text.len();
        let total = doc.text_bytes().ok_or_else(|| bad(cmd, "script text size overflow"))?;
        let updated = total.checked_sub(old).and_then(|bytes| bytes.checked_add(value.len())).ok_or_else(|| bad(cmd, "script text size overflow"))?;
        if updated > ScriptDocument::MAX_TEXT_BYTES {
            return Err(bad(cmd, "script text would exceed the 4 MiB limit"));
        }
        let line = doc.lines.iter_mut().find(|row| row.id == line).ok_or_else(|| bad(cmd, "line does not exist"))?;
        line.text = value;
        Ok(())
    })?;
    Ok(Value::Null)
}

fn split_line(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.splitLine";
    let item = item(p, cmd)?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    let value = text(p, "text", cmd, ScriptDocument::MAX_LINE_BYTES)?;
    let at = p.get("at").and_then(Value::as_u64).and_then(|value| usize::try_from(value).ok()).ok_or_else(|| bad(cmd, "need a valid character offset `at`"))?;
    let byte = value
        .char_indices()
        .nth(at)
        .map_or_else(|| (at == value.chars().count()).then_some(value.len()), |(index, _)| Some(index))
        .ok_or_else(|| bad(cmd, "split offset is outside the line"))?;
    let (before, after) = value.split_at(byte);
    let created = s.edit("Split Script Line", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let index = doc.line_index(line).ok_or_else(|| bad(cmd, "line does not exist"))?;
        if doc.lines.len() >= ScriptDocument::MAX_LINES {
            return Err(bad(cmd, "script already has 50,000 lines"));
        }
        let total = doc.text_bytes().ok_or_else(|| bad(cmd, "script text size overflow"))?;
        let updated = total
            .checked_sub(doc.lines[index].text.len())
            .and_then(|n| n.checked_add(value.len()))
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| bad(cmd, "script text size overflow"))?;
        if updated > ScriptDocument::MAX_TEXT_BYTES {
            return Err(bad(cmd, "script text would exceed the 4 MiB limit"));
        }
        let created = ScriptLineId(doc.alloc_id().map_err(|e| bad(cmd, e))?);
        let role = doc.lines[index].element;
        let element = if after.is_empty() { role.map(ScriptElement::following) } else { role };
        doc.lines[index].text = before.to_owned();
        doc.lines.insert(
            index + 1,
            ScriptLine { id: created, text: after.to_owned(), element, scene: None, page: None, role: None, target_seconds: None, media: None, shot: false },
        );
        for take in doc.slates.iter_mut().flat_map(|slate| &mut slate.takes) {
            if take.end_line == line {
                take.end_line = created;
            }
        }
        Ok(created)
    })?;
    Ok(json!({"line":created.0}))
}

fn merge_with_previous(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.mergeWithPrevious";
    let item = item(p, cmd)?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    // The editor may contain changes that have not yet been committed as a
    // separate command. Merge those bytes in the same undoable transaction.
    let value = text(p, "text", cmd, ScriptDocument::MAX_LINE_BYTES)?;
    let (previous, merged, caret) = s.edit("Join Script Lines", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let index = doc.line_index(line).ok_or_else(|| bad(cmd, "line does not exist"))?;
        if index == 0 {
            return Err(bad(cmd, "first line has no preceding row"));
        }
        let prior = &doc.lines[index - 1];
        let caret = prior.text.chars().count();
        let merged = format!("{}{value}", prior.text);
        if merged.len() > ScriptDocument::MAX_LINE_BYTES {
            return Err(bad(cmd, "joined line would exceed the line size limit"));
        }
        let total = doc.text_bytes().ok_or_else(|| bad(cmd, "script text size overflow"))?;
        let updated = total
            .checked_sub(doc.lines[index].text.len())
            .and_then(|bytes| bytes.checked_add(value.len()))
            .and_then(|bytes| bytes.checked_sub(1))
            .ok_or_else(|| bad(cmd, "script text size overflow"))?;
        if updated > ScriptDocument::MAX_TEXT_BYTES {
            return Err(bad(cmd, "script text would exceed the 4 MiB limit"));
        }
        let previous = prior.id;
        if prior.text.is_empty() {
            doc.lines[index - 1].element = doc.lines[index].element;
        }
        doc.lines[index - 1].text = merged.clone();
        // delete_line removes the old row's marks and keeps marks already on
        // the preceding row, while adjusting candle endpoints atomically.
        doc.delete_line(line);
        remove_linked_broll_clips(project, item, line);
        Ok((previous, merged, caret))
    })?;
    Ok(json!({"line":previous.0,"text":merged,"at":caret}))
}

fn shift_slate(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.shiftSlate";
    let item = item(p, cmd)?;
    let slate = ScriptSlateId(id(p, "slate", cmd)?);
    let delta =
        p.get("delta").and_then(Value::as_i64).and_then(|value| isize::try_from(value).ok()).ok_or_else(|| bad(cmd, "need signed row offset `delta`"))?;
    let x = thumbnail_x(p, cmd)?;
    s.edit("Move Script Setup", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let ids: Vec<_> = doc.lines.iter().map(|line| line.id).collect();
        let positions: std::collections::HashMap<_, _> = ids.iter().enumerate().map(|(index, id)| (*id, index)).collect();
        let moved = |line: ScriptLineId| -> Result<ScriptLineId> {
            let index = positions.get(&line).copied().ok_or_else(|| bad(cmd, "setup refers to a missing line"))?;
            let target =
                index.checked_add_signed(delta).and_then(|index| ids.get(index)).copied().ok_or_else(|| bad(cmd, "setup would move outside the script"))?;
            Ok(target)
        };
        let slate = doc.slates.iter_mut().find(|candidate| candidate.id == slate).ok_or_else(|| bad(cmd, "setup does not exist"))?;
        let thumbnail = slate.thumbnail_line.map(moved).transpose()?;
        for take in &slate.takes {
            moved(take.start_line)?;
            moved(take.end_line)?;
            for line in &take.offscreen_lines {
                moved(*line)?;
            }
            for entry in &take.line_colors {
                moved(entry.line)?;
            }
            for mark in &take.marks {
                moved(mark.line)?;
            }
        }
        for take in &mut slate.takes {
            take.start_line = moved(take.start_line)?;
            take.end_line = moved(take.end_line)?;
            for line in &mut take.offscreen_lines {
                *line = moved(*line)?;
            }
            for entry in &mut take.line_colors {
                entry.line = moved(entry.line)?;
            }
            for mark in &mut take.marks {
                mark.line = moved(mark.line)?;
            }
        }
        slate.thumbnail_line = thumbnail;
        if let Some(x) = x {
            slate.thumbnail_x = Some(x);
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn move_take(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.moveTake";
    let item = item(p, cmd)?;
    let take = ScriptTakeId(id(p, "take", cmd)?);
    let index = s.edit("Reorder Script Candle", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let (slate, index) = doc
            .slates
            .iter_mut()
            .find_map(|slate| {
                let index = slate.takes.iter().position(|candidate| candidate.id == take)?;
                Some((slate, index))
            })
            .ok_or_else(|| bad(cmd, "take does not exist"))?;
        let next = match (p.get("toTake"), p.get("direction")) {
            (Some(_), None) => {
                let target = ScriptTakeId(id(p, "toTake", cmd)?);
                slate.takes.iter().position(|candidate| candidate.id == target).ok_or_else(|| bad(cmd, "target must be in the same setup"))?
            }
            (None, Some(direction)) => {
                let direction = direction.as_i64().filter(|n| matches!(n, -1 | 1)).ok_or_else(|| bad(cmd, "direction must be -1 or 1"))?;
                index
                    .checked_add_signed(direction as isize)
                    .filter(|index| *index < slate.takes.len())
                    .ok_or_else(|| bad(cmd, "take is already at that edge"))?
            }
            _ => return Err(bad(cmd, "provide either toTake or direction")),
        };
        let moved = slate.takes.remove(index);
        slate.takes.insert(next, moved);
        Ok(next)
    })?;
    Ok(json!({"index":index}))
}

fn set_thumbnail_time(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setThumbnailTime";
    let item = item(p, cmd)?;
    let take = ScriptTakeId(id(p, "take", cmd)?);
    let time = p.get("time").and_then(Value::as_i64).filter(|time| *time >= 0).ok_or_else(|| bad(cmd, "time must be nonnegative ticks"))?;
    s.edit("Set Script Thumbnail Frame", |project, _| {
        let take = script_mut(project, item, cmd)?.take_mut(take).ok_or_else(|| bad(cmd, "take does not exist"))?;
        take.thumbnail_time = Some(Tick(time));
        Ok(())
    })?;
    Ok(json!({"time":time}))
}

fn set_tree_outline_color(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setTreeOutlineColor";
    let item = item(p, cmd)?;
    let id = ScriptSlateId(id(p, "slate", cmd)?);
    let color = p.get("color").and_then(Value::as_str).and_then(ScriptColor::from_name).ok_or_else(|| bad(cmd, "color must be a known script color"))?;
    s.edit("Set Tree Outline Color", |project, _| {
        let slate = script_mut(project, item, cmd)?.slates.iter_mut().find(|slate| slate.id == id).ok_or_else(|| bad(cmd, "setup does not exist"))?;
        slate.outline_color = color;
        Ok(())
    })?;
    Ok(Value::Null)
}

fn move_thumbnail(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.moveThumbnail";
    let item = item(p, cmd)?;
    let slate = ScriptSlateId(id(p, "slate", cmd)?);
    let line = ScriptLineId(id(p, "line", cmd)?);
    let x = thumbnail_x(p, cmd)?;
    s.edit("Move Script Thumbnail", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        if doc.line_index(line).is_none() {
            return Err(bad(cmd, "line does not exist"));
        }
        let slate = doc.slates.iter_mut().find(|candidate| candidate.id == slate).ok_or_else(|| bad(cmd, "setup does not exist"))?;
        slate.thumbnail_line = Some(line);
        if let Some(x) = x {
            slate.thumbnail_x = Some(x);
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn insert_line(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.insertLine";
    let item = item(p, cmd)?;
    let after = p.get("after").filter(|v| !v.is_null()).map(|_| id(p, "after", cmd).map(ScriptLineId)).transpose()?;
    let value = text(p, "text", cmd, ScriptDocument::MAX_LINE_BYTES)?.to_owned();
    let created = s.edit("Insert Script Line", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        if doc.lines.len() >= ScriptDocument::MAX_LINES {
            return Err(bad(cmd, "script already has 50,000 lines"));
        }
        let total = doc.text_bytes().ok_or_else(|| bad(cmd, "script text size overflow"))?;
        let extra_separator = usize::from(!doc.lines.is_empty());
        let updated =
            total.checked_add(value.len()).and_then(|bytes| bytes.checked_add(extra_separator)).ok_or_else(|| bad(cmd, "script text size overflow"))?;
        if updated > ScriptDocument::MAX_TEXT_BYTES {
            return Err(bad(cmd, "script text would exceed the 4 MiB limit"));
        }
        let index = match after {
            Some(line) => doc.line_index(line).ok_or_else(|| bad(cmd, "after line does not exist"))?.saturating_add(1),
            None => 0,
        };
        let created = ScriptLineId(doc.alloc_id().map_err(|e| bad(cmd, e))?);
        let element = index.checked_sub(1).and_then(|i| doc.lines[i].element).map(ScriptElement::following);
        doc.lines.insert(
            index,
            ScriptLine { id: created, text: value, element, scene: None, page: None, role: None, target_seconds: None, media: None, shot: false },
        );
        Ok(created)
    })?;
    Ok(json!({"line":created.0}))
}

fn delete_line(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.deleteLine";
    let item = item(p, cmd)?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    s.edit("Delete Script Line", |project, _| {
        if !script_mut(project, item, cmd)?.delete_line(line) {
            return Err(bad(cmd, "line does not exist"));
        }
        remove_linked_broll_clips(project, item, line);
        Ok(())
    })?;
    Ok(Value::Null)
}

fn delete_take(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.deleteTake";
    let item = item(p, cmd)?;
    let take = ScriptTakeId(id(p, "take", cmd)?);
    s.edit("Delete Script Take", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let slate =
            doc.slates.iter_mut().find(|slate| slate.takes.iter().any(|candidate| candidate.id == take)).ok_or_else(|| bad(cmd, "take does not exist"))?;
        slate.takes.retain(|candidate| candidate.id != take);
        if slate.takes.is_empty() {
            let id = slate.id;
            doc.slates.retain(|slate| slate.id != id);
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn delete_slate(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.deleteSlate";
    let item = item(p, cmd)?;
    let slate = ScriptSlateId(id(p, "slate", cmd)?);
    s.edit("Delete Script Setup", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        if !doc.slates.iter().any(|candidate| candidate.id == slate) {
            return Err(bad(cmd, "setup does not exist"));
        }
        doc.slates.retain(|candidate| candidate.id != slate);
        Ok(())
    })?;
    Ok(Value::Null)
}

fn set_label(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setLabel";
    let item = item(p, cmd)?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    let field = |key: &str| -> Result<Option<Option<String>>> {
        match p.get(key) {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(None)),
            Some(v) => v
                .as_str()
                .filter(|v| v.len() <= 256)
                .map(|v| Some(Some(v.to_owned())))
                .ok_or_else(|| bad(cmd, format!("`{key}` must be text of at most 256 bytes or null"))),
        }
    };
    let scene = field("scene")?;
    let page = field("page")?;
    s.edit("Set Script Scene/Page", |project, _| {
        let row = script_mut(project, item, cmd)?.lines.iter_mut().find(|row| row.id == line).ok_or_else(|| bad(cmd, "line does not exist"))?;
        if let Some(value) = scene {
            row.scene = value
        }
        if let Some(value) = page {
            row.page = value
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn set_mode(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setMode";
    let item = item(p, cmd)?;
    let mode = p.get("mode").and_then(Value::as_str).and_then(ScriptMode::from_name).ok_or_else(|| bad(cmd, "need `mode`: `lined` or `socialMedia`"))?;
    s.edit("Set Script Mode", |project, _| {
        script_mut(project, item, cmd)?.mode = mode;
        Ok(())
    })?;
    Ok(json!({"mode": mode.name()}))
}

fn set_role(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setRole";
    let item = item(p, cmd)?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    let end = p.get("endLine").filter(|value| !value.is_null()).map(|_| id(p, "endLine", cmd).map(ScriptLineId)).transpose()?.unwrap_or(line);
    let raw = match p.get("role") {
        None | Some(Value::Null) => None,
        Some(Value::String(role)) => Some(role.as_str()),
        Some(_) => return Err(bad(cmd, "`role` must be text or null")),
    };
    let role = ScriptDocument::clean_role(raw).map_err(|error| bad(cmd, error))?;
    let updated = s.edit("Set Script Line Role", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let (first, last) = doc.line_range(line, end).ok_or_else(|| bad(cmd, "selected lines must exist in script order"))?;
        for row in &mut doc.lines[first..=last] {
            row.role = role.clone();
        }
        Ok(last - first + 1)
    })?;
    Ok(json!({"lines": updated, "role": role}))
}

fn set_line_duration(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setLineDuration";
    let item = item(p, cmd)?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    let end = p.get("endLine").filter(|value| !value.is_null()).map(|_| id(p, "endLine", cmd).map(ScriptLineId)).transpose()?.unwrap_or(line);
    let seconds = match p.get("seconds") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let seconds = value.as_f64().ok_or_else(|| bad(cmd, "`seconds` must be a number or null"))?;
            Some(ScriptDocument::clean_seconds(seconds).map_err(|error| bad(cmd, error))?)
        }
    };
    let updated = s.edit("Set Script Line Target Duration", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let (first, last) = doc.line_range(line, end).ok_or_else(|| bad(cmd, "selected lines must exist in script order"))?;
        for row in &mut doc.lines[first..=last] {
            row.target_seconds = seconds;
        }
        Ok(last - first + 1)
    })?;
    Ok(json!({"lines": updated, "seconds": seconds}))
}

fn set_pacing(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setPacing";
    let item = item(p, cmd)?;
    let default = match p.get("defaultSeconds") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(value) => {
            let seconds = value.as_f64().ok_or_else(|| bad(cmd, "`defaultSeconds` must be a number or null"))?;
            Some(Some(ScriptDocument::clean_seconds(seconds).map_err(|error| bad(cmd, error))?))
        }
    };
    let mut role_updates: Vec<(String, Option<f64>)> = Vec::new();
    match p.get("roleSeconds") {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            for (role, value) in map {
                if ScriptDocument::clean_role(Some(role)).map_err(|error| bad(cmd, error))?.as_deref() != Some(role.as_str()) {
                    return Err(bad(cmd, format!("invalid role `{role}`")));
                }
                let seconds = match value {
                    Value::Null => None,
                    value => {
                        let seconds = value.as_f64().ok_or_else(|| bad(cmd, format!("role `{role}` duration must be a number or null")))?;
                        Some(ScriptDocument::clean_seconds(seconds).map_err(|error| bad(cmd, error))?)
                    }
                };
                role_updates.push((role.clone(), seconds));
            }
        }
        Some(_) => return Err(bad(cmd, "`roleSeconds` must be an object mapping roles to seconds or null")),
    }
    let summary = s.edit("Set Script Pacing", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        if let Some(default) = default {
            doc.default_duration_seconds = default.unwrap_or(5.0);
        }
        for (role, seconds) in role_updates {
            match seconds {
                Some(seconds) => {
                    doc.role_durations.insert(role, seconds);
                }
                None => {
                    doc.role_durations.remove(&role);
                }
            }
        }
        Ok(json!({"defaultSeconds": doc.default_duration_seconds, "roleSeconds": doc.role_durations, "totalSeconds": doc.total_seconds()}))
    })?;
    Ok(summary)
}

fn optional_ticks(p: &Value, key: &str, cmd: &str) -> Result<Option<Tick>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let ticks = value.as_i64().ok_or_else(|| bad(cmd, format!("`{key}` must be an integer tick count or null")))?;
            if ticks < 0 {
                return Err(bad(cmd, format!("`{key}` must not be negative")));
            }
            Ok(Some(Tick(ticks)))
        }
    }
}

fn link_media(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.linkMedia";
    let item = item(p, cmd)?;
    let line_id = ScriptLineId(id(p, "line", cmd)?);
    let source = ItemId(id(p, "source", cmd)?);
    let source_in = optional_ticks(p, "sourceIn", cmd)?;
    let duration = optional_ticks(p, "duration", cmd)?;
    if duration.is_some_and(|duration| duration <= Tick::ZERO) {
        return Err(bad(cmd, "`duration` must be a positive tick count"));
    }
    let (source_name, identity) = allowed_source(&s.project, source, cmd)?;
    let view = crate::clip_ops::source_view(s, source).ok_or_else(|| bad(cmd, "source cannot be viewed as media"))?;
    if source_in.is_some_and(|time| !view.contains(time)) {
        return Err(bad(cmd, "`sourceIn` is outside the linked media"));
    }
    s.edit("Link Script Media", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let row = doc.lines.iter_mut().find(|row| row.id == line_id).ok_or_else(|| bad(cmd, "line does not exist"))?;
        row.media = Some(ScriptMediaLink { source: Some(source), source_name: source_name.clone(), source_in, duration, source_identity: identity });
        Ok(())
    })?;
    Ok(json!({"line": line_id.0, "source": source.0, "name": source_name}))
}

fn unlink_media(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.unlinkMedia";
    let item = item(p, cmd)?;
    let line_id = ScriptLineId(id(p, "line", cmd)?);
    s.edit("Unlink Script Media", |project, _| {
        let row = script_mut(project, item, cmd)?.lines.iter_mut().find(|row| row.id == line_id).ok_or_else(|| bad(cmd, "line does not exist"))?;
        if row.media.take().is_none() {
            return Err(bad(cmd, "line has no linked media"));
        }
        Ok(())
    })?;
    Ok(json!({"line": line_id.0}))
}

fn link_plan_status(project: &Project, link: &ScriptMediaLink, cmd: &str) -> &'static str {
    if link.source.is_some_and(|source| allowed_source(project, source, cmd).is_ok()) { "linked" } else { "missing" }
}

fn build_shooting_plan(s: &Session, item_id: ItemId, cmd: &str) -> Result<Value> {
    let it = s.project.item(item_id).ok_or_else(|| bad(cmd, "item does not exist"))?;
    let doc = it.as_script().ok_or_else(|| bad(cmd, "item is not a Script"))?;
    let name = it.name.clone();
    let mut lines = Vec::new();
    let (mut cursor, mut broll, mut broll_linked, mut linked, mut missing, mut unlinked, mut shot, mut broll_shot) =
        (0.0_f64, 0_u64, 0_u64, 0_u64, 0_u64, 0_u64, 0_u64, 0_u64);
    for line in doc.lines.iter().filter(|line| !line.text.trim().is_empty()) {
        let seconds = doc.line_seconds(line);
        let start = cursor;
        cursor += seconds;
        let is_broll = line.role.as_deref().is_some_and(|role| role.eq_ignore_ascii_case("B-roll"));
        let status = match &line.media {
            None => {
                unlinked += 1;
                "unlinked"
            }
            Some(link) => {
                let status = link_plan_status(&s.project, link, cmd);
                if status == "linked" {
                    linked += 1;
                } else {
                    missing += 1;
                }
                status
            }
        };
        if is_broll {
            broll += 1;
            if status == "linked" {
                broll_linked += 1;
            }
        }
        if line.shot {
            shot += 1;
            if is_broll {
                broll_shot += 1;
            }
        }
        let mut entry = json!({
            "line": line.id.0,
            "role": line.role.as_deref(),
            "text": line.text.trim(),
            "startSeconds": start,
            "endSeconds": cursor,
            "seconds": seconds,
            "isBroll": is_broll,
            "status": status,
            "shot": line.shot,
        });
        if let Some(link) = &line.media {
            entry["sourceName"] = json!(link.source_name);
            if let Some(source) = link.source {
                entry["source"] = json!(source.0);
            }
            if let Some(source_in) = link.source_in {
                entry["sourceIn"] = json!(source_in.0);
            }
            if let Some(duration) = link.duration {
                entry["duration"] = json!(duration.0);
            }
        }
        lines.push(entry);
    }
    Ok(json!({
        "item": item_id.0,
        "name": name,
        "mode": doc.mode.name(),
        "totalSeconds": cursor,
        "counts": {
            "lines": lines.len(),
            "broll": broll,
            "linked": linked,
            "brollLinked": broll_linked,
            "missing": missing,
            "unlinked": unlinked,
            "shot": shot,
            "brollShot": broll_shot,
        },
        "lines": lines,
    }))
}

fn shooting_plan(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.shootingPlan";
    build_shooting_plan(s, item(p, cmd)?, cmd)
}

fn set_shot(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setShot";
    let item_id = item(p, cmd)?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    let end = p.get("endLine").filter(|value| !value.is_null()).map(|_| id(p, "endLine", cmd).map(ScriptLineId)).transpose()?.unwrap_or(line);
    let shot = match p.get("shot") {
        Some(Value::Bool(shot)) => *shot,
        _ => return Err(bad(cmd, "`shot` must be a boolean")),
    };
    let updated = s.edit("Set Script Line Shot", |project, _| {
        let doc = script_mut(project, item_id, cmd)?;
        let (first, last) = doc.line_range(line, end).ok_or_else(|| bad(cmd, "selected lines must exist in script order"))?;
        for row in &mut doc.lines[first..=last] {
            row.shot = shot;
        }
        Ok(last - first + 1)
    })?;
    Ok(json!({"lines": updated, "shot": shot}))
}

const SUGGESTION_STOP_WORDS: &[&str] = &[
    "a", "an", "and", "the", "of", "to", "in", "on", "for", "with", "at", "by", "or", "is", "it", "de", "la", "le", "les", "des", "du", "un", "une", "et",
    "pour", "dans", "sur", "avec", "au", "aux", "en", "se", "sa", "son", "ses", "ce", "cette", "ces",
];

fn suggestion_stem(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|ch| ch.is_ascii_alphanumeric()) => stem,
        _ => name,
    }
}

fn suggestion_tokens(text: &str) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let mut current = String::new();
    let mut push = |token: &mut String| {
        if token.chars().count() >= 2 && !SUGGESTION_STOP_WORDS.contains(&token.as_str()) && !token.chars().all(|ch| ch.is_ascii_digit()) {
            tokens.insert(token.clone());
        }
        token.clear();
    };
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            push(&mut current);
        }
    }
    if !current.is_empty() {
        push(&mut current);
    }
    tokens
}

fn item_suggestion_tokens(item: &filmcraft_project::ProjectItem) -> BTreeSet<String> {
    let mut tokens = suggestion_tokens(suggestion_stem(&item.name));
    for value in item.metadata.values() {
        tokens.extend(suggestion_tokens(value));
    }
    tokens
}

fn item_suggestion_search(item: &filmcraft_project::ProjectItem) -> String {
    let mut text = suggestion_stem(&item.name).to_lowercase();
    for value in item.metadata.values() {
        text.push(' ');
        text.push_str(&value.to_lowercase());
    }
    text
}

fn is_broll_role(role: Option<&str>) -> bool {
    role.is_some_and(|role| role.eq_ignore_ascii_case("B-roll"))
}

fn suggest_media(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.suggestMedia";
    let item_id = item(p, cmd)?;
    let doc = script(&s.project, item_id, cmd)?.clone();
    let line_filter = p.get("line").filter(|value| !value.is_null()).map(|_| id(p, "line", cmd).map(ScriptLineId)).transpose()?;
    let limit = match p.get("limit").filter(|value| !value.is_null()) {
        None => 5usize,
        Some(value) => {
            let limit = value.as_u64().ok_or_else(|| bad(cmd, "`limit` must be a number between 1 and 20"))?;
            if !(1..=20).contains(&limit) {
                return Err(bad(cmd, "`limit` must be between 1 and 20"));
            }
            limit as usize
        }
    };
    let eligible: Vec<&ScriptLine> = if let Some(line) = line_filter {
        vec![doc.lines.iter().find(|row| row.id == line).ok_or_else(|| bad(cmd, "line does not exist"))?]
    } else {
        doc.lines.iter().filter(|row| !row.text.trim().is_empty() && is_broll_role(row.role.as_deref()) && row.media.is_none()).collect()
    };
    let linked_sources: BTreeSet<ItemId> = doc.lines.iter().filter_map(|row| row.media.as_ref()).filter_map(|link| link.source).collect();
    let mut linked_tokens = BTreeSet::new();
    for link in doc.lines.iter().filter_map(|row| row.media.as_ref()) {
        if let Some(source) = link.source
            && let Some(source_item) = s.project.item(source)
        {
            linked_tokens.extend(item_suggestion_tokens(source_item));
        } else {
            linked_tokens.extend(suggestion_tokens(suggestion_stem(&link.source_name)));
        }
    }
    let candidates: Vec<(&filmcraft_project::ProjectItem, BTreeSet<String>, String)> = s
        .project
        .items
        .values()
        .filter(|candidate| {
            allowed_source(&s.project, candidate.id, cmd).is_ok()
                && !linked_sources.contains(&candidate.id)
                && !candidate.as_media().is_some_and(|media| media.offline)
        })
        .map(|candidate| (candidate, item_suggestion_tokens(candidate), item_suggestion_search(candidate)))
        .collect();
    let mut suggestions = Vec::with_capacity(eligible.len());
    let mut count = 0u64;
    for row in eligible {
        let text_tokens = suggestion_tokens(&row.text);
        let role_lower = row.role.as_deref().map(str::to_lowercase);
        let mut candidates_json = Vec::new();
        for (candidate, tokens, search) in &candidates {
            let text_hits: Vec<String> = text_tokens.intersection(tokens).cloned().collect();
            if text_hits.is_empty() {
                continue;
            }
            let linked_hits: Vec<String> = linked_tokens.intersection(tokens).filter(|token| !text_tokens.contains(*token)).cloned().collect();
            let role_match = role_lower.as_deref().is_some_and(|role| search.contains(role));
            let score = 3 * text_hits.len() + linked_hits.len() + usize::from(role_match);
            let mut reasons = Vec::new();
            if !text_hits.is_empty() {
                reasons.push(format!("Matches line text: {}", text_hits.join(", ")));
            }
            if !linked_hits.is_empty() {
                reasons.push(format!("Related to linked media: {}", linked_hits.join(", ")));
            }
            if role_match && let Some(role) = &row.role {
                reasons.push(format!("Matches role: {role}"));
            }
            candidates_json.push(json!({
                "item": candidate.id.0,
                "name": candidate.name,
                "score": score,
                "reasons": reasons,
            }));
        }
        candidates_json.sort_by(|a, b| {
            b["score"]
                .as_u64()
                .cmp(&a["score"].as_u64())
                .then_with(|| a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase()))
                .then_with(|| a["item"].as_u64().cmp(&b["item"].as_u64()))
        });
        candidates_json.truncate(limit);
        count += candidates_json.len() as u64;
        suggestions.push(json!({
            "line": row.id.0,
            "role": row.role,
            "text": row.text.trim(),
            "candidates": candidates_json,
        }));
    }
    Ok(json!({
        "item": item_id.0,
        "lineCount": suggestions.len(),
        "count": count,
        "suggestions": suggestions,
    }))
}

fn plan_media_label(entry: &Value) -> String {
    let name = entry["sourceName"].as_str().unwrap_or("");
    match entry["status"].as_str().unwrap_or("unlinked") {
        "linked" => format!("Media: {name}"),
        "missing" => format!("Missing media: {name}"),
        _ => "No linked media".to_owned(),
    }
}

fn plan_text_entry(entry: &Value, prefix: &str) -> String {
    let check = if entry["shot"].as_bool() == Some(true) { "x" } else { " " };
    let start = entry["startSeconds"].as_f64().unwrap_or(0.0);
    let end = entry["endSeconds"].as_f64().unwrap_or(0.0);
    let seconds = entry["seconds"].as_f64().unwrap_or(0.0);
    let role = entry["role"].as_str().filter(|role| !role.is_empty()).map(|role| format!("{role}: ")).unwrap_or_default();
    let text = entry["text"].as_str().unwrap_or("");
    format!("{prefix}[{check}] {start:.1}–{end:.1} s · {role}{text} · {} ({seconds:.1} s)", plan_media_label(entry))
}

fn shooting_plan_text(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.shootingPlanText";
    let item_id = item(p, cmd)?;
    let format = match p.get("format").filter(|value| !value.is_null()) {
        None => "text",
        Some(value) => match value.as_str() {
            Some("text") => "text",
            Some("markdown") => "markdown",
            _ => return Err(bad(cmd, "`format` must be `text` or `markdown`")),
        },
    };
    let plan = build_shooting_plan(s, item_id, cmd)?;
    let name = plan["name"].as_str().unwrap_or("Script");
    let counts = &plan["counts"];
    let count = |key: &str| counts[key].as_u64().unwrap_or(0);
    let total = plan["totalSeconds"].as_f64().unwrap_or(0.0);
    let summary = format!("Lines: {} · B-roll: {} · Shot: {}/{} · Total: {total:.1} s", count("lines"), count("broll"), count("shot"), count("lines"),);
    let mut text = if format == "markdown" { format!("# {name} — Shooting plan\n\n{summary}\n\n") } else { format!("{name} — Shooting plan\n{summary}\n") };
    let prefix = if format == "markdown" { "- " } else { "" };
    for entry in plan["lines"].as_array().into_iter().flatten() {
        text.push_str(&plan_text_entry(entry, prefix));
        text.push('\n');
    }
    Ok(json!({
        "item": item_id.0,
        "name": plan["name"],
        "format": format,
        "text": text,
        "lines": plan["lines"],
        "counts": plan["counts"],
        "totalSeconds": plan["totalSeconds"],
    }))
}

enum TrackPlan {
    Use(TrackId),
    Create(&'static str),
}

fn media_track_plan(project: &Project, sequence: ItemId, value: Option<&Value>, video: bool, default_name: &'static str, cmd: &str) -> Result<TrackPlan> {
    let seq = project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?;
    let (tracks, kind, key) = if video { (&seq.video_tracks, "video", "track") } else { (&seq.audio_tracks, "audio", "audioTrack") };
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(match tracks.iter().find(|track| track.name == default_name) {
            Some(track) => TrackPlan::Use(track.id),
            None => TrackPlan::Create(default_name),
        });
    };
    if let Some(name) = value.as_str() {
        if name.eq_ignore_ascii_case("new") {
            return Ok(TrackPlan::Create(default_name));
        }
        let trimmed = name.trim();
        if let Some(track) = tracks.iter().find(|track| track.name == trimmed) {
            return Ok(TrackPlan::Use(track.id));
        }
        let letter = if video { 'V' } else { 'A' };
        if let Some(rest) = trimmed.to_ascii_uppercase().strip_prefix(letter).map(str::to_owned)
            && let Ok(index) = rest.parse::<usize>()
            && let Some(track) = index.checked_sub(1).and_then(|index| tracks.get(index))
        {
            return Ok(TrackPlan::Use(track.id));
        }
        return Err(bad(cmd, format!("no {kind} track `{name}` in this sequence")));
    }
    if let Some(id) = value.as_u64().map(TrackId).filter(|id| tracks.iter().any(|track| track.id == *id)) {
        return Ok(TrackPlan::Use(id));
    }
    Err(bad(cmd, format!("`{key}` must name a {kind} track id, Vn/An, a track name or \"new\"")))
}

fn unique_track_name(tracks: &[Track], base: &str) -> String {
    if !tracks.iter().any(|track| track.name == base) {
        return base.to_owned();
    }
    (2..).map(|n| format!("{base} {n}")).find(|name| !tracks.iter().any(|track| track.name == *name)).unwrap_or_else(|| base.to_owned())
}

fn ensure_media_track(s: &mut Session, sequence: ItemId, plan: &TrackPlan, video: bool, cmd: &str) -> Result<TrackId> {
    let base = match plan {
        TrackPlan::Use(id) => return Ok(*id),
        TrackPlan::Create(base) => *base,
    };
    let kind = if video { TrackKind::Video } else { TrackKind::Audio };
    s.edit("Create B-roll Track", |project, _| {
        let id = TrackId(project.alloc_id());
        let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
        let tracks = if video { &mut seq.video_tracks } else { &mut seq.audio_tracks };
        if tracks.len() >= crate::sequence_tools::MAX_TRACKS {
            return Err(bad(cmd, "the sequence has the maximum number of tracks"));
        }
        let name = unique_track_name(tracks, base);
        tracks.push(Track::new(id, kind, name));
        Ok(id)
    })
}

fn lines_param(p: &Value, cmd: &str) -> Result<Option<BTreeSet<ScriptLineId>>> {
    let Some(value) = p.get("lines").filter(|value| !value.is_null()) else { return Ok(None) };
    let list = value.as_array().ok_or_else(|| bad(cmd, "`lines` must be a list of script line ids"))?;
    if list.is_empty() {
        return Err(bad(cmd, "`lines` must list at least one script line"));
    }
    let mut lines = BTreeSet::new();
    for value in list {
        let id = value.as_u64().filter(|id| *id > 0).ok_or_else(|| bad(cmd, "`lines` must be a list of positive script line ids"))?;
        lines.insert(ScriptLineId(id));
    }
    Ok(Some(lines))
}

struct BrollOptions {
    video: bool,
    audio: bool,
}

#[derive(Clone)]
struct BrollInsert {
    line: ScriptLineId,
    source: ItemId,
    name: String,
    source_in: Tick,
    at: Tick,
    duration: Tick,
    want_video: bool,
    want_audio: bool,
    short: bool,
}

enum BrollOutcome {
    Insert(BrollInsert),
    Missing,
    Skipped,
}

fn plan_broll_line(s: &Session, link: &ScriptMediaLink, row: &TimedPlan, options: &BrollOptions, rate: FrameRate, cmd: &str) -> BrollOutcome {
    let Some(source) = link.source else { return BrollOutcome::Missing };
    if allowed_source(&s.project, source, cmd).is_err() {
        return BrollOutcome::Missing;
    }
    let (has_video, has_audio) = s.project.source_streams(source);
    let want_video = options.video && has_video;
    let want_audio = has_audio && (options.audio || !has_video);
    if !want_video && !want_audio {
        return BrollOutcome::Skipped;
    }
    let Some(view) = crate::clip_ops::source_view(s, source) else { return BrollOutcome::Missing };
    let selected = view.selected_range();
    let source_in = link.source_in.unwrap_or(selected.start);
    if !view.contains(source_in) {
        return BrollOutcome::Skipped;
    }
    let limit = crate::media_duration(&s.project, &s.media, source);
    if limit.is_some_and(|end| source_in >= end) {
        return BrollOutcome::Skipped;
    }
    let marked = view.mark_in.is_some() || view.mark_out.is_some() || view.subclip.is_some();
    let requested = match link.duration {
        Some(duration) => duration,
        None if link.source_in.is_none() && marked => selected.duration.max(Tick::ZERO),
        None => row.duration,
    };
    let span = match limit {
        Some(end) => requested.min((end - source_in).max(Tick::ZERO)),
        None => requested,
    };
    let wanted = row.duration.min(span);
    if wanted <= Tick::ZERO {
        return BrollOutcome::Skipped;
    }
    let end = rate.snap_nearest(row.start + wanted);
    let duration = (end - row.start).max(rate.frame_duration());
    let name = s.project.item(source).map_or_else(|| link.source_name.clone(), |item| item.name.clone());
    BrollOutcome::Insert(BrollInsert {
        line: row.line,
        source,
        name,
        source_in,
        at: row.start,
        duration,
        want_video,
        want_audio,
        short: duration < row.duration,
    })
}

#[derive(Default)]
struct InsertCounts {
    requested: usize,
    missing: usize,
    skipped: usize,
}

fn analyze_inserts(
    s: &Session,
    doc: &ScriptDocument,
    rows: &[TimedPlan],
    options: &BrollOptions,
    filter: Option<&BTreeSet<ScriptLineId>>,
    rate: FrameRate,
    cmd: &str,
) -> (Vec<BrollInsert>, InsertCounts) {
    let mut plans = Vec::new();
    let mut counts = InsertCounts { requested: filter.map_or(0, BTreeSet::len), ..InsertCounts::default() };
    let mut handled = BTreeSet::new();
    for row in rows {
        handled.insert(row.line);
        if filter.is_some_and(|set| !set.contains(&row.line)) {
            continue;
        }
        let Some(line) = doc.lines.iter().find(|line| line.id == row.line) else { continue };
        let Some(link) = &line.media else {
            if filter.is_some() {
                counts.skipped += 1;
            }
            continue;
        };
        if filter.is_none() {
            counts.requested += 1;
        }
        match plan_broll_line(s, link, row, options, rate, cmd) {
            BrollOutcome::Insert(plan) => plans.push(plan),
            BrollOutcome::Missing => counts.missing += 1,
            BrollOutcome::Skipped => counts.skipped += 1,
        }
    }
    if let Some(filter) = filter {
        counts.skipped += filter.iter().filter(|line| !handled.contains(*line)).count();
    }
    (plans, counts)
}

fn bool_param(p: &Value, key: &str, default: bool, cmd: &str) -> Result<bool> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(bad(cmd, format!("`{key}` must be a boolean"))),
    }
}

fn insert_media(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.insertMedia";
    let item_id = item(p, cmd)?;
    let doc = script(&s.project, item_id, cmd)?.clone();
    let sequence = sequence_param(s, p, cmd)?;
    let video = bool_param(p, "video", true, cmd)?;
    let audio = bool_param(p, "audio", false, cmd)?;
    if !video && !audio {
        return Err(bad(cmd, "enable `video`, `audio`, or both"));
    }
    let filter = lines_param(p, cmd)?;
    if let Some(lines) = &filter
        && let Some(missing) = lines.iter().find(|line| doc.line_index(**line).is_none())
    {
        return Err(bad(cmd, format!("line {} does not exist", missing.0)));
    }
    let rate = s.project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?.settings.frame_rate;
    let rows = timed_plans(&doc, rate, None);
    if rows.is_empty() {
        return Err(bad(cmd, "the script has no non-empty lines"));
    }
    let options = BrollOptions { video, audio };
    let (plans, counts) = analyze_inserts(s, &doc, &rows, &options, filter.as_ref(), rate, cmd);
    if counts.requested == 0 {
        return Err(bad(cmd, "the script has no linked media to insert"));
    }
    let video_plan = media_track_plan(&s.project, sequence, p.get("track"), true, "B-roll", cmd)?;
    let audio_plan = media_track_plan(&s.project, sequence, p.get("audioTrack"), false, "B-roll Audio", cmd)?;
    let shorter = plans.iter().filter(|plan| plan.short).count();
    if plans.is_empty() {
        return Ok(json!({
            "item": item_id.0,
            "sequence": sequence.0,
            "inserted": 0,
            "missing": counts.missing,
            "skipped": counts.skipped,
            "shorter": 0,
            "clips": [],
            "items": [],
        }));
    }
    let need_video = plans.iter().any(|plan| plan.want_video);
    let need_audio = plans.iter().any(|plan| plan.want_audio);
    let mut items = Vec::with_capacity(plans.len());
    let mut all_ids: Vec<ClipId> = Vec::new();
    let (mut used_video, mut used_audio) = (None, None);
    let previous = s.state.active_sequence;
    let result = s.edit_group("Insert Script Media", |s| {
        s.state.active_sequence = Some(sequence);
        let video_track = if need_video { Some(ensure_media_track(s, sequence, &video_plan, true, cmd)?) } else { None };
        let audio_track = if need_audio { Some(ensure_media_track(s, sequence, &audio_plan, false, cmd)?) } else { None };
        used_video = video_track;
        used_audio = audio_track;
        for plan in &plans {
            let ids = place_item(
                s,
                ItemPlacement {
                    item: plan.source,
                    range: TimeRange::new(plan.source_in, plan.duration),
                    at: plan.at,
                    vdest: if plan.want_video { video_track } else { None },
                    adest: if plan.want_audio { audio_track } else { None },
                    insert: false,
                    label: "Insert Script Media",
                    audio_split: None,
                },
            )?;
            if !ids.is_empty() {
                let link = link_with_stamp(item_id, plan.line, broll_stamp(plan));
                let name = plan.name.clone();
                s.edit("Link Script Media Clips", |project, _| {
                    let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
                    for id in &ids {
                        if let Some((_, clip)) = seq.find_item_mut(*id) {
                            clip.name = name.clone();
                            clip.script = Some(link);
                        }
                    }
                    Ok(())
                })?;
            }
            let clip_ids: Vec<u64> = ids.iter().map(|clip| clip.0).collect();
            all_ids.extend(ids);
            items.push(json!({
                "line": plan.line.0,
                "source": plan.source.0,
                "clip": clip_ids.first().copied(),
                "clips": clip_ids,
                "start": plan.at.0,
                "duration": plan.duration.0,
                "short": plan.short,
            }));
        }
        Ok(())
    });
    s.state.active_sequence = previous;
    result?;
    s.state.selection = all_ids.clone();
    let mut root = json!({
        "item": item_id.0,
        "sequence": sequence.0,
        "inserted": items.len(),
        "missing": counts.missing,
        "skipped": counts.skipped,
        "shorter": shorter,
        "clips": all_ids.iter().map(|clip| clip.0).collect::<Vec<_>>(),
        "items": items,
    });
    if let Some(track) = used_video {
        root["track"] = json!(track.0);
    }
    if let Some(track) = used_audio {
        root["audioTrack"] = json!(track.0);
    }
    Ok(root)
}

struct MediaClipUpdate {
    track: TrackId,
    clip: ClipId,
    plan: BrollInsert,
    changed: bool,
}

#[derive(Default)]
struct MediaSyncDecision {
    updates: Vec<MediaClipUpdate>,
    removes: Vec<(TrackId, ClipId)>,
    adds: Vec<BrollInsert>,
    conflicts: Vec<ScriptConflict>,
    skipped: usize,
    locked: Vec<String>,
    shorter_lines: BTreeSet<ScriptLineId>,
    existing_video_track: Option<TrackId>,
    existing_audio_track: Option<TrackId>,
}

fn sequence_has_script_media(seq: &Sequence, item_id: ItemId) -> bool {
    seq.all_tracks().any(|track| track.items.iter().any(|clip| clip.script.is_some_and(|link| link.script == item_id)))
}

fn note_locked(locked: &mut Vec<String>, name: &str) {
    if !locked.iter().any(|entry| entry == name) {
        locked.push(name.to_owned());
    }
}

fn analyze_media_sync(s: &Session, item_id: ItemId, doc: &ScriptDocument, sequence: ItemId, policy: ConflictPolicy, cmd: &str) -> Result<MediaSyncDecision> {
    let seq = s.project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?;
    let rate = seq.settings.frame_rate;
    let rows = timed_plans(doc, rate, None);
    let (all_plans, _) = analyze_inserts(s, doc, &rows, &BrollOptions { video: true, audio: true }, None, rate, cmd);
    let plans: BTreeMap<ScriptLineId, BrollInsert> = all_plans.iter().cloned().map(|plan| (plan.line, plan)).collect();
    let mut d = MediaSyncDecision::default();
    let (mut has_video, mut has_audio) = (false, false);
    let mut seen_lines = BTreeSet::new();
    for track in seq.all_tracks() {
        let mut touched = false;
        let mut seen_on_track = BTreeSet::new();
        for clip in &track.items {
            let Some(link) = clip.script.filter(|link| link.script == item_id) else { continue };
            match track.kind {
                TrackKind::Video => {
                    has_video = true;
                    if d.existing_video_track.is_none() {
                        d.existing_video_track = Some(track.id);
                    }
                }
                TrackKind::Audio => {
                    has_audio = true;
                    if d.existing_audio_track.is_none() {
                        d.existing_audio_track = Some(track.id);
                    }
                }
            }
            if !seen_on_track.insert(link.line) {
                d.removes.push((track.id, clip.id));
                touched = true;
                continue;
            }
            let Some(plan) = plans.get(&link.line) else {
                d.removes.push((track.id, clip.id));
                touched = true;
                continue;
            };
            seen_lines.insert(link.line);
            if plan.short {
                d.shorter_lines.insert(link.line);
            }
            let expected = broll_stamp(plan);
            let matches_expected = clip.item == plan.source && clip.source_in == plan.source_in && clip.start == plan.at && clip.duration == plan.duration;
            if matches_expected {
                if link.generated != Some(expected) {
                    if link.generated.is_none() {
                        // Untracked but exactly what the script plans: stamp it without counting a change.
                    }
                    d.updates.push(MediaClipUpdate { track: track.id, clip: clip.id, plan: plan.clone(), changed: false });
                    touched = true;
                }
                continue;
            }
            let current_fp = broll_fingerprint(clip.item);
            let conflict = match link.generated {
                None => Some("untracked"),
                Some(stamp) if stamp.fingerprint == current_fp && stamp.start == clip.start && stamp.duration == clip.duration => None,
                Some(_) => Some("edited"),
            };
            if let Some(reason) = conflict {
                d.conflicts.push(ScriptConflict { kind: "broll", id: clip.id.0, line: link.line.0, reason });
                match policy {
                    ConflictPolicy::Skip => d.skipped += 1,
                    ConflictPolicy::Overwrite | ConflictPolicy::Error => {
                        d.updates.push(MediaClipUpdate { track: track.id, clip: clip.id, plan: plan.clone(), changed: true });
                        touched = true;
                    }
                }
            } else {
                d.updates.push(MediaClipUpdate { track: track.id, clip: clip.id, plan: plan.clone(), changed: true });
                touched = true;
            }
        }
        if touched && track.locked {
            note_locked(&mut d.locked, &track.name);
        }
    }
    // Newly linked lines join the existing B-roll tracks using the channels already present.
    let (add_video, add_audio) = (has_video || !has_audio, has_audio);
    for plan in &all_plans {
        if seen_lines.contains(&plan.line) {
            continue;
        }
        let (source_video, source_audio) = s.project.source_streams(plan.source);
        let mut added = plan.clone();
        added.want_video = add_video && source_video;
        added.want_audio = source_audio && (add_audio || !source_video);
        if !added.want_video && !added.want_audio {
            continue;
        }
        if added.short {
            d.shorter_lines.insert(added.line);
        }
        d.adds.push(added);
    }
    if d.adds.iter().any(|plan| plan.want_video)
        && let Some(id) = d.existing_video_track
        && let Some(track) = seq.video_tracks.iter().find(|track| track.id == id)
        && track.locked
    {
        note_locked(&mut d.locked, &track.name);
    }
    if d.adds.iter().any(|plan| plan.want_audio)
        && let Some(id) = d.existing_audio_track
        && let Some(track) = seq.audio_tracks.iter().find(|track| track.id == id)
        && track.locked
    {
        note_locked(&mut d.locked, &track.name);
    }
    Ok(d)
}

fn apply_media_sync(s: &mut Session, item_id: ItemId, sequence: ItemId, decision: &MediaSyncDecision, cmd: &str) -> Result<()> {
    if decision.updates.is_empty() && decision.removes.is_empty() && decision.adds.is_empty() {
        return Ok(());
    }
    let previous = s.state.active_sequence;
    let result = s.edit_group("Sync Script B-roll", |s| {
        if !decision.updates.is_empty() || !decision.removes.is_empty() {
            s.edit("Retime Script B-roll Clips", |project, _| {
                let removed: BTreeSet<ClipId> = decision.removes.iter().map(|(_, id)| *id).collect();
                let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
                let mut touched = BTreeSet::new();
                for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks) {
                    let before = track.items.len();
                    track.items.retain(|clip| !removed.contains(&clip.id));
                    if track.items.len() != before {
                        touched.insert(track.id);
                    }
                }
                for update in &decision.updates {
                    if let Some(track) = seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).find(|track| track.id == update.track)
                        && let Some(clip) = track.items.iter_mut().find(|clip| clip.id == update.clip)
                    {
                        clip.item = update.plan.source;
                        clip.name = update.plan.name.clone();
                        clip.source_in = update.plan.source_in;
                        clip.start = update.plan.at;
                        clip.duration = update.plan.duration;
                        clip.script = Some(link_with_stamp(item_id, update.plan.line, broll_stamp(&update.plan)));
                        touched.insert(track.id);
                    }
                }
                for track_id in touched {
                    if let Some(track) = seq.all_tracks_mut().find(|track| track.id == track_id) {
                        track.sort();
                        track.check().map_err(|error| bad(cmd, error))?;
                    }
                }
                Ok(())
            })?;
        }
        if decision.adds.is_empty() {
            return Ok(());
        }
        let need_video = decision.adds.iter().any(|plan| plan.want_video);
        let need_audio = decision.adds.iter().any(|plan| plan.want_audio);
        let video_plan = if need_video {
            Some(match decision.existing_video_track {
                Some(id) => TrackPlan::Use(id),
                None => TrackPlan::Create("B-roll"),
            })
        } else {
            None
        };
        let audio_plan = if need_audio {
            Some(match decision.existing_audio_track {
                Some(id) => TrackPlan::Use(id),
                None => TrackPlan::Create("B-roll Audio"),
            })
        } else {
            None
        };
        s.state.active_sequence = Some(sequence);
        let video_track = match &video_plan {
            Some(plan) => Some(ensure_media_track(s, sequence, plan, true, cmd)?),
            None => None,
        };
        let audio_track = match &audio_plan {
            Some(plan) => Some(ensure_media_track(s, sequence, plan, false, cmd)?),
            None => None,
        };
        for plan in &decision.adds {
            let end = Tick(plan.at.0.saturating_add(plan.duration.0));
            let seq = s.project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?;
            for (wanted, track_id) in [(plan.want_video, video_track), (plan.want_audio, audio_track)] {
                if let (true, Some(track_id)) = (wanted, track_id)
                    && let Some(track) = seq.all_tracks().find(|track| track.id == track_id)
                    && track.items.iter().any(|clip| clip.start < end && clip.end() > plan.at)
                {
                    return Err(bad(cmd, format!("linked B-roll would overlap another clip on track {}", track.name)));
                }
            }
            let ids = place_item(
                s,
                ItemPlacement {
                    item: plan.source,
                    range: TimeRange::new(plan.source_in, plan.duration),
                    at: plan.at,
                    vdest: if plan.want_video { video_track } else { None },
                    adest: if plan.want_audio { audio_track } else { None },
                    insert: false,
                    label: "Sync Script B-roll",
                    audio_split: None,
                },
            )?;
            if !ids.is_empty() {
                let link = link_with_stamp(item_id, plan.line, broll_stamp(plan));
                let name = plan.name.clone();
                s.edit("Link Script Media Clips", |project, _| {
                    let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
                    for id in &ids {
                        if let Some((_, clip)) = seq.find_item_mut(*id) {
                            clip.name = name.clone();
                            clip.script = Some(link);
                        }
                    }
                    Ok(())
                })?;
            }
        }
        Ok(())
    });
    s.state.active_sequence = previous;
    result
}

fn sync_media(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.syncMedia";
    let item_id = item(p, cmd)?;
    let doc = script(&s.project, item_id, cmd)?.clone();
    let sequence = sequence_param(s, p, cmd)?;
    let policy = ConflictPolicy::parse(p, cmd)?;
    let dry_run = bool_param(p, "dryRun", false, cmd)?;
    let seq = s.project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?;
    if !sequence_has_script_media(seq, item_id) {
        return Err(bad(cmd, "the sequence has no linked B-roll clips for this script; insert linked media first"));
    }
    let decision = analyze_media_sync(s, item_id, &doc, sequence, policy, cmd)?;
    if !dry_run {
        if let Some(name) = decision.locked.first() {
            return Err(bad(cmd, format!("track {name} is locked; unlock it before syncing")));
        }
        if policy == ConflictPolicy::Error && !decision.conflicts.is_empty() {
            return Err(bad(
                cmd,
                format!(
                    "{} linked B-roll clip(s) have manual edits or no change stamp; pass `onConflict`: `overwrite` to replace them or `skip` to keep them",
                    decision.conflicts.len()
                ),
            ));
        }
        apply_media_sync(s, item_id, sequence, &decision, cmd)?;
    }
    let seq = s.project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?;
    let clips: Vec<u64> =
        seq.all_tracks().flat_map(|track| &track.items).filter(|clip| clip.script.is_some_and(|link| link.script == item_id)).map(|clip| clip.id.0).collect();
    let updated = decision.updates.iter().filter(|update| update.changed).count();
    let mut items = Vec::new();
    for update in decision.updates.iter().filter(|update| update.changed) {
        items.push(json!({
            "line": update.plan.line.0,
            "source": update.plan.source.0,
            "clip": update.clip.0,
            "start": update.plan.at.0,
            "duration": update.plan.duration.0,
            "short": update.plan.short,
            "action": "updated",
        }));
    }
    for plan in &decision.adds {
        items.push(json!({
            "line": plan.line.0,
            "source": plan.source.0,
            "start": plan.at.0,
            "duration": plan.duration.0,
            "short": plan.short,
            "action": "added",
        }));
    }
    Ok(json!({
        "item": item_id.0,
        "sequence": sequence.0,
        "dryRun": dry_run,
        "updated": updated,
        "added": decision.adds.len(),
        "removed": decision.removes.len(),
        "skipped": decision.skipped,
        "shorter": decision.shorter_lines.len(),
        "conflicts": decision.conflicts,
        "clips": clips,
        "items": items,
    }))
}

fn remove_linked_broll_clips(project: &mut Project, item_id: ItemId, line: ScriptLineId) {
    let sequences: Vec<ItemId> = project.sequences().map(|item| item.id).collect();
    for sequence in sequences {
        if let Some(seq) = project.sequence_mut(sequence) {
            for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks) {
                track.items.retain(|clip| clip.script.is_none_or(|link| link.script != item_id || link.line != line));
            }
        }
    }
}

fn marker_snippet(text: &str) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(48).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

/// Fingerprint of generated output text, used by [`ScriptOutputStamp`] to tell an untouched
/// generated output from one the user edited by hand.
fn script_text_fingerprint(parts: &[&str]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in parts {
        for byte in part.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn clip_fingerprint(name: &str, text: &str) -> u64 {
    script_text_fingerprint(&[name, text])
}

/// Fingerprint of a B-roll clip's source item; timing is kept in the stamp's start and duration.
fn broll_fingerprint(source: ItemId) -> u64 {
    script_text_fingerprint(&[&source.0.to_string()])
}

fn broll_stamp(plan: &BrollInsert) -> ScriptOutputStamp {
    output_stamp(broll_fingerprint(plan.source), plan.at, plan.duration)
}

fn output_stamp(fingerprint: u64, start: Tick, duration: Tick) -> ScriptOutputStamp {
    ScriptOutputStamp { fingerprint, start, duration }
}

fn link_with_stamp(script: ItemId, line: ScriptLineId, stamp: ScriptOutputStamp) -> ScriptClipLink {
    ScriptClipLink { script, line, generated: Some(stamp) }
}

#[derive(Clone)]
struct MarkerPlan {
    line: ScriptLineId,
    name: String,
    comment: String,
    start: Tick,
    duration: Tick,
}

impl MarkerPlan {
    fn fingerprint(&self) -> u64 {
        script_text_fingerprint(&[&self.name, &self.comment])
    }
}

#[derive(Clone)]
struct TimedPlan {
    line: ScriptLineId,
    text: String,
    start: Tick,
    duration: Tick,
    /// Target duration in seconds, passed to `graphics.newText` when a clip is created.
    seconds: f64,
}

impl TimedPlan {
    fn fingerprint(&self) -> u64 {
        script_text_fingerprint(&[&self.text])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConflictPolicy {
    Overwrite,
    Skip,
    Error,
}

impl ConflictPolicy {
    fn parse(p: &Value, cmd: &str) -> Result<Self> {
        match p.get("onConflict").filter(|value| !value.is_null()) {
            None => Ok(Self::Overwrite),
            Some(value) => match value.as_str() {
                Some("overwrite") => Ok(Self::Overwrite),
                Some("skip") => Ok(Self::Skip),
                Some("error") => Ok(Self::Error),
                _ => Err(bad(cmd, "`onConflict` must be `overwrite`, `skip` or `error`")),
            },
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScriptConflict {
    kind: &'static str,
    id: u64,
    line: u64,
    reason: &'static str,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct KindReport {
    active: bool,
    present: usize,
    missing: usize,
    up_to_date: usize,
    stale: usize,
    edited: usize,
    untracked: usize,
    removed: usize,
    locked_tracks: Vec<String>,
}

#[derive(Clone, Default)]
struct KindCounts {
    updated: usize,
    added: usize,
    removed: usize,
    skipped: usize,
    new_ids: Vec<u64>,
}

impl KindCounts {
    fn report(&self) -> Value {
        let mut out = json!({"updated": self.updated, "added": self.added, "removed": self.removed});
        if self.skipped > 0 {
            out["skipped"] = json!(self.skipped);
        }
        if !self.new_ids.is_empty() {
            out["ids"] = json!(self.new_ids);
        }
        out
    }

    fn merge(&mut self, other: &KindCounts) {
        self.updated += other.updated;
        self.added += other.added;
        self.removed += other.removed;
        self.skipped += other.skipped;
        self.new_ids.extend_from_slice(&other.new_ids);
    }
}

fn paced_rows(doc: &ScriptDocument, override_seconds: Option<f64>) -> Vec<(ScriptLineId, String, Option<String>, f64)> {
    doc.lines
        .iter()
        .filter(|line| !line.text.trim().is_empty())
        .map(|line| (line.id, line.text.trim().to_owned(), line.role.clone(), override_seconds.unwrap_or_else(|| doc.line_seconds(line))))
        .collect()
}

fn optional_seconds_per_line(p: &Value, cmd: &str) -> Result<Option<f64>> {
    match p.get("secondsPerLine") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let seconds = value.as_f64().ok_or_else(|| bad(cmd, "`secondsPerLine` must be a number or null"))?;
            ScriptDocument::clean_seconds(seconds).map(Some).map_err(|error| bad(cmd, error))
        }
    }
}

fn sequence_param(s: &Session, p: &Value, cmd: &str) -> Result<ItemId> {
    let sequence = match p.get("sequence").filter(|value| !value.is_null()) {
        Some(value) => value.as_u64().map(ItemId).ok_or_else(|| bad(cmd, "`sequence` must be an item id"))?,
        None => s.state.active_sequence.ok_or(crate::EngineError::NoSequence)?,
    };
    if s.project.sequence(sequence).is_none() {
        return Err(bad(cmd, "sequence does not exist"));
    }
    Ok(sequence)
}

fn caption_track_param(project: &Project, sequence: ItemId, p: &Value, cmd: &str) -> Result<Option<TrackId>> {
    let Some(seq) = project.sequence(sequence) else { return Err(bad(cmd, "sequence does not exist")) };
    match p.get("track").filter(|value| !value.is_null()) {
        None => Ok(None),
        Some(Value::Number(id)) => {
            let id = TrackId(id.as_u64().filter(|id| *id > 0).ok_or_else(|| bad(cmd, "`track` must be a caption track id or name"))?);
            if seq.caption_track(id).is_none() {
                return Err(bad(cmd, "no such caption track"));
            }
            Ok(Some(id))
        }
        Some(Value::String(name)) => {
            let upper = name.trim().to_ascii_uppercase();
            let index = upper.strip_prefix('C').and_then(|n| n.parse::<usize>().ok()).filter(|n| *n > 0).map(|n| n - 1);
            if let Some(track) = index.and_then(|index| seq.caption_tracks.get(index)) {
                Ok(Some(track.id))
            } else if let Some(track) = seq.caption_tracks.iter().find(|track| track.name == name.trim()) {
                Ok(Some(track.id))
            } else {
                Err(bad(cmd, format!("no such caption track `{name}`")))
            }
        }
        Some(_) => Err(bad(cmd, "`track` must be a caption track id or name")),
    }
}

fn marker_plans(doc: &ScriptDocument, override_seconds: Option<f64>) -> Vec<MarkerPlan> {
    let mut cursor = Tick::ZERO;
    let mut plans = Vec::new();
    for (line, text, role, seconds) in paced_rows(doc, override_seconds) {
        let snippet = marker_snippet(&text);
        let name = match role.as_deref() {
            Some(role) if !role.is_empty() => format!("{role}: {snippet}"),
            _ => snippet,
        };
        let duration = Tick::from_seconds_f64(seconds);
        plans.push(MarkerPlan { line, name, comment: text, start: cursor, duration });
        cursor = Tick(cursor.0.saturating_add(duration.0));
    }
    plans
}

fn timed_plans(doc: &ScriptDocument, rate: FrameRate, override_seconds: Option<f64>) -> Vec<TimedPlan> {
    let frame = rate.frame_duration();
    let mut at = Tick::ZERO;
    let mut plans = Vec::new();
    for (line, text, _, seconds) in paced_rows(doc, override_seconds) {
        let start = rate.snap(at);
        let duration = rate.snap_nearest(Tick::from_seconds_f64(seconds)).max(frame);
        plans.push(TimedPlan { line, text, start, duration, seconds });
        at = start + duration;
    }
    plans
}

fn clip_timed_plans(doc: &ScriptDocument, rate: FrameRate, smart_quotes: bool, override_seconds: Option<f64>) -> Vec<TimedPlan> {
    timed_plans(doc, rate, override_seconds)
        .into_iter()
        .map(|mut plan| {
            if smart_quotes {
                plan.text = crate::settings::smart_quotes(&plan.text);
            }
            plan
        })
        .collect()
}

fn create_captions(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.createCaptions";
    let item = item(p, cmd)?;
    let doc = script(&s.project, item, cmd)?.clone();
    let rows = paced_rows(&doc, optional_seconds_per_line(p, cmd)?);
    if rows.is_empty() {
        return Err(bad(cmd, "the script has no non-empty lines to caption"));
    }
    let sequence = sequence_param(s, p, cmd)?;
    let requested_track = caption_track_param(&s.project, sequence, p, cmd)?;
    let format = match p.get("format").filter(|value| !value.is_null()) {
        None => CaptionFormat::Subtitle,
        Some(value) => value
            .as_str()
            .and_then(|name| {
                if name.eq_ignore_ascii_case("subtitle") || name.eq_ignore_ascii_case("subtitles") || name.eq_ignore_ascii_case("srt") {
                    Some(CaptionFormat::Subtitle)
                } else {
                    CaptionFormat::from_name(name)
                }
            })
            .ok_or_else(|| bad(cmd, "unknown caption `format`"))?,
    };
    let track_name =
        p.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| "Script Captions".into());
    let replace = p.get("replace").and_then(Value::as_bool).unwrap_or(true);
    let total_seconds: f64 = rows.iter().map(|(_, _, _, seconds)| *seconds).sum();
    let (track, caption_ids, created_track, count) = s.edit("Create Captions From Script", |project, state| {
        let rate = project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?.settings.frame_rate;
        let frame = rate.frame_duration();
        let mut next = project.next_id;
        let (track_id, created_track) = match requested_track {
            Some(track) => (track, false),
            None => {
                let existing = project.sequence(sequence).and_then(|seq| seq.caption_tracks.iter().find(|track| track.name == track_name).map(|t| t.id));
                match existing {
                    Some(track) => (track, false),
                    None => {
                        let track = TrackId(next);
                        next += 1;
                        let mut caption_track = CaptionTrack::new(track, track_name.clone(), format);
                        caption_track.language = "en".into();
                        project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?.caption_tracks.insert(0, caption_track);
                        (track, true)
                    }
                }
            }
        };
        let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
        let track = seq.caption_track_mut(track_id).ok_or_else(|| bad(cmd, "no such caption track"))?;
        if replace {
            track.captions.clear();
        }
        let mut at = Tick::ZERO;
        let mut ids = Vec::with_capacity(rows.len());
        for (line_id, text, _, seconds) in &rows {
            let start = rate.snap(at);
            let duration = rate.snap_nearest(Tick::from_seconds_f64(*seconds)).max(frame);
            let id = ClipId(next);
            next += 1;
            let fingerprint = script_text_fingerprint(&[text.as_str()]);
            track.captions.push(Caption {
                id,
                start,
                duration,
                text: text.clone(),
                speaker: None,
                cue_id: None,
                settings: String::new(),
                script: Some(link_with_stamp(item, *line_id, output_stamp(fingerprint, start, duration))),
            });
            ids.push(id);
            at = start + duration;
        }
        track.sort();
        track.check().map_err(|error| bad(cmd, error))?;
        project.next_id = next;
        state.caption_selection = ids.clone();
        Ok((track_id, ids, created_track, rows.len()))
    })?;
    Ok(json!({
        "sequence": sequence.0,
        "track": track.0,
        "captions": count,
        "createdTrack": created_track,
        "totalSeconds": total_seconds,
        "captionIds": caption_ids.iter().map(|id| id.0).collect::<Vec<_>>(),
    }))
}

const MAX_SCRIPT_GENERATED_CLIPS: usize = 1000;

fn generated_clip_text(clip: &filmcraft_project::TrackItem) -> Option<&str> {
    clip.effects.iter().find(|effect| effect.effect == filmcraft_project::graphic::TEXT_LAYER).and_then(|effect| effect.params.get("text")).and_then(|param| {
        match &param.value {
            ParamValue::Text(text) => Some(text.as_str()),
            _ => None,
        }
    })
}

fn clip_current_text(clip: &filmcraft_project::TrackItem) -> &str {
    generated_clip_text(clip).unwrap_or(clip.name.as_str())
}

/// Run `graphics.newText` in `sequence`, restoring the session's active sequence afterwards so a
/// named or multi-sequence script sync does not change the user's open sequence.
fn create_script_text_clip(s: &mut Session, sequence: ItemId, cmd: &str, text: &str, start: Tick, seconds: f64, size: (f64, f64)) -> Result<ClipId> {
    let (width, height) = size;
    let previous = s.state.active_sequence;
    s.state.active_sequence = Some(sequence);
    let made = s.execute(
        "graphics.newText",
        json!({
            "text": text,
            "position": [width * 0.1, height * 0.35],
            "box": [width * 0.8, height * 0.3],
            "size": 64.0,
            "seconds": seconds,
            "time": start.0,
            "newClip": true,
        }),
    );
    s.state.active_sequence = previous;
    let made = made?;
    made["clip"].as_u64().map(ClipId).ok_or_else(|| bad(cmd, "graphics.newText did not return a clip id"))
}

fn create_clips(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.createClips";
    let item_id = item(p, cmd)?;
    let doc = script(&s.project, item_id, cmd)?.clone();
    let rows = paced_rows(&doc, optional_seconds_per_line(p, cmd)?);
    if rows.is_empty() {
        return Err(bad(cmd, "the script has no non-empty lines to turn into clips"));
    }
    if rows.len() > MAX_SCRIPT_GENERATED_CLIPS {
        return Err(bad(cmd, format!("a script can create at most {MAX_SCRIPT_GENERATED_CLIPS} text clips at once")));
    }
    let sequence = sequence_param(s, p, cmd)?;
    let seq = s.project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?;
    let rate = seq.settings.frame_rate;
    let frame = rate.frame_duration();
    let (w, h) = (f64::from(seq.settings.width), f64::from(seq.settings.height));
    let mut plans = Vec::with_capacity(rows.len());
    let mut at = Tick::ZERO;
    for (line_id, text, _, seconds) in &rows {
        let start = rate.snap(at);
        let duration = rate.snap_nearest(Tick::from_seconds_f64(*seconds)).max(frame);
        plans.push((*line_id, text.clone(), start, *seconds));
        at = start + duration;
    }
    let total_seconds: f64 = rows.iter().map(|(_, _, _, seconds)| *seconds).sum();
    let clips = s.edit_group("Create Text Clips From Script", |s| {
        let mut clips = Vec::with_capacity(plans.len());
        for (_, text, start, seconds) in &plans {
            clips.push(create_script_text_clip(s, sequence, cmd, text, *start, *seconds, (w, h))?);
        }
        let links: Vec<(ScriptLineId, ClipId)> = plans.iter().map(|(line, ..)| *line).zip(clips.iter().copied()).collect();
        s.edit("Link Text Clips to Script", |project, _| {
            let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
            for (line, clip) in links {
                if let Some((_, item)) = seq.find_item_mut(clip) {
                    let actual_text = clip_current_text(item).to_owned();
                    let stamp = output_stamp(clip_fingerprint(&item.name, &actual_text), item.start, item.duration);
                    item.graphic.get_or_insert_with(Default::default).script = Some(link_with_stamp(item_id, line, stamp));
                }
            }
            Ok(())
        })?;
        Ok(clips)
    })?;
    s.state.selection = clips.clone();
    s.state.graphic_layers = vec![0];
    Ok(json!({
        "sequence": sequence.0,
        "clips": clips.iter().map(|id| id.0).collect::<Vec<_>>(),
        "count": clips.len(),
        "totalSeconds": total_seconds,
    }))
}

#[derive(Default)]
struct MarkerDecision {
    active: bool,
    adds: Vec<MarkerPlan>,
    updates: Vec<(MarkerId, MarkerPlan, bool)>,
    removes: Vec<MarkerId>,
    skipped: usize,
    conflicts: Vec<ScriptConflict>,
    report: KindReport,
    counts: KindCounts,
}

fn analyze_markers(item_id: ItemId, seq: &Sequence, plans: &[MarkerPlan], policy: ConflictPolicy, create: bool) -> MarkerDecision {
    let mut d = MarkerDecision { active: create, ..Default::default() };
    let by_line: BTreeMap<ScriptLineId, &MarkerPlan> = plans.iter().map(|plan| (plan.line, plan)).collect();
    let mut seen = BTreeSet::new();
    for marker in &seq.markers {
        let Some(link) = marker.script.filter(|link| link.script == item_id) else { continue };
        d.active = true;
        d.report.present += 1;
        let Some(plan) = by_line.get(&link.line).copied() else {
            d.report.removed += 1;
            d.removes.push(marker.id);
            continue;
        };
        if !seen.insert(link.line) {
            d.report.removed += 1;
            d.removes.push(marker.id);
            continue;
        }
        let expected = output_stamp(plan.fingerprint(), plan.start, plan.duration);
        let matches_expected = marker.name == plan.name && marker.comment == plan.comment && marker.start == plan.start && marker.duration == plan.duration;
        if matches_expected {
            if link.generated.is_none() {
                d.report.untracked += 1;
                d.updates.push((marker.id, plan.clone(), false));
            } else {
                d.report.up_to_date += 1;
                if link.generated != Some(expected) {
                    d.updates.push((marker.id, plan.clone(), false));
                }
            }
            continue;
        }
        let current_fp = script_text_fingerprint(&[&marker.name, &marker.comment]);
        let conflict = match link.generated {
            None => Some("untracked"),
            Some(stamp) if stamp.fingerprint == current_fp && stamp.start == marker.start && stamp.duration == marker.duration => None,
            Some(_) => Some("edited"),
        };
        if let Some(reason) = conflict {
            if reason == "edited" {
                d.report.edited += 1;
            } else {
                d.report.untracked += 1;
            }
            d.conflicts.push(ScriptConflict { kind: "marker", id: marker.id.0, line: link.line.0, reason });
            match policy {
                ConflictPolicy::Skip => d.skipped += 1,
                ConflictPolicy::Overwrite | ConflictPolicy::Error => d.updates.push((marker.id, plan.clone(), true)),
            }
        } else {
            d.report.stale += 1;
            d.updates.push((marker.id, plan.clone(), true));
        }
    }
    if d.active {
        for plan in plans {
            if !seen.contains(&plan.line) {
                d.report.missing += 1;
                d.adds.push(plan.clone());
            }
        }
    }
    d.counts.updated = d.updates.iter().filter(|(_, _, changed)| *changed).count();
    d.counts.added = d.adds.len();
    d.counts.removed = d.removes.len();
    d.counts.skipped = d.skipped;
    d
}

fn apply_markers(project: &mut Project, sequence: ItemId, item_id: ItemId, decision: &MarkerDecision) -> Result<()> {
    if decision.adds.is_empty() && decision.updates.is_empty() && decision.removes.is_empty() {
        return Ok(());
    }
    let mut next = project.next_id;
    let removed: BTreeSet<MarkerId> = decision.removes.iter().copied().collect();
    let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
    if !removed.is_empty() {
        seq.markers.retain(|marker| !removed.contains(&marker.id));
    }
    for (id, plan, _) in &decision.updates {
        if let Some(marker) = seq.markers.iter_mut().find(|marker| marker.id == *id) {
            marker.name = plan.name.clone();
            marker.comment = plan.comment.clone();
            marker.start = plan.start;
            marker.duration = plan.duration;
            let stamp = output_stamp(plan.fingerprint(), plan.start, plan.duration);
            marker.script = Some(link_with_stamp(item_id, plan.line, stamp));
        }
    }
    for plan in &decision.adds {
        let id = MarkerId(next);
        next = next.saturating_add(1);
        let stamp = output_stamp(plan.fingerprint(), plan.start, plan.duration);
        seq.markers.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id,
            start: plan.start,
            duration: plan.duration,
            name: plan.name.clone(),
            comment: plan.comment.clone(),
            kind: MarkerKind::Comment,
            color: Label::Green,
            script: Some(link_with_stamp(item_id, plan.line, stamp)),
        });
    }
    seq.markers.sort_by_key(|marker| marker.start);
    project.next_id = next;
    Ok(())
}

#[derive(Default)]
struct CaptionDecision {
    active: bool,
    first_track: Option<TrackId>,
    adds: Vec<TimedPlan>,
    updates: Vec<(TrackId, ClipId, TimedPlan, bool)>,
    removes: Vec<(TrackId, ClipId)>,
    skipped: usize,
    conflicts: Vec<ScriptConflict>,
    report: KindReport,
    counts: KindCounts,
}

fn analyze_captions(item_id: ItemId, seq: &Sequence, plans: &[TimedPlan], policy: ConflictPolicy) -> CaptionDecision {
    let mut d = CaptionDecision::default();
    let by_line: BTreeMap<ScriptLineId, &TimedPlan> = plans.iter().map(|plan| (plan.line, plan)).collect();
    let mut found = BTreeSet::new();
    for track in &seq.caption_tracks {
        let has_generated = track.captions.iter().any(|caption| caption.script.is_some_and(|link| link.script == item_id));
        if !has_generated {
            continue;
        }
        d.active = true;
        if d.first_track.is_none() {
            d.first_track = Some(track.id);
        }
        if track.locked {
            d.report.locked_tracks.push(track.name.clone());
        }
        let mut seen = BTreeSet::new();
        for caption in &track.captions {
            let Some(link) = caption.script.filter(|link| link.script == item_id) else { continue };
            d.report.present += 1;
            let Some(plan) = by_line.get(&link.line).copied() else {
                d.report.removed += 1;
                d.removes.push((track.id, caption.id));
                continue;
            };
            found.insert(link.line);
            if !seen.insert(link.line) {
                d.report.removed += 1;
                d.removes.push((track.id, caption.id));
                continue;
            }
            let expected = output_stamp(plan.fingerprint(), plan.start, plan.duration);
            let matches_expected = caption.text == plan.text && caption.start == plan.start && caption.duration == plan.duration;
            if matches_expected {
                if link.generated.is_none() {
                    d.report.untracked += 1;
                    d.updates.push((track.id, caption.id, plan.clone(), false));
                } else {
                    d.report.up_to_date += 1;
                    if link.generated != Some(expected) {
                        d.updates.push((track.id, caption.id, plan.clone(), false));
                    }
                }
                continue;
            }
            let current_fp = script_text_fingerprint(&[caption.text.as_str()]);
            let conflict = match link.generated {
                None => Some("untracked"),
                Some(stamp) if stamp.fingerprint == current_fp && stamp.start == caption.start && stamp.duration == caption.duration => None,
                Some(_) => Some("edited"),
            };
            if let Some(reason) = conflict {
                if reason == "edited" {
                    d.report.edited += 1;
                } else {
                    d.report.untracked += 1;
                }
                d.conflicts.push(ScriptConflict { kind: "caption", id: caption.id.0, line: link.line.0, reason });
                match policy {
                    ConflictPolicy::Skip => d.skipped += 1,
                    ConflictPolicy::Overwrite | ConflictPolicy::Error => d.updates.push((track.id, caption.id, plan.clone(), true)),
                }
            } else {
                d.report.stale += 1;
                d.updates.push((track.id, caption.id, plan.clone(), true));
            }
        }
    }
    if d.active {
        for plan in plans {
            if !found.contains(&plan.line) {
                d.report.missing += 1;
                d.adds.push(plan.clone());
            }
        }
    }
    d.counts.updated = d.updates.iter().filter(|(_, _, _, changed)| *changed).count();
    d.counts.added = d.adds.len();
    d.counts.removed = d.removes.len();
    d.counts.skipped = d.skipped;
    d
}

fn apply_captions(project: &mut Project, sequence: ItemId, item_id: ItemId, decision: &CaptionDecision, cmd: &str) -> Result<()> {
    if decision.adds.is_empty() && decision.updates.is_empty() && decision.removes.is_empty() {
        return Ok(());
    }
    let mut next = project.next_id;
    let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
    let mut touched = BTreeSet::new();
    for (track_id, caption_id, plan, _) in &decision.updates {
        if let Some(track) = seq.caption_tracks.iter_mut().find(|track| track.id == *track_id)
            && let Some(caption) = track.captions.iter_mut().find(|caption| caption.id == *caption_id)
        {
            caption.text = plan.text.clone();
            caption.start = plan.start;
            caption.duration = plan.duration;
            let stamp = output_stamp(plan.fingerprint(), plan.start, plan.duration);
            caption.script = Some(link_with_stamp(item_id, plan.line, stamp));
            touched.insert(*track_id);
        }
    }
    for (track_id, caption_id) in &decision.removes {
        if let Some(track) = seq.caption_tracks.iter_mut().find(|track| track.id == *track_id) {
            let before = track.captions.len();
            track.captions.retain(|caption| caption.id != *caption_id);
            if track.captions.len() != before {
                touched.insert(*track_id);
            }
        }
    }
    if let Some(track_id) = decision.first_track
        && !decision.adds.is_empty()
        && let Some(track) = seq.caption_tracks.iter_mut().find(|track| track.id == track_id)
    {
        for plan in &decision.adds {
            let id = ClipId(next);
            next = next.saturating_add(1);
            let stamp = output_stamp(plan.fingerprint(), plan.start, plan.duration);
            track.captions.push(Caption {
                id,
                start: plan.start,
                duration: plan.duration,
                text: plan.text.clone(),
                speaker: None,
                cue_id: None,
                settings: String::new(),
                script: Some(link_with_stamp(item_id, plan.line, stamp)),
            });
        }
        touched.insert(track_id);
    }
    for track_id in touched {
        if let Some(track) = seq.caption_tracks.iter_mut().find(|track| track.id == track_id) {
            track.sort();
            track.check().map_err(|error| bad(cmd, error))?;
        }
    }
    project.next_id = next;
    Ok(())
}

#[derive(Default)]
struct ClipDecision {
    active: bool,
    first_track: Option<TrackId>,
    adds: Vec<TimedPlan>,
    updates: Vec<(TrackId, ClipId, TimedPlan, bool)>,
    removes: Vec<(TrackId, ClipId)>,
    skipped: usize,
    conflicts: Vec<ScriptConflict>,
    report: KindReport,
    counts: KindCounts,
}

fn analyze_clips(item_id: ItemId, seq: &Sequence, plans: &[TimedPlan], policy: ConflictPolicy) -> ClipDecision {
    let mut d = ClipDecision::default();
    let by_line: BTreeMap<ScriptLineId, &TimedPlan> = plans.iter().map(|plan| (plan.line, plan)).collect();
    let mut found = BTreeSet::new();
    for track in &seq.video_tracks {
        let has_generated = track.items.iter().any(|clip| clip.graphic.as_ref().and_then(|meta| meta.script).is_some_and(|link| link.script == item_id));
        if !has_generated {
            continue;
        }
        d.active = true;
        if d.first_track.is_none() {
            d.first_track = Some(track.id);
        }
        if track.locked {
            d.report.locked_tracks.push(track.name.clone());
        }
        let mut seen = BTreeSet::new();
        for clip in &track.items {
            let Some(link) = clip.graphic.as_ref().and_then(|meta| meta.script).filter(|link| link.script == item_id) else { continue };
            d.report.present += 1;
            let Some(plan) = by_line.get(&link.line).copied() else {
                d.report.removed += 1;
                d.removes.push((track.id, clip.id));
                continue;
            };
            found.insert(link.line);
            if !seen.insert(link.line) {
                d.report.removed += 1;
                d.removes.push((track.id, clip.id));
                continue;
            }
            let actual_text = clip_current_text(clip);
            let expected = output_stamp(clip_fingerprint(&plan.text, &plan.text), plan.start, plan.duration);
            let matches_expected = clip.name == plan.text && actual_text == plan.text && clip.start == plan.start && clip.duration == plan.duration;
            if matches_expected {
                if link.generated.is_none() {
                    d.report.untracked += 1;
                    d.updates.push((track.id, clip.id, plan.clone(), false));
                } else {
                    d.report.up_to_date += 1;
                    if link.generated != Some(expected) {
                        d.updates.push((track.id, clip.id, plan.clone(), false));
                    }
                }
                continue;
            }
            let current_fp = clip_fingerprint(&clip.name, actual_text);
            let conflict = match link.generated {
                None => Some("untracked"),
                Some(stamp) if stamp.fingerprint == current_fp && stamp.start == clip.start && stamp.duration == clip.duration => None,
                Some(_) => Some("edited"),
            };
            if let Some(reason) = conflict {
                if reason == "edited" {
                    d.report.edited += 1;
                } else {
                    d.report.untracked += 1;
                }
                d.conflicts.push(ScriptConflict { kind: "clip", id: clip.id.0, line: link.line.0, reason });
                match policy {
                    ConflictPolicy::Skip => d.skipped += 1,
                    ConflictPolicy::Overwrite | ConflictPolicy::Error => d.updates.push((track.id, clip.id, plan.clone(), true)),
                }
            } else {
                d.report.stale += 1;
                d.updates.push((track.id, clip.id, plan.clone(), true));
            }
        }
    }
    if d.active {
        for plan in plans {
            if !found.contains(&plan.line) {
                d.report.missing += 1;
                d.adds.push(plan.clone());
            }
        }
    }
    d.counts.updated = d.updates.iter().filter(|(_, _, _, changed)| *changed).count();
    d.counts.added = d.adds.len();
    d.counts.removed = d.removes.len();
    d.counts.skipped = d.skipped;
    d
}

/// Replace the text of a generated graphic clip while keeping its char styles and other design.
fn set_generated_clip_text(clip: &mut filmcraft_project::TrackItem, text: &str) {
    clip.name = text.to_owned();
    if let Some(effect) = clip.effects.iter_mut().find(|effect| effect.effect == filmcraft_project::graphic::TEXT_LAYER)
        && let Some(param) = effect.params.get_mut("text")
    {
        let old = match &param.value {
            ParamValue::Text(old) => old.clone(),
            _ => String::new(),
        };
        if old != text {
            if let Some(layer) = effect.layer.as_mut() {
                layer.runs = filmcraft_project::graphic_design::adjust_runs(&old, text, &layer.runs);
            }
            let value = ParamValue::Text(text.to_owned());
            param.value = value.clone();
            for key in &mut param.keyframes {
                if matches!(key.value, ParamValue::Text(_)) {
                    key.value = value.clone();
                }
            }
        }
    }
}

fn apply_clip_edits(project: &mut Project, sequence: ItemId, item_id: ItemId, decision: &ClipDecision, cmd: &str) -> Result<()> {
    if decision.updates.is_empty() && decision.removes.is_empty() {
        return Ok(());
    }
    let seq = project.sequence_mut(sequence).ok_or(crate::EngineError::NoSequence)?;
    let mut touched = BTreeSet::new();
    for (track_id, clip_id, plan, _) in &decision.updates {
        if let Some(track) = seq.video_tracks.iter_mut().find(|track| track.id == *track_id)
            && let Some(clip) = track.items.iter_mut().find(|clip| clip.id == *clip_id)
        {
            clip.start = plan.start;
            clip.duration = plan.duration;
            set_generated_clip_text(clip, &plan.text);
            let stamp = output_stamp(clip_fingerprint(&plan.text, &plan.text), plan.start, plan.duration);
            clip.graphic.get_or_insert_with(Default::default).script = Some(link_with_stamp(item_id, plan.line, stamp));
            touched.insert(*track_id);
        }
    }
    for (track_id, clip_id) in &decision.removes {
        if let Some(track) = seq.video_tracks.iter_mut().find(|track| track.id == *track_id) {
            let before = track.items.len();
            track.items.retain(|clip| clip.id != *clip_id);
            if track.items.len() != before {
                touched.insert(*track_id);
            }
        }
    }
    for track_id in touched {
        if let Some(track) = seq.video_tracks.iter_mut().find(|track| track.id == track_id) {
            track.sort();
            track.check().map_err(|error| bad(cmd, error))?;
        }
    }
    Ok(())
}

struct SequenceAnalysis {
    sequence: ItemId,
    name: String,
    markers: MarkerDecision,
    captions: CaptionDecision,
    clips: ClipDecision,
    conflicts: Vec<ScriptConflict>,
    lines_without_output: Vec<u64>,
    status: &'static str,
    locked: bool,
}

fn analyze_sequence(
    project: &Project,
    item_id: ItemId,
    doc: &ScriptDocument,
    sequence: ItemId,
    policy: ConflictPolicy,
    smart_quotes: bool,
) -> Result<SequenceAnalysis> {
    let item = project.item(sequence).ok_or(crate::EngineError::NoSequence)?;
    let seq = item.as_sequence().ok_or(crate::EngineError::NoSequence)?;
    let rate = seq.settings.frame_rate;
    let expected: Vec<ScriptLineId> = paced_rows(doc, None).into_iter().map(|(line, ..)| line).collect();
    let marker_plans = marker_plans(doc, None);
    let caption_plans = timed_plans(doc, rate, None);
    let clip_plans = clip_timed_plans(doc, rate, smart_quotes, None);
    let markers = analyze_markers(item_id, seq, &marker_plans, policy, false);
    let captions = analyze_captions(item_id, seq, &caption_plans, policy);
    let clips = analyze_clips(item_id, seq, &clip_plans, policy);
    let mut present = BTreeSet::new();
    for marker in &seq.markers {
        if let Some(link) = marker.script.filter(|link| link.script == item_id) {
            present.insert(link.line);
        }
    }
    for caption in seq.caption_tracks.iter().flat_map(|track| &track.captions) {
        if let Some(link) = caption.script.filter(|link| link.script == item_id) {
            present.insert(link.line);
        }
    }
    for clip in seq.video_tracks.iter().flat_map(|track| &track.items) {
        if let Some(link) = clip.graphic.as_ref().and_then(|meta| meta.script).filter(|link| link.script == item_id) {
            present.insert(link.line);
        }
    }
    let lines_without_output: Vec<u64> = expected.iter().filter(|line| !present.contains(line)).map(|line| line.0).collect();
    let mut conflicts = markers.conflicts.clone();
    conflicts.extend(captions.conflicts.iter().cloned());
    conflicts.extend(clips.conflicts.iter().cloned());
    let any_active = markers.active || captions.active || clips.active;
    let pending = [&markers.report, &captions.report, &clips.report]
        .iter()
        .any(|report| report.missing > 0 || report.stale > 0 || report.removed > 0 || report.untracked > 0);
    let status = if !any_active {
        "missing"
    } else if !conflicts.is_empty() {
        "conflict"
    } else if pending {
        "stale"
    } else {
        "upToDate"
    };
    let locked = !markers.report.locked_tracks.is_empty() || !captions.report.locked_tracks.is_empty() || !clips.report.locked_tracks.is_empty();
    Ok(SequenceAnalysis { sequence, name: item.name.clone(), markers, captions, clips, conflicts, lines_without_output, status, locked })
}

fn locked_sync_error(project: &Project, analysis: &SequenceAnalysis) -> Option<String> {
    let seq = project.sequence(analysis.sequence)?;
    for track in &seq.caption_tracks {
        if !track.locked {
            continue;
        }
        let affected = analysis.captions.updates.iter().any(|(track_id, ..)| *track_id == track.id)
            || analysis.captions.removes.iter().any(|(track_id, _)| *track_id == track.id)
            || (analysis.captions.first_track == Some(track.id) && !analysis.captions.adds.is_empty());
        if affected {
            return Some(format!("caption track {} is locked; unlock it before syncing", track.name));
        }
    }
    for track in &seq.video_tracks {
        if !track.locked {
            continue;
        }
        let affected = analysis.clips.updates.iter().any(|(track_id, ..)| *track_id == track.id)
            || analysis.clips.removes.iter().any(|(track_id, _)| *track_id == track.id)
            || (analysis.clips.first_track == Some(track.id) && !analysis.clips.adds.is_empty());
        if affected {
            return Some(format!("video track {} is locked; unlock it before syncing", track.name));
        }
    }
    None
}

fn create_missing_clips(s: &mut Session, item_id: ItemId, analysis: &SequenceAnalysis, cmd: &str) -> Result<Vec<ClipId>> {
    if analysis.clips.adds.is_empty() {
        return Ok(Vec::new());
    }
    let seq = s.project.sequence(analysis.sequence).ok_or(crate::EngineError::NoSequence)?;
    let (w, h) = (f64::from(seq.settings.width), f64::from(seq.settings.height));
    let plans = analysis.clips.adds.clone();
    let mut created = Vec::with_capacity(plans.len());
    for plan in &plans {
        created.push(create_script_text_clip(s, analysis.sequence, cmd, &plan.text, plan.start, plan.seconds, (w, h))?);
    }
    let links: Vec<(ScriptLineId, ClipId)> = plans.iter().map(|plan| plan.line).zip(created.iter().copied()).collect();
    s.edit("Link New Text Clips to Script", |project, _| {
        let seq = project.sequence_mut(analysis.sequence).ok_or(crate::EngineError::NoSequence)?;
        for (line, clip) in links {
            if let Some((_, item)) = seq.find_item_mut(clip) {
                let actual_text = clip_current_text(item).to_owned();
                let stamp = output_stamp(clip_fingerprint(&item.name, &actual_text), item.start, item.duration);
                item.graphic.get_or_insert_with(Default::default).script = Some(link_with_stamp(item_id, line, stamp));
            }
        }
        Ok(())
    })?;
    Ok(created)
}

fn apply_sequence_sync(s: &mut Session, item_id: ItemId, analysis: &SequenceAnalysis, cmd: &str) -> Result<(KindCounts, KindCounts, KindCounts)> {
    let markers = analysis.markers.counts.clone();
    let captions = analysis.captions.counts.clone();
    let mut clips = analysis.clips.counts.clone();
    if !analysis.markers.adds.is_empty() || !analysis.markers.updates.is_empty() || !analysis.markers.removes.is_empty() {
        s.edit("Sync Script Markers", |project, _| apply_markers(project, analysis.sequence, item_id, &analysis.markers))?;
    }
    if !analysis.captions.adds.is_empty() || !analysis.captions.updates.is_empty() || !analysis.captions.removes.is_empty() {
        s.edit("Sync Script Captions", |project, _| apply_captions(project, analysis.sequence, item_id, &analysis.captions, cmd))?;
    }
    if !analysis.clips.updates.is_empty() || !analysis.clips.removes.is_empty() {
        s.edit("Sync Script Text Clips", |project, _| apply_clip_edits(project, analysis.sequence, item_id, &analysis.clips, cmd))?;
    }
    if !analysis.clips.adds.is_empty() {
        let new_ids = create_missing_clips(s, item_id, analysis, cmd)?;
        clips.added = new_ids.len();
        clips.new_ids = new_ids.iter().map(|id| id.0).collect();
    }
    Ok((markers, captions, clips))
}

fn conflict_policy_error(cmd: &str, conflicts: &[ScriptConflict]) -> crate::EngineError {
    bad(
        cmd,
        format!(
            "{} generated output(s) have manual edits or no change stamp; pass `onConflict`: `overwrite` to replace them or `skip` to keep them",
            conflicts.len()
        ),
    )
}

fn targets_all(p: &Value, cmd: &str) -> Result<bool> {
    match p.get("targets").filter(|value| !value.is_null()) {
        None => Ok(false),
        Some(value) => match value.as_str() {
            Some("active") => Ok(false),
            Some("all") => Ok(true),
            _ => Err(bad(cmd, "`targets` must be `active` or `all`")),
        },
    }
}

fn sequence_has_script_output(seq: &Sequence, item_id: ItemId) -> bool {
    seq.markers.iter().any(|marker| marker.script.is_some_and(|link| link.script == item_id))
        || seq.caption_tracks.iter().any(|track| track.captions.iter().any(|caption| caption.script.is_some_and(|link| link.script == item_id)))
        || seq
            .video_tracks
            .iter()
            .any(|track| track.items.iter().any(|clip| clip.graphic.as_ref().and_then(|meta| meta.script).is_some_and(|link| link.script == item_id)))
}

fn target_sequences(s: &Session, p: &Value, item_id: ItemId, cmd: &str, all: bool) -> Result<Vec<ItemId>> {
    if all {
        if p.get("sequence").is_some_and(|value| !value.is_null()) {
            return Err(bad(cmd, "`sequence` cannot be combined with `targets: `all``"));
        }
        Ok(s.project.sequences().filter(|item| item.as_sequence().is_some_and(|seq| sequence_has_script_output(seq, item_id))).map(|item| item.id).collect())
    } else {
        Ok(vec![sequence_param(s, p, cmd)?])
    }
}

fn create_markers(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.createMarkers";
    let item_id = item(p, cmd)?;
    let doc = script(&s.project, item_id, cmd)?.clone();
    let override_seconds = optional_seconds_per_line(p, cmd)?;
    let rows = paced_rows(&doc, override_seconds);
    if rows.is_empty() {
        return Err(bad(cmd, "the script has no non-empty lines to mark"));
    }
    let sequence = sequence_param(s, p, cmd)?;
    let policy = ConflictPolicy::parse(p, cmd)?;
    let plans = marker_plans(&doc, override_seconds);
    let seq = s.project.sequence(sequence).ok_or(crate::EngineError::NoSequence)?;
    let decision = analyze_markers(item_id, seq, &plans, policy, true);
    if policy == ConflictPolicy::Error && !decision.conflicts.is_empty() {
        return Err(conflict_policy_error(cmd, &decision.conflicts));
    }
    let count = plans.len();
    let total_seconds: f64 = rows.iter().map(|(_, _, _, seconds)| *seconds).sum();
    let updated = decision.counts.updated;
    let added = decision.counts.added;
    let removed = decision.counts.removed;
    let skipped = decision.counts.skipped;
    let conflicts = decision.conflicts.clone();
    s.edit("Create Markers From Script", |project, _| apply_markers(project, sequence, item_id, &decision))?;
    Ok(json!({
        "sequence": sequence.0,
        "markers": count,
        "totalSeconds": total_seconds,
        "updated": updated,
        "added": added,
        "removed": removed,
        "skipped": skipped,
        "conflicts": conflicts,
    }))
}

fn sync_generated(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.syncGenerated";
    let item_id = item(p, cmd)?;
    let doc = script(&s.project, item_id, cmd)?.clone();
    let rows = paced_rows(&doc, None);
    if rows.is_empty() {
        return Err(bad(cmd, "the script has no non-empty lines to sync"));
    }
    if rows.len() > MAX_SCRIPT_GENERATED_CLIPS {
        return Err(bad(cmd, format!("a script can generate at most {MAX_SCRIPT_GENERATED_CLIPS} outputs at once")));
    }
    let policy = ConflictPolicy::parse(p, cmd)?;
    let dry_run = p.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let all = targets_all(p, cmd)?;
    let targets = target_sequences(s, p, item_id, cmd, all)?;
    if all && targets.is_empty() {
        return Err(bad(cmd, "no sequence has markers, captions or text clips generated from this script"));
    }
    if !all && !s.project.sequence(targets[0]).is_some_and(|seq| sequence_has_script_output(seq, item_id)) {
        return Err(bad(cmd, "the sequence has no markers, captions or text clips generated from this script"));
    }
    let smart_quotes = s.prefs.graphics.smart_quotes;
    let mut analyses = Vec::with_capacity(targets.len());
    for sequence in &targets {
        analyses.push(analyze_sequence(&s.project, item_id, &doc, *sequence, policy, smart_quotes)?);
    }
    if !dry_run {
        for analysis in &analyses {
            if let Some(error) = locked_sync_error(&s.project, analysis) {
                return Err(bad(cmd, error));
            }
        }
        if policy == ConflictPolicy::Error {
            let conflicts: Vec<ScriptConflict> = analyses.iter().flat_map(|analysis| analysis.conflicts.iter().cloned()).collect();
            if !conflicts.is_empty() {
                return Err(conflict_policy_error(cmd, &conflicts));
            }
        }
    }
    let applied: Vec<(KindCounts, KindCounts, KindCounts)> = if dry_run {
        analyses.iter().map(|analysis| (analysis.markers.counts.clone(), analysis.captions.counts.clone(), analysis.clips.counts.clone())).collect()
    } else {
        s.edit_group("Sync Script Outputs", |s| {
            let mut out = Vec::with_capacity(analyses.len());
            for analysis in &analyses {
                out.push(apply_sequence_sync(s, item_id, analysis, cmd)?);
            }
            Ok(out)
        })?
    };
    let (mut markers_total, mut captions_total, mut clips_total) = (KindCounts::default(), KindCounts::default(), KindCounts::default());
    let mut sequences_json = Vec::with_capacity(analyses.len());
    for (index, analysis) in analyses.iter().enumerate() {
        let (markers, captions, clips) = &applied[index];
        markers_total.merge(markers);
        captions_total.merge(captions);
        clips_total.merge(clips);
        sequences_json.push(json!({
            "sequence": analysis.sequence.0,
            "name": analysis.name,
            "status": analysis.status,
            "markers": markers.report(),
            "captions": captions.report(),
            "clips": clips.report(),
            "conflicts": analysis.conflicts,
        }));
    }
    let conflicts: Vec<&ScriptConflict> = analyses.iter().flat_map(|analysis| analysis.conflicts.iter()).collect();
    let total_seconds: f64 = rows.iter().map(|(_, _, _, seconds)| *seconds).sum();
    let mut root = json!({
        "item": item_id.0,
        "dryRun": dry_run,
        "markers": markers_total.report(),
        "captions": captions_total.report(),
        "clips": clips_total.report(),
        "totalSeconds": total_seconds,
        "conflicts": conflicts,
        "sequences": sequences_json,
    });
    if !all {
        root["sequence"] = json!(analyses[0].sequence.0);
    } else {
        root["targets"] = json!("all");
    }
    Ok(root)
}

fn kind_report_json(report: &KindReport) -> Value {
    json!({
        "active": report.active,
        "present": report.present,
        "missing": report.missing,
        "upToDate": report.up_to_date,
        "stale": report.stale,
        "edited": report.edited,
        "untracked": report.untracked,
        "removed": report.removed,
        "lockedTracks": report.locked_tracks,
    })
}

fn generated_status(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.generatedStatus";
    let item_id = item(p, cmd)?;
    let doc = script(&s.project, item_id, cmd)?.clone();
    let all = targets_all(p, cmd)?;
    let targets = target_sequences(s, p, item_id, cmd, all)?;
    let smart_quotes = s.prefs.graphics.smart_quotes;
    let mut sequences = Vec::with_capacity(targets.len());
    let mut statuses = Vec::with_capacity(targets.len());
    for sequence in &targets {
        let analysis = analyze_sequence(&s.project, item_id, &doc, *sequence, ConflictPolicy::Overwrite, smart_quotes)?;
        statuses.push(analysis.status);
        sequences.push(json!({
            "sequence": analysis.sequence.0,
            "name": analysis.name,
            "status": analysis.status,
            "locked": analysis.locked,
            "markers": kind_report_json(&analysis.markers.report),
            "captions": kind_report_json(&analysis.captions.report),
            "clips": kind_report_json(&analysis.clips.report),
            "conflicts": analysis.conflicts,
            "linesWithoutOutput": analysis.lines_without_output,
        }));
    }
    let overall = if statuses.is_empty() {
        "missing"
    } else if statuses.contains(&"conflict") {
        "conflict"
    } else if statuses.iter().any(|status| *status != "upToDate") {
        if statuses.iter().all(|status| *status == "missing") { "missing" } else { "stale" }
    } else {
        "upToDate"
    };
    let mut root = json!({"item": item_id.0, "status": overall, "sequences": sequences});
    if !all && !targets.is_empty() {
        root["sequence"] = json!(targets[0].0);
    } else if all {
        root["targets"] = json!("all");
    }
    Ok(root)
}

fn add_slate(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.addSlate";
    let item = item(p, cmd)?;
    let name = text(p, "name", cmd, 256)?.to_owned();
    let slate = s.edit("Add Script Slate", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        if doc.slates.len() >= ScriptDocument::MAX_SLATES {
            return Err(bad(cmd, "script already has the maximum number of slates"));
        }
        let slate = ScriptSlateId(doc.alloc_id().map_err(|e| bad(cmd, e))?);
        doc.slates.push(ScriptSlate { id: slate, outline_color: ScriptColor::Default, name, thumbnail_line: None, thumbnail_x: None, takes: Vec::new() });
        Ok(slate)
    })?;
    Ok(json!({"slate":slate.0}))
}

fn thumbnail_x(p: &Value, cmd: &str) -> Result<Option<f32>> {
    p.get("x")
        .map(|value| {
            value
                .as_f64()
                .filter(|x| x.is_finite() && (0.0..=f64::from(ScriptDocument::MAX_THUMBNAIL_X)).contains(x))
                .map(|x| x as f32)
                .ok_or_else(|| bad(cmd, "x must be a finite number within the horizontal canvas bounds"))
        })
        .transpose()
}

fn add_take(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.addTake";
    let item = item(p, cmd)?;
    let source = ItemId(id(p, "source", cmd)?);
    let start = ScriptLineId(id(p, "startLine", cmd)?);
    let end = ScriptLineId(id(p, "endLine", cmd)?);
    let existing_slate = p.get("slate").filter(|v| !v.is_null()).map(|_| id(p, "slate", cmd).map(ScriptSlateId)).transpose()?;
    let x = thumbnail_x(p, cmd)?;
    if existing_slate.is_some() && x.is_some() {
        return Err(bad(cmd, "x places a new setup; omit it when adding a take to an existing setup"));
    }
    let (source_name, identity) = allowed_source(&s.project, source, cmd)?;
    let (slate, take) = s.edit("Add Script Take", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let take_count = doc.slates.iter().try_fold(0usize, |sum, slate| sum.checked_add(slate.takes.len())).ok_or_else(|| bad(cmd, "take count overflow"))?;
        if take_count >= ScriptDocument::MAX_TAKES {
            return Err(bad(cmd, "script already has the maximum number of takes"));
        }
        doc.line_range(start, end).ok_or_else(|| bad(cmd, "startLine and endLine must exist and be in script order"))?;
        let slate = if let Some(slate) = existing_slate {
            if !doc.slates.iter().any(|s| s.id == slate) {
                return Err(bad(cmd, "slate does not exist"));
            }
            slate
        } else {
            if doc.slates.len() >= ScriptDocument::MAX_SLATES {
                return Err(bad(cmd, "script already has the maximum number of slates"));
            }
            let slate = ScriptSlateId(doc.alloc_id().map_err(|e| bad(cmd, e))?);
            doc.slates.push(ScriptSlate {
                id: slate,
                outline_color: ScriptColor::Default,
                name: source_name.clone(),
                thumbnail_line: None,
                thumbnail_x: x,
                takes: Vec::new(),
            });
            slate
        };
        let take = ScriptTakeId(doc.alloc_id().map_err(|e| bad(cmd, e))?);
        let slate_ref = doc.slates.iter_mut().find(|s| s.id == slate).ok_or_else(|| bad(cmd, "slate does not exist"))?;
        slate_ref.takes.push(ScriptTake {
            id: take,
            source: Some(source),
            source_name,
            start_line: start,
            end_line: end,
            thumbnail_time: None,
            color: ScriptColor::Default,
            line_colors: Vec::new(),
            offscreen_lines: Vec::new(),
            marks: Vec::new(),
            source_identity: identity,
        });
        Ok((slate, take))
    })?;
    Ok(json!({"slate":slate.0,"take":take.0}))
}

fn rebind_take(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.rebindTake";
    let item = item(p, cmd)?;
    let take_id = ScriptTakeId(id(p, "take", cmd)?);
    let source = ItemId(id(p, "source", cmd)?);
    let discard = p.get("discardMarks").and_then(Value::as_bool).unwrap_or(false);
    let (source_name, identity) = allowed_source(&s.project, source, cmd)?;
    let stable_without_fingerprint = match s.project.item(source).map(|item| &item.kind) {
        Some(ItemKind::Sequence(sequence)) => sequence.multicam.is_some(),
        Some(ItemKind::Media(media)) => matches!(media.media, MediaRef::Generator(_)),
        Some(ItemKind::Subclip { .. }) => s.project.resolve_media(source).is_some_and(|(_, media, _)| matches!(media.media, MediaRef::Generator(_))),
        _ => false,
    };
    let source_view = crate::clip_ops::source_view(s, source).ok_or_else(|| bad(cmd, "source cannot open in the Source monitor"))?;
    let all_matching = p.get("allMatching").and_then(Value::as_bool).unwrap_or(false);
    let original = script(&s.project, item, cmd)?.take(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
    let (old_source, old_identity) = (original.source, original.source_identity);
    // A deleted source has no Project ID left. Its retained fingerprint still groups
    // matching candles safely; absent identity never falls back to a filename match.
    let targets: Vec<_> = s
        .project
        .items
        .values()
        .filter_map(|entry| entry.as_script().map(|doc| (entry.id, doc)))
        .flat_map(|(id, doc)| doc.slates.iter().flat_map(|slate| &slate.takes).map(move |take| (id, take)))
        .filter(|(id, take)| {
            (*id == item && take.id == take_id)
                || (all_matching
                    && (old_source.is_some_and(|source| take.source == Some(source))
                        || old_identity.is_some_and(|identity| take.source_identity == Some(identity))))
        })
        .map(|(item, take)| (item, take.id))
        .take(ScriptDocument::MAX_TAKES.saturating_add(1))
        .collect();
    if targets.len() > ScriptDocument::MAX_TAKES {
        return Err(bad(cmd, "too many matching candles to reconnect at once"));
    }
    let same_footage = |take: &ScriptTake| {
        take.source_identity.is_some_and(|old| Some(old) == identity)
            || (take.source == Some(source) && take.source_identity.is_none() && identity.is_none() && stable_without_fingerprint)
    };
    // Validate the whole recovery before changing any candle, including hidden marks.
    for (item, take_id) in &targets {
        let take = script(&s.project, *item, cmd)?.take(*take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        if !same_footage(take) && !take.marks.is_empty() && !discard {
            return Err(bad(
                cmd,
                "replacement is not identity-confirmed as the same footage; review it, then retry with `discardMarks:true` to clear old marks",
            ));
        }
        if !discard && take.marks.iter().any(|mark| mark.source_time < source_view.start || mark.source_time >= source_view.end) {
            return Err(bad(cmd, "replacement source span excludes existing marks; review it, then retry with `discardMarks:true` to clear old marks"));
        }
    }
    s.edit("Rebind Script Take", |project, _| {
        for (item, take_id) in &targets {
            let take = script_mut(project, *item, cmd)?.take_mut(*take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
            let same_footage = same_footage(take);
            if discard {
                take.marks.clear();
            }
            if discard || !same_footage {
                take.thumbnail_time = None;
            } else if take.thumbnail_time.is_some_and(|time| time < source_view.start || time >= source_view.end) {
                take.thumbnail_time = Some(source_view.start);
            }
            take.source = Some(source);
            take.source_name = source_name.clone();
            take.source_identity = identity;
        }
        Ok(())
    })?;
    Ok(if all_matching { json!({"rebound":targets.len()}) } else { Value::Null })
}

fn set_coverage(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setCoverage";
    let item = item(p, cmd)?;
    let take_id = ScriptTakeId(id(p, "take", cmd)?);
    let start = ScriptLineId(id(p, "startLine", cmd)?);
    let end = ScriptLineId(id(p, "endLine", cmd)?);
    s.edit("Set Script Take Coverage", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        doc.line_range(start, end).ok_or_else(|| bad(cmd, "startLine and endLine must exist and be in script order"))?;
        let take = doc.take_mut(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        take.start_line = start;
        take.end_line = end;
        Ok(())
    })?;
    Ok(Value::Null)
}

fn set_style(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setTakeStyle";
    let item = item(p, cmd)?;
    let take_id = ScriptTakeId(id(p, "take", cmd)?);
    let color =
        p.get("color").map(|v| v.as_str().and_then(ScriptColor::from_name).ok_or_else(|| bad(cmd, "color must be a known script color"))).transpose()?;
    let line_colors = p
        .get("lineColors")
        .map(|value| -> Result<Vec<ScriptLineColor>> {
            let rows = value.as_array().ok_or_else(|| bad(cmd, "lineColors must be an array"))?;
            if rows.len() > ScriptDocument::MAX_LINES {
                return Err(bad(cmd, "too many colored lines"));
            }
            rows.iter()
                .map(|entry| {
                    let line = ScriptLineId(id(entry, "line", cmd)?);
                    let color = entry
                        .get("color")
                        .and_then(Value::as_str)
                        .and_then(ScriptColor::from_name)
                        .ok_or_else(|| bad(cmd, "line color must be a known script color"))?;
                    Ok(ScriptLineColor { line, color })
                })
                .collect()
        })
        .transpose()?;
    let mut offscreen = p
        .get("offscreenLines")
        .map(|v| -> Result<Vec<ScriptLineId>> {
            let a = v.as_array().ok_or_else(|| bad(cmd, "offscreenLines must be an array of line IDs"))?;
            if a.len() > ScriptDocument::MAX_LINES {
                return Err(bad(cmd, "too many off-screen lines"));
            }
            a.iter().map(|x| x.as_u64().filter(|n| *n > 0).map(ScriptLineId).ok_or_else(|| bad(cmd, "offscreenLines must contain positive line IDs"))).collect()
        })
        .transpose()?;
    if let Some(selected) = offscreen.as_mut() {
        selected.sort_unstable();
        selected.dedup();
    }
    s.edit("Set Script Take Style", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let take = doc.take(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        doc.line_range(take.start_line, take.end_line).ok_or_else(|| bad(cmd, "take coverage is damaged"))?;
        if let Some(ref selected) = offscreen {
            let annotations = doc.annotation_count().ok_or_else(|| bad(cmd, "annotation count overflow"))?;
            let updated = annotations
                .checked_sub(take.offscreen_lines.len())
                .and_then(|n| n.checked_add(selected.len()))
                .ok_or_else(|| bad(cmd, "annotation count overflow"))?;
            if updated > ScriptDocument::MAX_ANNOTATIONS {
                return Err(bad(cmd, "script already has the maximum number of annotations"));
            }
            if selected.iter().any(|line| doc.line_index(*line).is_none()) {
                return Err(bad(cmd, "off-screen line does not exist"));
            }
        }
        if let Some(ref selected) = line_colors {
            let annotations = doc.annotation_count().ok_or_else(|| bad(cmd, "annotation count overflow"))?;
            let updated = annotations
                .checked_sub(take.line_colors.len())
                .and_then(|n| n.checked_add(selected.len()))
                .ok_or_else(|| bad(cmd, "annotation count overflow"))?;
            if updated > ScriptDocument::MAX_ANNOTATIONS {
                return Err(bad(cmd, "script already has the maximum number of annotations"));
            }
            let mut seen = std::collections::BTreeSet::new();
            if selected.iter().any(|entry| !seen.insert(entry.line) || doc.line_index(entry.line).is_none()) {
                return Err(bad(cmd, "colored line is duplicated or does not exist"));
            }
        }
        if let (Some(offscreen), Some(line_colors)) = (&offscreen, &line_colors) {
            let updated = doc
                .annotation_count()
                .and_then(|n| n.checked_sub(take.offscreen_lines.len()))
                .and_then(|n| n.checked_sub(take.line_colors.len()))
                .and_then(|n| n.checked_add(offscreen.len()))
                .and_then(|n| n.checked_add(line_colors.len()))
                .ok_or_else(|| bad(cmd, "annotation count overflow"))?;
            if updated > ScriptDocument::MAX_ANNOTATIONS {
                return Err(bad(cmd, "script already has the maximum number of annotations"));
            }
        }
        let take = doc.take_mut(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        if let Some(color) = color {
            take.color = color;
        }
        if let Some(selected) = offscreen {
            take.offscreen_lines = selected;
        }
        if let Some(selected) = line_colors {
            take.line_colors = selected;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn add_mark(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.addMark";
    let item = item(p, cmd)?;
    let take_id = ScriptTakeId(id(p, "take", cmd)?);
    let line = ScriptLineId(id(p, "line", cmd)?);
    let source_time = p.get("sourceTime").and_then(Value::as_i64).map(Tick).ok_or_else(|| bad(cmd, "need integer `sourceTime` ticks"))?;
    if source_time < Tick::ZERO {
        return Err(bad(cmd, "sourceTime must not be negative"));
    }
    let take = script(&s.project, item, cmd)?.take(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
    let source = take.source.ok_or_else(|| bad(cmd, "take is unlinked"))?;
    let view = crate::clip_ops::source_view(s, source).ok_or_else(|| bad(cmd, "source item is gone"))?;
    if !view.contains(source_time) {
        return Err(bad(cmd, "sourceTime is outside the source monitor span"));
    }
    let mark = s.edit("Add Script Mark", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        if doc.annotation_count().is_none_or(|n| n >= ScriptDocument::MAX_ANNOTATIONS) {
            return Err(bad(cmd, "script already has the maximum number of annotations"));
        }
        let take = doc.take(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        let (a, b) = doc.line_range(take.start_line, take.end_line).ok_or_else(|| bad(cmd, "take coverage is damaged"))?;
        let row = doc.line_index(line).ok_or_else(|| bad(cmd, "line does not exist"))?;
        if !(a..=b).contains(&row) {
            return Err(bad(cmd, "line is outside the take"));
        }
        let mark = ScriptMarkId(doc.alloc_id().map_err(|e| bad(cmd, e))?);
        let take = doc.take_mut(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        take.marks.push(ScriptMark { id: mark, line, source_time });
        Ok(mark)
    })?;
    Ok(json!({"mark":mark.0}))
}

fn set_mark_time(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.setMarkTime";
    let item = item(p, cmd)?;
    let take_id = ScriptTakeId(id(p, "take", cmd)?);
    let mark_id = ScriptMarkId(id(p, "mark", cmd)?);
    let source_time = p.get("sourceTime").and_then(Value::as_i64).map(Tick).ok_or_else(|| bad(cmd, "need integer `sourceTime` ticks"))?;
    if source_time < Tick::ZERO {
        return Err(bad(cmd, "sourceTime must not be negative"));
    }
    let take = script(&s.project, item, cmd)?.take(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
    if !take.marks.iter().any(|mark| mark.id == mark_id) {
        return Err(bad(cmd, "mark does not exist"));
    }
    let source = take.source.ok_or_else(|| bad(cmd, "take is unlinked"))?;
    let view = crate::clip_ops::source_view(s, source).ok_or_else(|| bad(cmd, "source item is gone"))?;
    if !view.contains(source_time) {
        return Err(bad(cmd, "sourceTime is outside the source monitor span"));
    }
    s.edit("Set Script Mark Time", |project, _| {
        let take = script_mut(project, item, cmd)?.take_mut(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        let mark = take.marks.iter_mut().find(|mark| mark.id == mark_id).ok_or_else(|| bad(cmd, "mark does not exist"))?;
        mark.source_time = source_time;
        Ok(())
    })?;
    Ok(Value::Null)
}

fn delete_mark(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.deleteMark";
    let item = item(p, cmd)?;
    let take = ScriptTakeId(id(p, "take", cmd)?);
    let mark = ScriptMarkId(id(p, "mark", cmd)?);
    s.edit("Delete Script Mark", |project, _| {
        let take = script_mut(project, item, cmd)?.take_mut(take).ok_or_else(|| bad(cmd, "take does not exist"))?;
        let before = take.marks.len();
        take.marks.retain(|m| m.id != mark);
        if before == take.marks.len() {
            return Err(bad(cmd, "mark does not exist"));
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

fn move_mark(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.moveMark";
    let item = item(p, cmd)?;
    let take_id = ScriptTakeId(id(p, "take", cmd)?);
    let mark_id = ScriptMarkId(id(p, "mark", cmd)?);
    let line = ScriptLineId(id(p, "line", cmd)?);
    s.edit("Move Script Mark", |project, _| {
        let doc = script_mut(project, item, cmd)?;
        let take = doc.take(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        let (start, end) = doc.line_range(take.start_line, take.end_line).ok_or_else(|| bad(cmd, "take coverage is damaged"))?;
        let row = doc.line_index(line).ok_or_else(|| bad(cmd, "line does not exist"))?;
        if !(start..=end).contains(&row) {
            return Err(bad(cmd, "line is outside the take"));
        }
        let take = doc.take_mut(take_id).ok_or_else(|| bad(cmd, "take does not exist"))?;
        let mark = take.marks.iter_mut().find(|mark| mark.id == mark_id).ok_or_else(|| bad(cmd, "mark does not exist"))?;
        mark.line = line;
        Ok(())
    })?;
    Ok(Value::Null)
}

/// The Source monitor clamps to the visible source span and snaps down to its frame grid.
fn open_script_cue(s: &mut Session, source: ItemId, at: Tick, focus: bool) -> Result<Value> {
    let lead = Tick::from_seconds_f64(s.prefs.playback.lined_script_preroll_seconds);
    let time = at.0.saturating_sub(lead.0);
    s.execute("source.open", json!({"item":source.0,"focus":focus}))?;
    s.execute("source.setPlayhead", json!({"time":time}))?;
    Ok(json!({"item":source.0,"time":s.state.source_playhead.0}))
}

fn cue_mark(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.cueMark";
    let doc = script(&s.project, item(p, cmd)?, cmd)?;
    let take = doc.take(ScriptTakeId(id(p, "take", cmd)?)).ok_or_else(|| bad(cmd, "take does not exist"))?;
    let source = take.source.ok_or_else(|| bad(cmd, "take is unlinked"))?;
    let mark_id = ScriptMarkId(id(p, "mark", cmd)?);
    let mark = take.marks.iter().find(|m| m.id == mark_id).ok_or_else(|| bad(cmd, "mark does not exist"))?;
    let (start, end) = doc.line_range(take.start_line, take.end_line).ok_or_else(|| bad(cmd, "take coverage is invalid"))?;
    if doc.line_index(mark.line).is_none_or(|row| !(start..=end).contains(&row)) {
        return Err(bad(cmd, "mark is hidden outside the take's coverage"));
    }
    let at = mark.source_time;
    let view = crate::clip_ops::source_view(s, source).ok_or_else(|| bad(cmd, "source item is gone"))?;
    if !view.contains(at) {
        return Err(bad(cmd, "mark is outside the linked source's visible span after relink; review the footage or rebind the take"));
    }
    let focus = p.get("focus").and_then(Value::as_bool).unwrap_or(true);
    open_script_cue(s, source, at, focus)
}

/// Cue a take at a script row. Marks anchor the source time; rows between two marks use
/// linear interpolation, while rows outside the marked span use the nearest mark.
fn cue_line(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "script.cueLine";
    let doc = script(&s.project, item(p, cmd)?, cmd)?;
    let take = doc.take(ScriptTakeId(id(p, "take", cmd)?)).ok_or_else(|| bad(cmd, "take does not exist"))?;
    let source = take.source.ok_or_else(|| bad(cmd, "take is unlinked"))?;
    let line = ScriptLineId(id(p, "line", cmd)?);
    let row = doc.line_index(line).ok_or_else(|| bad(cmd, "line does not exist"))?;
    let (start, end) = doc.line_range(take.start_line, take.end_line).ok_or_else(|| bad(cmd, "take coverage is invalid"))?;
    if !(start..=end).contains(&row) {
        return Err(bad(cmd, "line is outside the take"));
    }
    let view = crate::clip_ops::source_view(s, source).ok_or_else(|| bad(cmd, "source item is gone"))?;
    let mut before: Option<(usize, Tick)> = None;
    let mut after: Option<(usize, Tick)> = None;
    for mark in &take.marks {
        let Some(at) = doc.line_index(mark.line).filter(|at| (start..=end).contains(at)) else { continue };
        if at <= row && before.is_none_or(|(previous, _)| at > previous) {
            before = Some((at, mark.source_time));
        }
        if at >= row && after.is_none_or(|(next, _)| at < next) {
            after = Some((at, mark.source_time));
        }
    }
    let at = match (before, after) {
        (Some((left_row, left_time)), Some((right_row, right_time))) if left_row < right_row => {
            let delta = i128::from(right_time.0) - i128::from(left_time.0);
            let span = i128::try_from(right_row - left_row).map_err(|_| bad(cmd, "row span is too large"))?;
            let offset = i128::try_from(row - left_row).map_err(|_| bad(cmd, "row offset is too large"))?;
            let interpolated = i128::from(left_time.0) + delta * offset / span;
            Tick(i64::try_from(interpolated).map_err(|_| bad(cmd, "interpolated source time is too large"))?)
        }
        (Some((_, time)), _) | (_, Some((_, time))) => time,
        (None, None) => view.start,
    };
    if !view.contains(at) {
        return Err(bad(cmd, "cue is outside the linked source's visible span after relink; review the footage or rebind the take"));
    }
    open_script_cue(s, source, at, true)
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec("script.create", "New Script", r#"{"name":str,"bin":id?}"#, |s, p| create(s, p, false), true),
        spec("script.importText", "Import Script Text", r#"{"name":str,"text":str,"format":"plain"|"markdown"?,"bin":id?}"#, |s, p| create(s, p, true), true),
        spec("script.inspect", "Inspect Script", r#"{"item":id}"#, inspect, false),
        spec("script.copySection", "Copy Script Section", r#"{"item":id,"startLine":id,"endLine":id,"slates":[id]}"#, copy_section, false),
        spec(
            "script.pasteText",
            "Paste Script Text",
            r#"{"item":id,"text":str,"afterLine":id?,"line":id?,"baseText":str?,"start":number?,"end":number?}"#,
            paste_text,
            true,
        ),
        spec("script.pasteSection", "Paste Script Section", r#"{"item":id,"afterLine":id?,"section":object}"#, paste_section, true),
        spec("script.editLine", "Edit Script Line", r#"{"item":id,"line":id,"text":str}"#, edit_line, true),
        spec("script.splitLine", "Split Script Line", r#"{"item":id,"line":id,"text":str,"at":number}"#, split_line, true),
        spec("script.mergeWithPrevious", "Join Script Lines", r#"{"item":id,"line":id,"text":str}"#, merge_with_previous, true),
        spec("script.shiftSlate", "Move Script Setup", r#"{"item":id,"slate":id,"delta":number,"x":number?}"#, shift_slate, true),
        spec("script.setTreeOutlineColor", "Set Tree Outline Color", r#"{"item":id,"slate":id,"color":name}"#, set_tree_outline_color, true),
        spec("script.moveThumbnail", "Move Script Thumbnail", r#"{"item":id,"slate":id,"line":id,"x":number?}"#, move_thumbnail, true),
        spec("script.insertLine", "Insert Script Line", r#"{"item":id,"after":id?,"text":str}"#, insert_line, true),
        spec("script.deleteLine", "Delete Script Line", r#"{"item":id,"line":id}"#, delete_line, true),
        spec("script.setLabel", "Set Script Scene/Page", r#"{"item":id,"line":id,"scene":str|null?,"page":str|null?}"#, set_label, true),
        spec("script.setMode", "Set Script Mode", r#"{"item":id,"mode":"lined"|"socialMedia"}"#, set_mode, true),
        spec("script.setRole", "Set Script Line Role", r#"{"item":id,"line":id,"endLine":id?,"role":str|null}"#, set_role, true),
        spec("script.setLineDuration", "Set Script Line Target Duration", r#"{"item":id,"line":id,"endLine":id?,"seconds":f|null}"#, set_line_duration, true),
        spec("script.setPacing", "Set Script Pacing", r#"{"item":id,"defaultSeconds":f|null?,"roleSeconds":{role:f|null}|null?}"#, set_pacing, true),
        spec("script.linkMedia", "Link Script Media", r#"{"item":id,"line":id,"source":id,"sourceIn":ticks|null?,"duration":ticks|null?}"#, link_media, true),
        spec("script.unlinkMedia", "Unlink Script Media", r#"{"item":id,"line":id}"#, unlink_media, true),
        spec("script.shootingPlan", "Inspect Script Shooting Plan", r#"{"item":id}"#, shooting_plan, false),
        spec("script.suggestMedia", "Suggest Script Media", r#"{"item":id,"line":id?,"limit":n=5}"#, suggest_media, false),
        spec("script.setShot", "Mark Script Line Shot", r#"{"item":id,"line":id,"endLine":id?,"shot":bool}"#, set_shot, true),
        spec("script.shootingPlanText", "Export Shooting Plan Text", r#"{"item":id,"format":"text"|"markdown"?}"#, shooting_plan_text, false),
        spec(
            "script.insertMedia",
            "Insert Linked Script Media",
            r#"{"item":id,"sequence":id?,"lines":[id]?,"track":id|"V1"|str|"new"?,"audioTrack":id|"A1"|str|"new"?,"video":bool=true,"audio":bool=false}"#,
            insert_media,
            true,
        ),
        spec(
            "script.createMarkers",
            "Create Markers From Script",
            r#"{"item":id,"sequence":id?,"secondsPerLine":f|null?,"onConflict":"overwrite"|"skip"|"error"?}"#,
            create_markers,
            true,
        ),
        spec(
            "script.createCaptions",
            "Create Captions From Script",
            r#"{"item":id,"sequence":id?,"track":id|"C1"?,"format":str?,"name":str?,"replace":bool?,"secondsPerLine":f|null?}"#,
            create_captions,
            true,
        ),
        spec("script.createClips", "Create Text Clips From Script", r#"{"item":id,"sequence":id?,"secondsPerLine":f|null?}"#, create_clips, true),
        spec(
            "script.syncMedia",
            "Sync Linked Script Media",
            r#"{"item":id,"sequence":id?,"dryRun":bool?,"onConflict":"overwrite"|"skip"|"error"?}"#,
            sync_media,
            true,
        ),
        spec(
            "script.syncGenerated",
            "Sync Generated Script Outputs",
            r#"{"item":id,"sequence":id?,"targets":"active"|"all"?,"dryRun":bool?,"onConflict":"overwrite"|"skip"|"error"?}"#,
            sync_generated,
            true,
        ),
        spec("script.generatedStatus", "Inspect Generated Script Outputs", r#"{"item":id,"sequence":id?,"targets":"active"|"all"?}"#, generated_status, false),
        spec("script.addSlate", "Add Script Slate", r#"{"item":id,"name":str}"#, add_slate, true),
        spec("script.deleteSlate", "Delete Script Setup", r#"{"item":id,"slate":id}"#, delete_slate, true),
        spec("script.addTake", "Add Script Take", r#"{"item":id,"slate":id?,"source":id,"startLine":id,"endLine":id,"x":number?}"#, add_take, true),
        spec("script.deleteTake", "Delete Script Take", r#"{"item":id,"take":id}"#, delete_take, true),
        spec("script.moveTake", "Reorder Script Take", r#"{"item":id,"take":id,"direction":-1|1?, "toTake":id?}"#, move_take, true),
        spec("script.setThumbnailTime", "Set Script Thumbnail Frame", r#"{"item":id,"take":id,"time":ticks}"#, set_thumbnail_time, true),
        spec("script.rebindTake", "Rebind Script Take", r#"{"item":id,"take":id,"source":id,"discardMarks":bool?,"allMatching":bool?}"#, rebind_take, true),
        spec("script.setCoverage", "Set Script Take Coverage", r#"{"item":id,"take":id,"startLine":id,"endLine":id}"#, set_coverage, true),
        spec(
            "script.setTakeStyle",
            "Set Script Take Style",
            r#"{"item":id,"take":id,"color":str?,"lineColors":[{"line":id,"color":str}]?,"offscreenLines":[id]?}"#,
            set_style,
            true,
        ),
        spec("script.addMark", "Add Script Mark", r#"{"item":id,"take":id,"line":id,"sourceTime":ticks}"#, add_mark, true),
        spec("script.setMarkTime", "Set Script Mark Time", r#"{"item":id,"take":id,"mark":id,"sourceTime":ticks}"#, set_mark_time, true),
        spec("script.moveMark", "Move Script Mark", r#"{"item":id,"take":id,"mark":id,"line":id}"#, move_mark, true),
        spec("script.deleteMark", "Delete Script Mark", r#"{"item":id,"take":id,"mark":id}"#, delete_mark, true),
        spec("script.cueMark", "Cue Script Mark", r#"{"item":id,"take":id,"mark":id,"focus":bool?}"#, cue_mark, false),
        spec("script.cueLine", "Cue Script Take Row", r#"{"item":id,"take":id,"line":id}"#, cue_line, false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_media::generators::GeneratorSource;
    use filmcraft_media::{Generator, MediaSource};
    use filmcraft_project::{MediaClip, MediaRef};
    use filmcraft_time::{FrameRate, TICKS_PER_SECOND, TimeRange};

    fn source(s: &mut Session, name: &str, fingerprint: u64) -> ItemId {
        let generator = Generator::CountingLeader;
        let info = GeneratorSource::new(generator.clone(), 64, 36, FrameRate::FPS_24, FrameRate::FPS_24.tick_of(120)).info().clone();
        Arc::make_mut(&mut s.project).add_item(
            name,
            Label::Blue,
            ItemKind::Media(Box::new(MediaClip {
                media: MediaRef::Generator(generator),
                info,
                interpret: Default::default(),
                mark_in: None,
                mark_out: None,
                markers: Vec::new(),
                offline: false,
                proxy: None,
                proxy_made_from: None,
                identity: Some(MediaIdentity { size: 10, fingerprint }),
                last_read: None,
            })),
            None,
        )
    }

    #[test]
    fn screenplay_elements_survive_save_and_section_copy_and_follow_edits() {
        use ScriptElement::{Action, Character, Dialogue, Parenthetical, SceneHeading, Transition};
        let mut s = Session::default();
        let mut doc = ScriptDocument::from_text("INT. ROOM - DAY\nA door opens.\nUSER\n(quietly)\nCome in.\nCUT TO:").unwrap();
        let roles = [SceneHeading, Action, Character, Parenthetical, Dialogue, Transition];
        for (line, role) in doc.lines.iter_mut().zip(roles) {
            line.element = Some(role);
        }
        doc.lines[0].scene = Some("12A".into());
        doc.lines[4].page = Some("9B".into());
        let cue = doc.lines[2].id.0;
        let item = Arc::make_mut(&mut s.project).add_item("Scene", Label::Blue, ItemKind::Script(Arc::new(doc.clone())), None).0;
        let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        assert_eq!(reopened.project.item(ItemId(item)).unwrap().as_script().unwrap(), &doc);
        let section = s.execute("script.copySection", json!({"item":item,"startLine":doc.lines[0].id,"endLine":doc.lines[5].id,"slates":[]})).unwrap();
        s.execute("script.pasteSection", json!({"item":item,"section":section})).unwrap();
        let copy = &s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines[6..];
        for (row, old) in copy.iter().zip(&doc.lines) {
            assert_eq!((&row.element, &row.scene, &row.page), (&old.element, &old.scene, &old.page));
            assert_ne!(row.id, old.id);
        }
        let result = s.execute("script.splitLine", json!({"item":item,"line":cue,"text":"USER","at":4})).unwrap();
        s.execute("script.pasteText", json!({"item":item,"line":result["line"],"baseText":"","start":0,"end":0,"text":"One\nTwo"})).unwrap();
        let edited = &s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines;
        assert_eq!(edited[2].element, Some(Character));
        assert!(edited[3..5].iter().all(|row| row.element == Some(Dialogue) && row.page.is_none() && row.scene.is_none()));
    }

    #[test]
    fn text_paste_splits_at_unicode_caret_shifts_rows_and_preserves_annotations() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let item = s.execute("script.importText", json!({"name":"Paste","text":"café tail\nLater\nLast"})).unwrap()["item"].as_u64().unwrap();
        let before_doc = s.project.item(ItemId(item)).unwrap().as_script().unwrap().clone();
        let rows: Vec<_> = before_doc.lines.iter().map(|line| line.id.0).collect();
        let take = s.execute("script.addTake", json!({"item":item,"source":media.0,"startLine":rows[1],"endLine":rows[2]})).unwrap()["take"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":item,"take":take,"line":rows[2],"sourceTime":100})).unwrap();
        s.execute("script.setTakeStyle", json!({"item":item,"take":take,"color":"Blue","offscreenLines":[rows[1]]})).unwrap();
        let before = s.project.clone();
        let result =
            s.execute("script.pasteText", json!({"item":item,"line":rows[0],"baseText":"café tail","start":4,"end":4,"text":" A\r\n\r\n  B\r"})).unwrap();
        assert_eq!(result["addedRows"], 3, "CRLF counts as one break; empty and terminal rows are retained");
        assert_eq!(result["at"], 0);
        let doc = s.project.item(ItemId(item)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>(), ["café A", "", "  B", " tail", "Later", "Last"]);
        assert_eq!(doc.lines[0].id.0, rows[0]);
        assert_eq!(doc.lines[4..], before_doc.lines[1..]);
        assert_eq!(doc.slates, before.item(ItemId(item)).unwrap().as_script().unwrap().slates);
        let after = s.project.clone();
        let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        assert_eq!(&reopened.project, s.project.as_ref());
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.as_ref(), before.as_ref());
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(s.project.as_ref(), after.as_ref());
    }

    #[test]
    fn text_paste_rejects_invalid_offsets_and_limits_without_partial_edits() {
        let mut s = Session::default();
        let item = s.execute("script.importText", json!({"name":"Paste limits","text":"café\nAfter"})).unwrap()["item"].as_u64().unwrap();
        let row = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines[0].id.0;
        let before = s.project.clone();
        for extra in [json!({"start":5,"end":5}), json!({"start":3,"end":1}), json!({"start":-1,"end":0}), json!({"start":0,"end":999999})] {
            let mut p = json!({"item":item,"line":row,"baseText":"café","text":"A\nB"});
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            assert!(s.execute("script.pasteText", p).is_err());
            assert_eq!(s.project.as_ref(), before.as_ref());
        }
        for text in [
            "".to_owned(),
            "A".repeat(ScriptDocument::MAX_LINE_BYTES + 1),
            "\n".repeat(ScriptDocument::MAX_LINES),
            "A".repeat(ScriptDocument::MAX_TEXT_BYTES + 1),
        ] {
            assert!(s.execute("script.pasteText", json!({"item":item,"afterLine":row,"text":text})).is_err());
            assert_eq!(s.project.as_ref(), before.as_ref());
        }
        let result = s.execute("script.pasteText", json!({"item":item,"afterLine":row,"text":"  One\n\nTwo"})).unwrap();
        assert_eq!(result["addedRows"], 3);
        let doc = s.project.item(ItemId(item)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>(), ["café", "  One", "", "Two", "After"]);
    }

    #[test]
    fn positioned_setup_creation_is_atomic_undoable_and_survives_reopen() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Positioned","text":"A\nB"})).unwrap()["item"].as_u64().unwrap();
        let rows: Vec<_> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let before = s.project.item(ItemId(script)).unwrap().as_script().unwrap().clone();
        for x in [json!(-1), json!(10001), json!("left"), Value::Null] {
            assert!(s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":rows[0],"endLine":rows[1],"x":x})).is_err());
            assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap(), &before);
        }
        let added = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":rows[0],"endLine":rows[1],"x":1.75})).unwrap();
        let positioned = s.project.item(ItemId(script)).unwrap().as_script().unwrap().clone();
        assert_eq!(positioned.slates[0].thumbnail_x, Some(1.75));
        assert!(positioned.validate().is_ok());
        let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        assert_eq!(reopened.project.item(ItemId(script)).unwrap().as_script().unwrap(), &positioned);
        assert!(
            s.execute("script.addTake", json!({"item":script,"slate":added["slate"],"source":media.0,"startLine":rows[0],"endLine":rows[1],"x":0.5})).is_err()
        );
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap(), &positioned);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap(), &before);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap(), &positioned);
        for x in [f32::NAN, f32::INFINITY, -1.0, ScriptDocument::MAX_THUMBNAIL_X + 1.0] {
            let mut damaged = positioned.clone();
            damaged.slates[0].thumbnail_x = Some(x);
            assert!(damaged.validate().is_err());
        }
        s.execute("script.moveThumbnail", json!({"item":script,"slate":added["slate"],"line":rows[0],"x":2.5})).unwrap();
        s.execute("script.shiftSlate", json!({"item":script,"slate":added["slate"],"delta":0,"x":3.25})).unwrap();
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().slates[0].thumbnail_x, Some(3.25));
    }

    #[test]
    fn section_copy_paste_clips_candles_remaps_ids_and_undoes() {
        let mut s = Session::default();
        let media = source(&mut s, "setup", 10);
        let origin = s.execute("script.importText", json!({"name":"Original","text":"A\nB\nC\nD"})).unwrap()["item"].as_u64().unwrap();
        let rows: Vec<_> = s.project.item(ItemId(origin)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        s.execute("script.setLabel", json!({"item":origin,"line":rows[1],"scene":"2A"})).unwrap();
        let ids = s.execute("script.addTake", json!({"item":origin,"source":media.0,"startLine":rows[0],"endLine":rows[3]})).unwrap();
        let take = ids["take"].as_u64().unwrap();
        let slate = ids["slate"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":origin,"take":take,"line":rows[0],"sourceTime":10})).unwrap();
        s.execute("script.addMark", json!({"item":origin,"take":take,"line":rows[2],"sourceTime":20})).unwrap();
        s.execute(
            "script.setTakeStyle",
            json!({"item":origin,"take":take,
            "lineColors":[{"line":rows[1],"color":"Rose"}],"offscreenLines":[rows[2]]}),
        )
        .unwrap();
        s.execute("script.setTreeOutlineColor", json!({"item":origin,"slate":slate,"color":"Blue"})).unwrap();
        s.execute("script.setTreeOutlineColor", json!({"item":origin,"slate":slate,"color":"Default"})).unwrap();
        assert_eq!(s.project.item(ItemId(origin)).unwrap().as_script().unwrap().slates[0].outline_color, ScriptColor::Default);
        s.execute("edit.undo", json!({})).unwrap();
        let section = s.execute("script.copySection", json!({"item":origin,"startLine":rows[1],"endLine":rows[2],"slates":[slate]})).unwrap();
        assert_eq!(section["lines"].as_array().unwrap().len(), 2);
        assert_eq!(section["slates"][0]["takes"][0]["marks"].as_array().unwrap().len(), 1);
        let target = s.execute("script.importText", json!({"name":"Target","text":"Before\nAfter"})).unwrap()["item"].as_u64().unwrap();
        let after = s.project.item(ItemId(target)).unwrap().as_script().unwrap().lines[0].id.0;
        let result = s.execute("script.pasteSection", json!({"item":target,"afterLine":after,"section":section})).unwrap();
        let doc = s.project.item(ItemId(target)).unwrap().as_script().unwrap();
        doc.validate().unwrap();
        assert_eq!(doc.lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>(), ["Before", "B", "C", "After"]);
        assert_eq!(doc.lines[1].scene.as_deref(), Some("2A"));
        assert_eq!(doc.lines[1].id.0, result["startLine"].as_u64().unwrap());
        assert_eq!(doc.slates[0].outline_color, ScriptColor::Blue);
        let pasted = &doc.slates[0].takes[0];
        assert_eq!(pasted.source, Some(media));
        assert_eq!(pasted.start_line, doc.lines[1].id);
        assert_eq!(pasted.end_line, doc.lines[2].id);
        assert_eq!(pasted.marks[0].line, doc.lines[2].id);
        assert_eq!(pasted.offscreen_lines, vec![doc.lines[2].id]);
        assert_eq!(pasted.line_colors[0].line, doc.lines[1].id);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(target)).unwrap().as_script().unwrap().lines.len(), 2);
    }

    #[test]
    fn script_commands_round_trip_and_discard_policy() {
        let mut s = Session::default();
        let media = source(&mut s, "same", 10);
        let different = source(&mut s, "different", 20);
        let script = s.execute("script.importText", json!({"name":"Dialog", "text":"A\nB\nC"})).unwrap()["item"].as_u64().unwrap();
        let rows = &s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines;
        let (first, middle, last) = (rows[0].id.0, rows[1].id.0, rows[2].id.0);
        let take = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":first,"endLine":last})).unwrap()["take"].as_u64().unwrap();
        let mark = s.execute("script.addMark", json!({"item":script,"take":take,"line":middle,"sourceTime":FrameRate::FPS_24.tick_of(48).0})).unwrap()["mark"]
            .as_u64()
            .unwrap();
        s.execute("script.setCoverage", json!({"item":script,"take":take,"startLine":first,"endLine":first})).unwrap();
        assert!(s.execute("script.cueMark", json!({"item":script,"take":take,"mark":mark})).is_err(), "a hidden mark cannot cue Source");
        let bytes = filmcraft_format::encode(&s.project, false);
        let loaded = filmcraft_format::decode(&bytes).unwrap();
        let saved_take = loaded.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap();
        assert_eq!(saved_take.marks[0].id.0, mark);
        assert_eq!(saved_take.marks[0].line.0, middle);
        s.execute("script.setCoverage", json!({"item":script,"take":take,"startLine":first,"endLine":last})).unwrap();
        assert!(s.execute("script.rebindTake", json!({"item":script,"take":take,"source":different.0})).is_err());
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().source, Some(media));
        s.execute("script.rebindTake", json!({"item":script,"take":take,"source":different.0,"discardMarks":true})).unwrap();
        assert!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks.is_empty());
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().source, Some(media));
    }

    #[test]
    fn coverage_trims_hide_and_restore_annotations_without_changing_marks() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Trim","text":"A\nB\nC\nD\nE"})).unwrap()["item"].as_u64().unwrap();
        let rows: Vec<_> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let added = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":rows[0],"endLine":rows[4]})).unwrap();
        let take = added["take"].as_u64().unwrap();
        let slate = added["slate"].as_u64().unwrap();
        let times = [FrameRate::FPS_24.tick_of(12).0, FrameRate::FPS_24.tick_of(24).0, FrameRate::FPS_24.tick_of(72).0, FrameRate::FPS_24.tick_of(96).0];
        let marked_rows = [rows[0], rows[1], rows[3], rows[4]];
        let marks: Vec<_> = marked_rows
            .iter()
            .zip(times)
            .map(|(&line, time)| {
                s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":time})).unwrap()["mark"].as_u64().unwrap()
            })
            .collect();
        s.execute(
            "script.setTakeStyle",
            json!({"item":script,"take":take,
            "lineColors":[{"line":rows[0],"color":"Rose"},{"line":rows[4],"color":"Blue"}],
            "offscreenLines":[rows[0],rows[4]]}),
        )
        .unwrap();
        let baseline = s.execute("script.cueLine", json!({"item":script,"take":take,"line":rows[2]})).unwrap()["time"].clone();
        let stored = |session: &Session| session.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().clone();
        let original = stored(&s);

        // Shrink the top, then bottom: several marks and both kinds of style are hidden.
        s.execute("script.setCoverage", json!({"item":script,"take":take,"startLine":rows[1],"endLine":rows[4]})).unwrap();
        s.execute("script.setCoverage", json!({"item":script,"take":take,"startLine":rows[1],"endLine":rows[3]})).unwrap();
        s.execute("script.setCoverage", json!({"item":script,"take":take,"startLine":rows[2],"endLine":rows[2]})).unwrap();
        let hidden = stored(&s);
        assert_eq!(hidden.marks, original.marks);
        assert_eq!(hidden.line_colors, original.line_colors);
        assert_eq!(hidden.offscreen_lines, original.offscreen_lines);
        for mark in &marks {
            assert!(s.execute("script.cueMark", json!({"item":script,"take":take,"mark":mark})).is_err());
        }
        // No visible anchors means Source In; hidden marks must not interpolate.
        assert_eq!(s.execute("script.cueLine", json!({"item":script,"take":take,"line":rows[2]})).unwrap()["time"], 0);
        let bytes = filmcraft_format::encode(&s.project, false);
        let loaded = filmcraft_format::decode(&bytes).unwrap();
        assert_eq!(loaded.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap(), &hidden);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(stored(&s).marks, original.marks);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(stored(&s), hidden);
        let section = s.execute("script.copySection", json!({"item":script,"startLine":rows[0],"endLine":rows[4],"slates":[slate]})).unwrap();
        let target = s.execute("script.importText", json!({"name":"Pasted","text":"Before\nAfter"})).unwrap()["item"].as_u64().unwrap();
        let after = s.project.item(ItemId(target)).unwrap().as_script().unwrap().lines[0].id.0;
        s.execute("script.pasteSection", json!({"item":target,"afterLine":after,"section":section})).unwrap();
        let pasted_doc = s.project.item(ItemId(target)).unwrap().as_script().unwrap();
        pasted_doc.validate().unwrap();
        let pasted = &pasted_doc.slates[0].takes[0];
        assert_eq!(pasted_doc.line_index(pasted.start_line), Some(3));
        assert_eq!(pasted_doc.line_index(pasted.end_line), Some(3));
        assert_eq!(pasted.marks.iter().map(|mark| mark.source_time.0).collect::<Vec<_>>(), times);
        assert_ne!(pasted.marks[0].id.0, marks[0], "pasted annotations receive new IDs in the target document");
        assert_eq!(pasted.offscreen_lines.len(), 2);
        assert_eq!(pasted.line_colors.len(), 2);

        // Repeated expansion and re-trimming must restore exactly the same IDs and times.
        for _ in 0..2 {
            s.execute("script.setCoverage", json!({"item":script,"take":take,"startLine":rows[0],"endLine":rows[4]})).unwrap();
            assert_eq!(stored(&s), original);
            assert_eq!(s.execute("script.cueLine", json!({"item":script,"take":take,"line":rows[2]})).unwrap()["time"], baseline);
            s.execute("script.setCoverage", json!({"item":script,"take":take,"startLine":rows[2],"endLine":rows[2]})).unwrap();
            assert_eq!(stored(&s), hidden);
        }
        // Editing style while trimmed carries hidden annotations forward.
        s.execute(
            "script.setTakeStyle",
            json!({"item":script,"take":take,
            "lineColors":[{"line":rows[0],"color":"Rose"},{"line":rows[4],"color":"Blue"}],
            "offscreenLines":[rows[0],rows[4]]}),
        )
        .unwrap();
        s.execute("script.deleteLine", json!({"item":script,"line":rows[4]})).unwrap();
        let after_delete = stored(&s);
        assert_eq!(after_delete.marks.iter().map(|mark| mark.id.0).collect::<Vec<_>>(), marks[..3]);
        assert_eq!(after_delete.offscreen_lines, vec![filmcraft_project::ScriptLineId(rows[0])]);
        assert_eq!(after_delete.line_colors.len(), 1);
        s.project.item(ItemId(script)).unwrap().as_script().unwrap().validate().unwrap();
    }

    #[test]
    fn deleting_candles_and_setups_is_undoable_and_keeps_script_text_and_media() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let item = s.execute("script.importText", json!({"name":"Delete","text":"A\nB"})).unwrap()["item"].as_u64().unwrap();
        let rows: Vec<_> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let first = s.execute("script.addTake", json!({"item":item,"source":media.0,"startLine":rows[0],"endLine":rows[1]})).unwrap();
        let slate = first["slate"].as_u64().unwrap();
        let take = first["take"].as_u64().unwrap();
        let second = s.execute("script.addTake", json!({"item":item,"slate":slate,"source":media.0,"startLine":rows[0],"endLine":rows[1]})).unwrap()["take"]
            .as_u64()
            .unwrap();
        s.execute("script.addMark", json!({"item":item,"take":take,"line":rows[1],"sourceTime":0})).unwrap();
        let original = s.project.item(ItemId(item)).unwrap().as_script().unwrap().clone();
        s.execute("script.deleteTake", json!({"item":item,"take":take})).unwrap();
        assert_eq!(s.project.item(ItemId(item)).unwrap().as_script().unwrap().slates[0].takes.len(), 1);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(item)).unwrap().as_script().unwrap(), &original);
        s.execute("edit.redo", json!({})).unwrap();
        s.execute("script.deleteTake", json!({"item":item,"take":second})).unwrap();
        assert!(s.project.item(ItemId(item)).unwrap().as_script().unwrap().slates.is_empty(), "the final candle removes its empty setup");
        s.execute("edit.undo", json!({})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(item)).unwrap().as_script().unwrap(), &original);
        s.execute("script.deleteSlate", json!({"item":item,"slate":slate})).unwrap();
        let deleted = s.project.item(ItemId(item)).unwrap().as_script().unwrap();
        assert!(deleted.slates.is_empty());
        assert_eq!(deleted.lines, original.lines);
        assert!(s.project.item(media).is_some());
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(item)).unwrap().as_script().unwrap(), &original);
        for (command, params) in [
            ("script.deleteTake", json!({"item":item,"take":0})),
            ("script.deleteTake", json!({"item":item,"take":u64::MAX})),
            ("script.deleteSlate", json!({"item":item,"slate":u64::MAX})),
            ("script.deleteSlate", json!({"item":media.0,"slate":slate})),
        ] {
            assert!(s.execute(command, params).is_err());
            assert_eq!(s.project.item(ItemId(item)).unwrap().as_script().unwrap(), &original);
        }
    }

    #[test]
    fn candle_row_color_and_mark_retime_round_trip_and_undo() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Color","text":"A\nB\nC"})).unwrap()["item"].as_u64().unwrap();
        let ids: Vec<_> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let take = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":ids[0],"endLine":ids[2]})).unwrap()["take"].as_u64().unwrap();
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().color, ScriptColor::Default);
        s.execute(
            "script.setTakeStyle",
            json!({"item":script,"take":take,"lineColors":[{"line":ids[0],"color":"Rose"},{"line":ids[1],"color":"Rose"}],"offscreenLines":[ids[0],ids[1]]}),
        )
        .unwrap();
        let mark = s.execute("script.addMark", json!({"item":script,"take":take,"line":ids[1],"sourceTime":100})).unwrap()["mark"].as_u64().unwrap();
        s.execute("script.setMarkTime", json!({"item":script,"take":take,"mark":mark,"sourceTime":200})).unwrap();
        let current = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        let take_ref = current.take(ScriptTakeId(take)).unwrap();
        assert_eq!(take_ref.line_colors.len(), 2);
        assert_eq!(take_ref.offscreen_lines.len(), 2);
        assert_eq!(take_ref.marks[0].source_time, Tick(200));
        assert!(
            s.execute("script.setTakeStyle", json!({"item":script,"take":take,"lineColors":[{"line":ids[0],"color":"Blue"},{"line":ids[0],"color":"Gray"}]}))
                .is_err()
        );
        assert!(s.execute("script.setMarkTime", json!({"item":script,"take":take,"mark":mark,"sourceTime":i64::MAX})).is_err());
        let opened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        let saved = opened.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap();
        assert_eq!(saved.line_colors[0].color, ScriptColor::Rose);
        assert_eq!(saved.offscreen_lines.len(), 2);
        assert_eq!(saved.marks[0].source_time, Tick(200));
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks[0].source_time, Tick(100));
    }

    #[test]
    fn split_line_preserves_marks_and_extends_candle() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Split","text":"One café line\nNext"})).unwrap()["item"].as_u64().unwrap();
        let first = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let take = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":first,"endLine":first})).unwrap()["take"].as_u64().unwrap();
        let mark = s.execute("script.addMark", json!({"item":script,"take":take,"line":first,"sourceTime":100})).unwrap()["mark"].as_u64().unwrap();
        let created = s.execute("script.splitLine", json!({"item":script,"line":first,"text":"One café line","at":8})).unwrap()["line"].as_u64().unwrap();
        let doc = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>(), ["One café", " line", "Next"]);
        assert_eq!(doc.lines[0].id.0, first);
        assert_eq!(doc.lines[1].id.0, created);
        let saved_take = doc.take(ScriptTakeId(take)).unwrap();
        assert_eq!(saved_take.end_line.0, created);
        assert_eq!(saved_take.marks[0].id.0, mark);
        assert_eq!(saved_take.marks[0].line.0, first);
        assert!(s.execute("script.splitLine", json!({"item":script,"line":first,"text":"bad","at":999})).is_err());
        s.execute("edit.undo", json!({})).unwrap();
        let doc = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines.len(), 2);
        assert_eq!(doc.take(ScriptTakeId(take)).unwrap().end_line.0, first);
    }

    #[test]
    fn joining_rows_discards_only_marks_on_the_removed_row() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Join","text":"Café\n arrived\nEnd"})).unwrap()["item"].as_u64().unwrap();
        let ids: Vec<_> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let take = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":ids[0],"endLine":ids[2]})).unwrap()["take"].as_u64().unwrap();
        let first_mark = s.execute("script.addMark", json!({"item":script,"take":take,"line":ids[0],"sourceTime":100})).unwrap()["mark"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":script,"take":take,"line":ids[1],"sourceTime":200})).unwrap();
        let joined = s.execute("script.mergeWithPrevious", json!({"item":script,"line":ids[1],"text":" came back"})).unwrap();
        assert_eq!(joined["line"], ids[0]);
        assert_eq!(joined["text"], "Café came back");
        assert_eq!(joined["at"], 4);
        let doc = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>(), ["Café came back", "End"]);
        let marks = &doc.take(ScriptTakeId(take)).unwrap().marks;
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].id.0, first_mark);
        assert_eq!(marks[0].line.0, ids[0]);
        assert!(s.execute("script.mergeWithPrevious", json!({"item":script,"line":ids[0],"text":"bad"})).is_err());
        s.execute("edit.undo", json!({})).unwrap();
        let doc = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines.len(), 3);
        assert_eq!(doc.take(ScriptTakeId(take)).unwrap().marks.len(), 2);
    }

    #[test]
    fn shifting_setup_moves_candles_marks_and_offscreen_together() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Shift","text":"A\nB\nC\nD\nE"})).unwrap()["item"].as_u64().unwrap();
        let ids: Vec<_> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let created = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":ids[0],"endLine":ids[1]})).unwrap();
        let slate = created["slate"].as_u64().unwrap();
        let take = created["take"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":script,"take":take,"line":ids[1],"sourceTime":100})).unwrap();
        s.execute("script.setTakeStyle", json!({"item":script,"take":take,"offscreenLines":[ids[0]]})).unwrap();
        s.execute("script.addTake", json!({"item":script,"slate":slate,"source":media.0,"startLine":ids[1],"endLine":ids[2]})).unwrap();
        s.execute("script.moveThumbnail", json!({"item":script,"slate":slate,"line":ids[1],"x":0.3})).unwrap();
        assert!(s.execute("script.moveThumbnail", json!({"item":script,"slate":slate,"line":999999})).is_err());
        assert!(s.execute("script.moveThumbnail", json!({"item":script,"slate":slate,"line":ids[1],"x":-1})).is_err());
        let before = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(before.slates[0].thumbnail_line, Some(ScriptLineId(ids[1])));
        assert_eq!(before.slates[0].thumbnail_x, Some(0.3));
        assert_eq!(before.take(ScriptTakeId(take)).unwrap().start_line.0, ids[0]);
        s.execute("script.shiftSlate", json!({"item":script,"slate":slate,"delta":2})).unwrap();
        let doc = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        let first = doc.take(ScriptTakeId(take)).unwrap();
        assert_eq!((first.start_line.0, first.end_line.0), (ids[2], ids[3]));
        assert_eq!(first.marks[0].line.0, ids[3]);
        assert_eq!(first.marks[0].source_time.0, 100);
        assert_eq!(first.offscreen_lines[0].0, ids[2]);
        assert_eq!(doc.slates[0].thumbnail_line, Some(ScriptLineId(ids[3])));
        assert_eq!(doc.slates[0].thumbnail_x, Some(0.3));
        let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        assert_eq!(reopened.project.item(ItemId(script)).unwrap().as_script().unwrap().slates[0].thumbnail_line, Some(ScriptLineId(ids[3])));
        assert_eq!(reopened.project.item(ItemId(script)).unwrap().as_script().unwrap().slates[0].thumbnail_x, Some(0.3));
        assert!(s.execute("script.shiftSlate", json!({"item":script,"slate":slate,"delta":2})).is_err());
        assert!(s.execute("script.shiftSlate", json!({"item":script,"slate":slate,"delta":"many"})).is_err());
        s.execute("edit.undo", json!({})).unwrap();
        let doc = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(doc.take(ScriptTakeId(take)).unwrap().start_line.0, ids[0]);
        assert_eq!(doc.slates[0].thumbnail_line, Some(ScriptLineId(ids[1])));
    }

    #[test]
    fn candle_order_and_thumbnail_frame_round_trip() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Order","text":"A\nB"})).unwrap()["item"].as_u64().unwrap();
        let first = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let added = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":first,"endLine":first})).unwrap();
        let slate = added["slate"].as_u64().unwrap();
        let a = added["take"].as_u64().unwrap();
        let b = s.execute("script.addTake", json!({"item":script,"slate":slate,"source":media.0,"startLine":first,"endLine":first})).unwrap()["take"]
            .as_u64()
            .unwrap();
        s.execute("script.setThumbnailTime", json!({"item":script,"take":b,"time":TICKS_PER_SECOND})).unwrap();
        assert!(s.execute("script.moveTake", json!({"item":script,"take":a,"direction":-1})).is_err());
        s.execute("script.moveTake", json!({"item":script,"take":b,"direction":-1})).unwrap();
        let restored = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        let takes = &restored.project.item(ItemId(script)).unwrap().as_script().unwrap().slates[0].takes;
        assert_eq!((takes[0].id.0, takes[1].id.0), (b, a));
        assert_eq!(takes[0].thumbnail_time, Some(Tick(TICKS_PER_SECOND)));
        s.execute("edit.undo", json!({})).unwrap();
        let takes = &s.project.item(ItemId(script)).unwrap().as_script().unwrap().slates[0].takes;
        assert_eq!((takes[0].id.0, takes[1].id.0), (a, b));
    }

    #[test]
    fn moving_mark_changes_script_line_but_keeps_source_frame() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Mark","text":"A\nB\nC\nD"})).unwrap()["item"].as_u64().unwrap();
        let ids: Vec<_> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let take = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":ids[0],"endLine":ids[2]})).unwrap()["take"].as_u64().unwrap();
        let mark = s.execute("script.addMark", json!({"item":script,"take":take,"line":ids[0],"sourceTime":100})).unwrap()["mark"].as_u64().unwrap();
        s.execute("script.moveMark", json!({"item":script,"take":take,"mark":mark,"line":ids[2]})).unwrap();
        let stored = &s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks[0];
        assert_eq!((stored.line.0, stored.source_time.0), (ids[2], 100));
        assert!(s.execute("script.moveMark", json!({"item":script,"take":take,"mark":mark,"line":ids[3]})).is_err());
        assert!(s.execute("script.moveMark", json!({"item":script,"take":take,"mark":999,"line":ids[1]})).is_err());
        s.execute("edit.undo", json!({})).unwrap();
        let stored = &s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks[0];
        assert_eq!((stored.line.0, stored.source_time.0), (ids[0], 100));
    }

    #[test]
    fn editing_keeps_line_marks_and_deletion_undo_restores_them() {
        let mut session = Session::default();
        let media = source(&mut session, "clip", 10);
        let script = session.execute("script.importText", json!({"name":"Scene", "text":"MARA\nOriginal line"})).unwrap()["item"].as_u64().unwrap();
        let lines = &session.project.item(ItemId(script)).unwrap().as_script().unwrap().lines;
        let (first, second) = (lines[0].id.0, lines[1].id.0);
        let take =
            session.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":first,"endLine":second})).unwrap()["take"].as_u64().unwrap();
        let mark = session.execute("script.addMark", json!({"item":script,"take":take,"line":second,"sourceTime":100})).unwrap()["mark"].as_u64().unwrap();
        session.execute("script.editLine", json!({"item":script,"line":second,"text":"Revised line"})).unwrap();
        let doc = session.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines[1].text, "Revised line");
        assert_eq!(doc.take(ScriptTakeId(take)).unwrap().marks[0].id.0, mark);

        session.execute("script.deleteLine", json!({"item":script,"line":second})).unwrap();
        let doc = session.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines.len(), 1);
        assert!(doc.take(ScriptTakeId(take)).unwrap().marks.is_empty());
        session.execute("edit.undo", json!({})).unwrap();
        let doc = session.project.item(ItemId(script)).unwrap().as_script().unwrap();
        assert_eq!(doc.lines[1].text, "Revised line");
        assert_eq!(doc.take(ScriptTakeId(take)).unwrap().marks[0].id.0, mark);
    }

    #[test]
    fn delete_unbinds_and_same_identity_rebind_preserves_marks() {
        let mut s = Session::default();
        let original = source(&mut s, "original", 10);
        let same_file = source(&mut s, "moved", 10);
        let script = s.execute("script.importText", json!({"name":"Script","text":"hello"})).unwrap()["item"].as_u64().unwrap();
        let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let take = s.execute("script.addTake", json!({"item":script,"source":original.0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":100})).unwrap();
        s.execute("project.delete", json!({"items":[original.0]})).unwrap();
        assert!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().source.is_none());
        s.execute("script.rebindTake", json!({"item":script,"take":take,"source":same_file.0})).unwrap();
        let take = s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap();
        assert_eq!(take.source, Some(same_file));
        assert_eq!(take.marks[0].source_time, Tick(100));
    }

    #[test]
    fn recovery_rebinds_all_matching_candles_across_scripts_as_one_atomic_edit() {
        let mut s = Session::default();
        let original = source(&mut s, "original", 10);
        let replacement = source(&mut s, "moved", 10);
        let different = source(&mut s, "different", 20);
        let mut candles = Vec::new();
        for name in ["First", "Second"] {
            let item = s.execute("script.importText", json!({"name":name,"text":"A\nB"})).unwrap()["item"].as_u64().unwrap();
            let rows: Vec<_> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
            let take =
                s.execute("script.addTake", json!({"item":item,"source":original.0,"startLine":rows[0],"endLine":rows[1]})).unwrap()["take"].as_u64().unwrap();
            s.execute("script.addMark", json!({"item":item,"take":take,"line":rows[0],"sourceTime":100})).unwrap();
            s.execute("script.setTakeStyle", json!({"item":item,"take":take,"color":"Blue","offscreenLines":[rows[1]]})).unwrap();
            s.execute("script.setCoverage", json!({"item":item,"take":take,"startLine":rows[1],"endLine":rows[1]})).unwrap();
            candles.push((item, take));
        }
        let (item, take) = candles[0];
        let doc = s.project.item(ItemId(item)).unwrap().as_script().unwrap();
        let row = doc.lines[0].id.0;
        s.execute("script.addTake", json!({"item":item,"source":different.0,"startLine":row,"endLine":row})).unwrap();
        s.execute("project.delete", json!({"items":[original.0]})).unwrap();
        let before = s.project.clone();
        assert!(s.execute("script.rebindTake", json!({"item":item,"take":take,"source":different.0,"allMatching":true})).is_err());
        assert_eq!(s.project.as_ref(), before.as_ref(), "review must precede the whole edit");
        let result = s.execute("script.rebindTake", json!({"item":item,"take":take,"source":replacement.0,"allMatching":true})).unwrap();
        assert_eq!(result["rebound"], 2);
        for (item, take) in &candles {
            let mut expected = before.item(ItemId(*item)).unwrap().as_script().unwrap().clone();
            let candle = expected.take_mut(ScriptTakeId(*take)).unwrap();
            candle.source = Some(replacement);
            candle.source_name = "moved".into();
            assert_eq!(s.project.item(ItemId(*item)).unwrap().as_script().unwrap(), &expected);
        }
        let after = s.project.clone();
        let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        assert_eq!(&reopened.project, s.project.as_ref());
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.as_ref(), before.as_ref());
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(s.project.as_ref(), after.as_ref());
    }

    #[test]
    fn recovery_without_fingerprints_does_not_group_deleted_clips_by_name() {
        let mut s = Session::default();
        let original = source(&mut s, "clip", 10);
        let unrelated = source(&mut s, "clip", 20);
        let replacement = source(&mut s, "moved", 10);
        for item in [original, unrelated] {
            Arc::make_mut(&mut s.project).item_mut(item).unwrap().as_media_mut().unwrap().identity = None;
        }
        let item = s.execute("script.importText", json!({"name":"Unknown identities","text":"Line"})).unwrap()["item"].as_u64().unwrap();
        let row = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines[0].id.0;
        let mut takes = Vec::new();
        for source in [original, unrelated] {
            takes.push(s.execute("script.addTake", json!({"item":item,"source":source.0,"startLine":row,"endLine":row})).unwrap()["take"].as_u64().unwrap());
        }
        s.execute("project.delete", json!({"items":[original.0,unrelated.0]})).unwrap();
        let result = s.execute("script.rebindTake", json!({"item":item,"take":takes[0],"source":replacement.0,"allMatching":true})).unwrap();
        assert_eq!(result["rebound"], 1);
        let doc = s.project.item(ItemId(item)).unwrap().as_script().unwrap();
        assert_eq!(doc.take(ScriptTakeId(takes[0])).unwrap().source, Some(replacement));
        assert_eq!(doc.take(ScriptTakeId(takes[1])).unwrap().source, None);
    }

    #[test]
    fn same_item_after_forced_relink_does_not_authorize_old_marks() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Script","text":"line"})).unwrap()["item"].as_u64().unwrap();
        let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let take = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":100})).unwrap();
        Arc::make_mut(&mut s.project).item_mut(media).unwrap().as_media_mut().unwrap().identity = Some(MediaIdentity { size: 10, fingerprint: 99 });
        assert!(s.execute("script.rebindTake", json!({"item":script,"take":take,"source":media.0})).is_err());
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks.len(), 1);
        s.execute("script.rebindTake", json!({"item":script,"take":take,"source":media.0,"discardMarks":true})).unwrap();
        assert!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks.is_empty());
    }

    #[test]
    fn line_edits_and_inserts_respect_aggregate_text_budget() {
        let mut s = Session::default();
        let row = "x".repeat(ScriptDocument::MAX_LINE_BYTES - 1);
        let text = vec![row; 256].join("\n");
        assert_eq!(text.len(), ScriptDocument::MAX_TEXT_BYTES - 1);
        let script = s.execute("script.importText", json!({"name":"long","text":text})).unwrap()["item"].as_u64().unwrap();
        let lines = &s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines;
        let first = lines[0].id.0;
        let second = lines[1].id.0;
        let full = "y".repeat(ScriptDocument::MAX_LINE_BYTES);
        s.execute("script.editLine", json!({"item":script,"line":first,"text":full})).unwrap();
        let before = s.project.clone();
        assert!(s.execute("script.editLine", json!({"item":script,"line":second,"text":full})).is_err());
        assert!(s.execute("script.insertLine", json!({"item":script,"after":first,"text":"z"})).is_err());
        assert_eq!(s.project.as_ref(), before.as_ref());
    }

    #[test]
    fn shifted_source_marks_keep_same_footage_frame_and_export_selection_keeps_source() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let script = s.execute("script.importText", json!({"name":"Script","text":"line"})).unwrap()["item"].as_u64().unwrap();
        let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let take = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":4000})).unwrap();
        let before = Tick(4000);
        let shift = Tick(1000);
        Arc::make_mut(&mut s.project).shift_media_time(media, shift);
        let after = s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks[0].source_time;
        assert_eq!(after, before - shift);
        assert_eq!(after + shift, before);
        let keep = crate::project_tools::closure(&s.project, &[ItemId(script)]);
        assert!(keep.contains(&media));
    }

    #[test]
    fn shifted_out_of_range_mark_stays_signed_and_cue_reports_without_moving_monitor() {
        let mut s = Session::default();
        let media = source(&mut s, "clip", 10);
        let other = source(&mut s, "other", 20);
        let script = s.execute("script.importText", json!({"name":"Script","text":"line"})).unwrap()["item"].as_u64().unwrap();
        let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let take = s.execute("script.addTake", json!({"item":script,"source":media.0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
        let mark = s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":100})).unwrap()["mark"].as_u64().unwrap();
        Arc::make_mut(&mut s.project).shift_media_time(media, Tick(200));
        let stored = s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks[0].source_time;
        assert_eq!(stored, Tick(-100));
        s.execute("source.open", json!({"item":other.0})).unwrap();
        s.execute("source.setPlayhead", json!({"time":FrameRate::FPS_24.tick_of(10).0})).unwrap();
        let previous = (s.state.source_item, s.state.source_playhead);
        let error = s.execute("script.cueMark", json!({"item":script,"take":take,"mark":mark})).unwrap_err().to_string();
        assert!(error.contains("outside the linked source's visible span"), "{error}");
        assert_eq!((s.state.source_item, s.state.source_playhead), previous);
    }

    #[test]
    fn subclip_mark_uses_parent_media_time_with_nonzero_in() {
        let mut s = Session::default();
        let parent = source(&mut s, "parent", 10);
        let rate = FrameRate::FPS_24;
        let subclip = Arc::make_mut(&mut s.project).add_item(
            "subclip",
            Label::Blue,
            ItemKind::Subclip { parent, range: TimeRange::new(rate.tick_of(24), rate.tick_of(48)), restrict_trims: true },
            None,
        );
        let script = s.execute("script.importText", json!({"name":"Script","text":"line"})).unwrap()["item"].as_u64().unwrap();
        let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let take = s.execute("script.addTake", json!({"item":script,"source":subclip.0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
        assert!(s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":rate.tick_of(23).0})).is_err());
        let mark =
            s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":rate.tick_of(30).0})).unwrap()["mark"].as_u64().unwrap();
        let cued = s.execute("script.cueMark", json!({"item":script,"take":take,"mark":mark})).unwrap();
        assert_eq!(cued["time"], rate.tick_of(24).0, "pre-roll stops at the subclip In");
        s.execute("prefs.set", json!({"key":"playback.linedScriptPrerollSeconds","value":0.1})).unwrap();
        let cued = s.execute("script.cueLine", json!({"item":script,"take":take,"line":line})).unwrap();
        assert_eq!(cued["time"], rate.tick_of(27).0, "a fractional-frame lead-in rounds down");
        s.execute("prefs.set", json!({"key":"playback.linedScriptPrerollSeconds","value":0.0})).unwrap();
        let cued = s.execute("script.cueMark", json!({"item":script,"take":take,"mark":mark})).unwrap();
        assert_eq!(cued["time"], rate.tick_of(30).0);
        Arc::make_mut(&mut s.project).shift_media_time(parent, rate.tick_of(5));
        let shifted = s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks[0].source_time;
        assert_eq!(shifted, rate.tick_of(25));
        assert_eq!(
            s.project.item(subclip).unwrap().kind,
            ItemKind::Subclip { parent, range: TimeRange::new(rate.tick_of(19), rate.tick_of(48)), restrict_trims: true }
        );
    }

    #[test]
    fn relink_shifts_nested_subclip_take_and_both_ranges() {
        let mut s = Session::default();
        let parent = source(&mut s, "parent", 10);
        let rate = FrameRate::FPS_24;
        let first = Arc::make_mut(&mut s.project).add_item(
            "first",
            Label::Blue,
            ItemKind::Subclip { parent, range: TimeRange::new(rate.tick_of(24), rate.tick_of(48)), restrict_trims: true },
            None,
        );
        let second = Arc::make_mut(&mut s.project).add_item(
            "second",
            Label::Blue,
            ItemKind::Subclip { parent: first, range: TimeRange::new(rate.tick_of(30), rate.tick_of(24)), restrict_trims: true },
            None,
        );
        let script = s.execute("script.importText", json!({"name":"Script","text":"line"})).unwrap()["item"].as_u64().unwrap();
        let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let take = s.execute("script.addTake", json!({"item":script,"source":second.0,"startLine":line,"endLine":line})).unwrap()["take"].as_u64().unwrap();
        s.execute("script.addMark", json!({"item":script,"take":take,"line":line,"sourceTime":rate.tick_of(35).0})).unwrap();
        Arc::make_mut(&mut s.project).shift_media_time(parent, rate.tick_of(5));
        let mark = s.project.item(ItemId(script)).unwrap().as_script().unwrap().take(ScriptTakeId(take)).unwrap().marks[0].source_time;
        assert_eq!(mark, rate.tick_of(30));
        assert_eq!(
            s.project.item(first).unwrap().kind,
            ItemKind::Subclip { parent, range: TimeRange::new(rate.tick_of(19), rate.tick_of(48)), restrict_trims: true }
        );
        assert_eq!(
            s.project.item(second).unwrap().kind,
            ItemKind::Subclip { parent: first, range: TimeRange::new(rate.tick_of(25), rate.tick_of(24)), restrict_trims: true }
        );
    }

    #[test]
    fn social_media_script_roles_mode_and_markers() {
        let mut s = Session::default();
        let created = s
            .execute(
                "script.importText",
                json!({"name":"Social","text":"# Hook\n[Hook] Start strong\n- Show B-roll\n> Key idea\n[CTA] Subscribe","format":"markdown"}),
            )
            .unwrap();
        let item = created["item"].as_u64().unwrap();
        let doc = s.project.item(ItemId(item)).unwrap().as_script().unwrap();
        assert_eq!(doc.mode, ScriptMode::SocialMedia);
        let rows: Vec<_> = doc.lines.iter().map(|line| line.id.0).collect();
        assert_eq!(doc.lines[1].role.as_deref(), Some("Hook"));

        let set = s.execute("script.setRole", json!({"item":item,"line":rows[2],"endLine":rows[3],"role":"B-roll"})).unwrap();
        assert_eq!((set["lines"].as_u64(), set["role"].as_str()), (Some(2), Some("B-roll")));
        let doc = s.project.item(ItemId(item)).unwrap().as_script().unwrap();
        assert_eq!((doc.lines[2].role.as_deref(), doc.lines[3].role.as_deref()), (Some("B-roll"), Some("B-roll")));
        assert!(s.execute("script.setRole", json!({"item":item,"line":rows[3],"endLine":rows[2],"role":"Hook"})).is_err(), "reversed range is refused");
        assert!(s.execute("script.setRole", json!({"item":item,"line":rows[0],"role":"x".repeat(65)})).is_err());
        let cleared = s.execute("script.setRole", json!({"item":item,"line":rows[1],"role":null})).unwrap();
        assert!(cleared["role"].is_null());
        assert!(s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines[1].role.is_none());

        let lined = s.execute("script.setMode", json!({"item":item,"mode":"lined"})).unwrap();
        assert_eq!(lined["mode"], "lined");
        let social = s.execute("script.setMode", json!({"item":item,"mode":"socialMedia"})).unwrap();
        assert_eq!(social["mode"], "socialMedia");
        assert!(s.execute("script.setMode", json!({"item":item,"mode":"unknown"})).is_err());

        s.execute("file.newSequence", json!({"name":"Cut","width":64,"height":36,"fps":24})).unwrap();
        let sequence = s.state.active_sequence.unwrap();
        let made = s.execute("script.createMarkers", json!({"item":item,"secondsPerLine":2.0})).unwrap();
        assert_eq!(made["markers"], 5, "{made}");
        let seq = s.project.sequence(sequence).unwrap();
        let names: Vec<_> = seq.markers.iter().map(|marker| marker.name.as_str()).collect();
        assert_eq!(names, ["Chapter: Hook", "Start strong", "B-roll: Show B-roll", "B-roll: Key idea", "CTA: Subscribe"]);
        assert_eq!(seq.markers[1].comment, "Start strong");
        let step = Tick::from_seconds_f64(2.0).0;
        assert_eq!(seq.markers.iter().map(|marker| marker.start.0).collect::<Vec<_>>(), [0, step, step * 2, step * 3, step * 4]);
        s.execute("edit.undo", json!({})).unwrap();
        assert!(s.project.sequence(sequence).unwrap().markers.is_empty(), "creating markers from a script is one undo step");
        assert!(s.execute("script.createMarkers", json!({"item":item,"secondsPerLine":0.0})).is_err());
    }

    #[test]
    fn script_pacing_durations_and_paced_markers() {
        let mut s = Session::default();
        let item =
            s.execute("script.importText", json!({"name":"Paced","text":"[Hook] Open\n# Chapter\n- B-roll\nPlain","format":"markdown"})).unwrap()["item"]
                .as_u64()
                .unwrap();
        let rows: Vec<_> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let pacing = s.execute("script.setPacing", json!({"item":item,"defaultSeconds":4.0,"roleSeconds":{"Hook":2.0,"Chapter":3.0}})).unwrap();
        assert_eq!(pacing["defaultSeconds"], json!(4.0));
        assert_eq!(pacing["roleSeconds"]["Hook"], json!(2.0));
        assert!((pacing["totalSeconds"].as_f64().unwrap() - 13.0).abs() < 1e-9, "2 + 3 + 4 + 4: {pacing}");

        let set = s.execute("script.setLineDuration", json!({"item":item,"line":rows[3],"seconds":6.5})).unwrap();
        assert_eq!((set["lines"].as_u64(), set["seconds"].as_f64()), (Some(1), Some(6.5)));
        assert_eq!(s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines[3].target_seconds, Some(6.5));
        assert!(s.execute("script.setLineDuration", json!({"item":item,"line":rows[3],"seconds":0.0})).is_err());
        assert!(s.execute("script.setLineDuration", json!({"item":item,"line":rows[2],"endLine":rows[1],"seconds":2.0})).is_err());
        let cleared = s.execute("script.setLineDuration", json!({"item":item,"line":rows[3],"seconds":null})).unwrap();
        assert!(cleared["seconds"].is_null());
        assert_eq!(s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines[3].target_seconds, None);
        let removed = s.execute("script.setPacing", json!({"item":item,"roleSeconds":{"Chapter":null}})).unwrap();
        assert!(removed["roleSeconds"].get("Chapter").is_none(), "{removed}");
        assert!((removed["totalSeconds"].as_f64().unwrap() - 14.0).abs() < 1e-9, "2 + 4 + 4 + 4: {removed}");
        assert!(s.execute("script.setPacing", json!({"item":item,"roleSeconds":{" Hook ":2.0}})).is_err(), "role names must be clean");
        assert!(s.execute("script.setPacing", json!({"item":item,"defaultSeconds":0.0})).is_err());

        s.execute("file.newSequence", json!({"name":"Paced Cut","width":64,"height":36,"fps":24})).unwrap();
        let sequence = s.state.active_sequence.unwrap();
        let made = s.execute("script.createMarkers", json!({"item":item})).unwrap();
        assert_eq!(made["markers"], 4, "{made}");
        assert!((made["totalSeconds"].as_f64().unwrap() - 14.0).abs() < 1e-9, "{made}");
        let seq = s.project.sequence(sequence).unwrap();
        let tick = |seconds: f64| Tick::from_seconds_f64(seconds).0;
        let starts: Vec<i64> = seq.markers.iter().map(|marker| marker.start.0).collect();
        assert_eq!(starts, [0, tick(2.0), tick(6.0), tick(10.0)], "markers follow each line's pacing");
        let durations: Vec<i64> = seq.markers.iter().map(|marker| marker.duration.0).collect();
        assert_eq!(durations, [tick(2.0), tick(4.0), tick(4.0), tick(4.0)], "each marker spans its line's target");
    }

    #[test]
    fn script_generates_paced_captions_and_text_clips() {
        let mut s = Session::default();
        let item = s.execute("script.importText", json!({"name":"Generate","text":"[Hook] Open\n# Chapter\n- B-roll","format":"markdown"})).unwrap()["item"]
            .as_u64()
            .unwrap();
        s.execute("script.setPacing", json!({"item":item,"defaultSeconds":4.0,"roleSeconds":{"Hook":2.0,"B-roll":1.5}})).unwrap();
        s.execute("file.newSequence", json!({"name":"Social Cut","width":64,"height":36,"fps":24})).unwrap();
        let sequence = s.state.active_sequence.unwrap();
        let frames = |n: i64| FrameRate::FPS_24.tick_of(n).0;

        let captions = s.execute("script.createCaptions", json!({"item":item})).unwrap();
        assert_eq!((captions["captions"].as_u64(), captions["createdTrack"].as_bool()), (Some(3), Some(true)), "{captions}");
        assert!((captions["totalSeconds"].as_f64().unwrap() - 7.5).abs() < 1e-9, "{captions}");
        let track_id = TrackId(captions["track"].as_u64().unwrap());
        {
            let seq = s.project.sequence(sequence).unwrap();
            let track = seq.caption_track(track_id).expect("generated caption track");
            assert_eq!((track.name.as_str(), track.captions.len()), ("Script Captions", 3));
            let texts: Vec<_> = track.captions.iter().map(|caption| caption.text.as_str()).collect();
            assert_eq!(texts, ["Open", "Chapter", "B-roll"]);
            assert_eq!(track.captions.iter().map(|caption| caption.start.0).collect::<Vec<_>>(), [0, frames(48), frames(144)]);
            assert_eq!(track.captions.iter().map(|caption| caption.duration.0).collect::<Vec<_>>(), [frames(48), frames(96), frames(36)]);
        }
        assert_eq!(s.state.caption_selection.len(), 3, "the generated captions are selected");
        let again = s.execute("script.createCaptions", json!({"item":item})).unwrap();
        assert_eq!((again["track"].as_u64(), again["captions"].as_u64(), again["createdTrack"].as_bool()), (Some(track_id.0), Some(3), Some(false)));
        let seq = s.project.sequence(sequence).unwrap();
        assert_eq!(seq.caption_tracks.len(), 1, "re-running reuses the Script Captions track");
        assert_eq!(seq.caption_track(track_id).unwrap().captions.len(), 3, "re-running replaces its captions");
        assert!(s.execute("script.createCaptions", json!({"item":item,"format":"smpte"})).is_err());
        assert!(s.execute("script.createCaptions", json!({"item":item,"track":"C9"})).is_err());
        let overridden = s.execute("script.createCaptions", json!({"item":item,"secondsPerLine":1.0})).unwrap();
        assert_eq!(overridden["captions"], 3);
        let seq = s.project.sequence(sequence).unwrap();
        assert!(seq.caption_track(track_id).unwrap().captions.iter().all(|caption| caption.duration == FrameRate::FPS_24.tick_of(24)));

        let clips = s.execute("script.createClips", json!({"item":item})).unwrap();
        assert_eq!(clips["count"], 3, "{clips}");
        let clip_ids: Vec<ClipId> = clips["clips"].as_array().unwrap().iter().filter_map(Value::as_u64).map(ClipId).collect();
        assert_eq!(clip_ids.len(), 3);
        assert_eq!(s.state.selection, clip_ids, "the generated clips are selected");
        let seq = s.project.sequence(sequence).unwrap();
        let placed: Vec<_> = clip_ids.iter().filter_map(|id| seq.find_item(*id).map(|(_, item)| item.clone())).collect();
        assert_eq!(placed.len(), 3);
        assert_eq!(placed.iter().map(|clip| clip.start.0).collect::<Vec<_>>(), [0, frames(48), frames(144)]);
        assert_eq!(placed.iter().map(|clip| clip.duration.0).collect::<Vec<_>>(), [frames(48), frames(96), frames(36)]);
        assert_eq!(placed.iter().map(|clip| clip.name.as_str()).collect::<Vec<_>>(), ["Open", "Chapter", "B-roll"]);
        for clip in &placed {
            let item = s.project.item(clip.item).expect("graphic source");
            assert!(matches!(item.kind, ItemKind::Graphic { .. }), "a text graphic clip carries a Graphic item");
            let text = clip.effects.iter().find_map(|effect| effect.params.get("text")).and_then(|param| match &param.value {
                filmcraft_project::ParamValue::Text(text) => Some(text.as_str()),
                _ => None,
            });
            assert!(text.is_some(), "the graphic clip has a text layer");
        }
        s.execute("edit.undo", json!({})).unwrap();
        let seq = s.project.sequence(sequence).unwrap();
        assert!(clip_ids.iter().all(|id| seq.find_item(*id).is_none()), "creating all script clips is one undo step");
    }

    #[test]
    fn script_syncs_generated_captions_and_text_clips_in_place() {
        let mut s = Session::default();
        let item = s.execute("script.importText", json!({"name":"Sync","text":"[Hook] Open\n# Chapter\n- B-roll","format":"markdown"})).unwrap()["item"]
            .as_u64()
            .unwrap();
        let rows: Vec<u64> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        s.execute("script.setPacing", json!({"item":item,"defaultSeconds":4.0,"roleSeconds":{"Hook":2.0,"B-roll":1.5}})).unwrap();
        s.execute("file.newSequence", json!({"name":"Sync Cut","width":64,"height":36,"fps":24})).unwrap();
        let sequence = s.state.active_sequence.unwrap();
        let frames = |n: i64| FrameRate::FPS_24.tick_of(n).0;

        let captions = s.execute("script.createCaptions", json!({"item":item})).unwrap();
        let track_id = TrackId(captions["track"].as_u64().unwrap());
        let caption_ids: Vec<ClipId> = captions["captionIds"].as_array().unwrap().iter().filter_map(Value::as_u64).map(ClipId).collect();
        let clips = s.execute("script.createClips", json!({"item":item})).unwrap();
        let clip_ids: Vec<ClipId> = clips["clips"].as_array().unwrap().iter().filter_map(Value::as_u64).map(ClipId).collect();

        // User design and a manually added caption/clip must survive a sync.
        Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().caption_track_mut(track_id).unwrap().captions[0].settings = "line:80%".into();
        {
            let manual_id = ClipId(s.project.next_id);
            let manual_track = TrackId(s.project.next_id + 1);
            Arc::make_mut(&mut s.project).next_id += 2;
            let seq = Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap();
            let (_, first) = seq.find_item_mut(clip_ids[0]).unwrap();
            for effect in &mut first.effects {
                if effect.effect == filmcraft_project::graphic::TEXT_LAYER
                    && let Some(size) = effect.params.get_mut("size")
                {
                    size.value = ParamValue::Float(99.0);
                }
            }
            seq.caption_tracks.push(CaptionTrack::new(manual_track, "Manual".into(), CaptionFormat::Subtitle));
            seq.caption_track_mut(manual_track).unwrap().captions.push(Caption {
                id: manual_id,
                start: FrameRate::FPS_24.tick_of(24 * 60),
                duration: FrameRate::FPS_24.tick_of(24),
                text: "Manual caption".into(),
                speaker: None,
                cue_id: None,
                settings: String::new(),
                script: None,
            });
        }
        let manual_clip = s
            .execute("graphics.newText", json!({"text":"Manual clip","time":FrameRate::FPS_24.tick_of(24 * 80).0,"seconds":1.0,"newClip":true}))
            .unwrap()["clip"]
            .as_u64()
            .map(ClipId)
            .unwrap();

        s.execute("script.editLine", json!({"item":item,"line":rows[0],"text":"Open changed"})).unwrap();
        s.execute("script.insertLine", json!({"item":item,"after":rows[1],"text":"Inserted"})).unwrap();
        s.execute("script.deleteLine", json!({"item":item,"line":rows[2]})).unwrap();
        let before = s.project.clone();
        let synced = s.execute("script.syncGenerated", json!({"item":item})).unwrap();
        assert_eq!(synced["captions"], json!({"updated":1,"added":1,"removed":1}), "{synced}");
        assert_eq!(synced["clips"]["updated"], 1, "{synced}");
        assert_eq!(synced["clips"]["added"], 1, "{synced}");
        assert_eq!(synced["clips"]["removed"], 1, "{synced}");
        assert!((synced["totalSeconds"].as_f64().unwrap() - 10.0).abs() < 1e-9, "{synced}");

        let seq = s.project.sequence(sequence).unwrap();
        let track = seq.caption_track(track_id).unwrap();
        assert_eq!(track.captions.iter().map(|c| c.id).collect::<Vec<_>>()[..2], caption_ids[..2], "existing caption IDs stay");
        assert_eq!(track.captions.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["Open changed", "Chapter", "Inserted"]);
        assert_eq!(track.captions.iter().map(|c| c.start.0).collect::<Vec<_>>(), [0, frames(48), frames(144)]);
        assert_eq!(track.captions.iter().map(|c| c.duration.0).collect::<Vec<_>>(), [frames(48), frames(96), frames(96)]);
        assert_eq!(track.captions[0].settings, "line:80%", "caption settings are preserved");
        assert_eq!(seq.caption_tracks.iter().find(|t| t.name == "Manual").unwrap().captions[0].text, "Manual caption");

        let kept: Vec<_> = clip_ids[..2].iter().map(|id| seq.find_item(*id).unwrap().1.clone()).collect();
        assert_eq!(kept[0].name, "Open changed");
        assert_eq!(kept[0].start.0, 0);
        assert_eq!(kept[0].duration.0, frames(48));
        assert_eq!(kept[1].start.0, frames(48));
        assert_eq!(kept[1].duration.0, frames(96));
        assert!(seq.find_item(clip_ids[2]).is_none(), "the removed line's clip is deleted");
        let added: Vec<_> = seq.video_tracks.iter().flat_map(|t| &t.items).filter(|c| c.name == "Inserted").collect();
        assert_eq!(added.len(), 1);
        assert_eq!((added[0].start.0, added[0].duration.0), (frames(144), frames(96)));
        let first = seq.find_item(clip_ids[0]).unwrap().1;
        let size = first.effects.iter().find(|e| e.effect == filmcraft_project::graphic::TEXT_LAYER).unwrap().params["size"].value.clone();
        assert_eq!(size, ParamValue::Float(99.0), "text graphic design is preserved");
        assert_eq!(seq.find_item(manual_clip).unwrap().1.name, "Manual clip");

        let again = s.execute("script.syncGenerated", json!({"item":item})).unwrap();
        assert_eq!((again["captions"]["updated"].as_u64(), again["clips"]["updated"].as_u64()), (Some(0), Some(0)), "a second sync is a no-op");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.as_ref(), before.as_ref(), "one sync is one undo step");
        s.execute("edit.undo", json!({})).unwrap();
        let empty = s.execute("script.importText", json!({"name":"None","text":"A"})).unwrap()["item"].as_u64().unwrap();
        assert!(s.execute("script.syncGenerated", json!({"item":empty})).is_err(), "nothing generated yet");
    }

    #[test]
    fn script_markers_upsert_without_duplicates_and_leave_manual_markers() {
        let mut s = Session::default();
        let item = s.execute("script.importText", json!({"name":"Markers","text":"[Hook] Open\n- B-roll\n[CTA] Close","format":"markdown"})).unwrap()["item"]
            .as_u64()
            .unwrap();
        s.execute("file.newSequence", json!({"name":"Markers Cut","width":64,"height":36,"fps":24})).unwrap();
        let sequence = s.state.active_sequence.unwrap();
        let manual_id = MarkerId(s.project.next_id);
        Arc::make_mut(&mut s.project).next_id += 1;
        Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().markers.push(Marker {
            url: String::new(),
            author: "Me".into(),
            custom_color: None,
            id: manual_id,
            start: Tick(123_456_789),
            duration: Tick(42),
            name: "Manual".into(),
            comment: "Keep".into(),
            kind: MarkerKind::Comment,
            color: Label::Mango,
            script: None,
        });
        let first = s.execute("script.createMarkers", json!({"item":item})).unwrap();
        assert_eq!(
            (first["markers"].as_u64(), first["added"].as_u64(), first["updated"].as_u64(), first["removed"].as_u64()),
            (Some(3), Some(3), Some(0), Some(0)),
            "{first}"
        );
        let seq = s.project.sequence(sequence).unwrap();
        assert_eq!(seq.markers.len(), 4, "three script markers are added beside the manual marker");
        let manual = seq.markers.iter().find(|marker| marker.id == manual_id).unwrap();
        assert_eq!((manual.name.as_str(), manual.comment.as_str(), manual.script), ("Manual", "Keep", None));
        let linked: Vec<_> = seq.markers.iter().filter(|marker| marker.script.is_some_and(|link| link.script == ItemId(item))).collect();
        assert_eq!(linked.len(), 3);
        assert!(linked.iter().all(|marker| marker.script.unwrap().generated.is_some()), "script markers carry a change stamp");
        let linked_ids: Vec<_> = linked.iter().map(|marker| marker.id).collect();

        let rows: Vec<u64> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        s.execute("script.setRole", json!({"item":item,"line":rows[0],"role":"Intro"})).unwrap();
        s.execute("script.setLineDuration", json!({"item":item,"line":rows[0],"seconds":2.5})).unwrap();
        s.execute("script.editLine", json!({"item":item,"line":rows[1],"text":"New B-roll text"})).unwrap();
        let second = s.execute("script.createMarkers", json!({"item":item})).unwrap();
        assert_eq!(
            (second["markers"].as_u64(), second["added"].as_u64(), second["updated"].as_u64(), second["removed"].as_u64()),
            (Some(3), Some(0), Some(3), Some(0)),
            "{second}"
        );
        let seq = s.project.sequence(sequence).unwrap();
        assert_eq!(seq.markers.iter().filter(|marker| marker.script.is_some_and(|link| link.script == ItemId(item))).count(), 3, "no duplicate markers");
        assert_eq!(seq.markers.iter().filter(|marker| marker.id == manual_id).count(), 1);
        let after_ids: Vec<_> =
            seq.markers.iter().filter(|marker| marker.script.is_some_and(|link| link.script == ItemId(item))).map(|marker| marker.id).collect();
        assert_eq!(after_ids, linked_ids, "linked marker IDs stay across updates");
        let first_line = seq.markers.iter().find(|marker| marker.script.is_some_and(|link| link.line.0 == rows[0])).unwrap();
        assert_eq!((first_line.name.as_str(), first_line.duration), ("Intro: Open", Tick::from_seconds_f64(2.5)));
        assert_eq!(seq.markers.iter().find(|marker| marker.id == manual_id).unwrap().name, "Manual", "manual markers stay untouched");

        s.execute("script.deleteLine", json!({"item":item,"line":rows[2]})).unwrap();
        let third = s.execute("script.createMarkers", json!({"item":item})).unwrap();
        assert_eq!((third["markers"].as_u64(), third["removed"].as_u64()), (Some(2), Some(1)), "{third}");
        let seq = s.project.sequence(sequence).unwrap();
        assert_eq!(seq.markers.len(), 3, "the deleted line's marker is removed and the manual marker stays");
        assert!(seq.markers.iter().any(|marker| marker.id == manual_id));
    }

    #[test]
    fn script_markers_report_hand_edits_and_respect_conflict_policy() {
        let mut s = Session::default();
        let item = s.execute("script.importText", json!({"name":"Marker Conflicts","text":"One\nTwo","format":"markdown"})).unwrap()["item"].as_u64().unwrap();
        let rows: Vec<u64> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        s.execute("file.newSequence", json!({"name":"Marker Cut","width":64,"height":36,"fps":24})).unwrap();
        let sequence = s.state.active_sequence.unwrap();
        s.execute("script.createMarkers", json!({"item":item})).unwrap();
        let marker_id = s.project.sequence(sequence).unwrap().markers[0].id;
        {
            let seq = Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap();
            let marker = seq.markers.iter_mut().find(|marker| marker.id == marker_id).unwrap();
            marker.name = "Hand marker".into();
            marker.comment = "Edited by hand".into();
        }
        let status = s.execute("script.generatedStatus", json!({"item":item})).unwrap();
        assert_eq!(status["status"], "conflict", "{status}");
        assert_eq!(status["sequences"][0]["markers"]["edited"], 1, "{status}");
        assert_eq!(status["sequences"][0]["conflicts"][0]["reason"], "edited", "{status}");
        let before = s.project.clone();
        let err = s.execute("script.syncGenerated", json!({"item":item,"onConflict":"error"})).unwrap_err();
        assert!(err.to_string().contains("onConflict"), "{err}");
        assert_eq!(s.project.as_ref(), before.as_ref(), "error policy changes nothing");
        let skipped = s.execute("script.syncGenerated", json!({"item":item,"onConflict":"skip"})).unwrap();
        assert_eq!(skipped["markers"]["skipped"], 1, "{skipped}");
        let marker = s.project.sequence(sequence).unwrap().markers.iter().find(|m| m.id == marker_id).unwrap();
        assert_eq!((marker.name.as_str(), marker.comment.as_str()), ("Hand marker", "Edited by hand"));
        assert_eq!(skipped["sequences"][0]["conflicts"][0]["reason"], "edited", "{skipped}");
        let overwritten = s.execute("script.syncGenerated", json!({"item":item,"onConflict":"overwrite"})).unwrap();
        assert_eq!(overwritten["markers"]["updated"], 1, "{overwritten}");
        assert_eq!(overwritten["conflicts"][0]["reason"], "edited", "an overwritten conflict is still reported: {overwritten}");
        let marker = s.project.sequence(sequence).unwrap().markers.iter().find(|m| m.id == marker_id).unwrap();
        assert_eq!(marker.comment, "One");
        assert_eq!(s.execute("script.generatedStatus", json!({"item":item})).unwrap()["status"], "upToDate");
        s.execute("script.editLine", json!({"item":item,"line":rows[0],"text":"One edited"})).unwrap();
        let preview = s.execute("script.syncGenerated", json!({"item":item,"dryRun":true})).unwrap();
        assert_eq!((preview["markers"]["updated"].as_u64(), preview["markers"]["skipped"].as_u64().unwrap_or(0)), (Some(1), 0), "{preview}");
        let sequence = s.project.sequence(sequence).unwrap();
        assert_eq!(sequence.markers.iter().find(|m| m.id == marker_id).unwrap().comment, "One", "dry run leaves markers unchanged");
    }

    /// A session with a two-line script and its generated markers, captions and text clips on a sequence.
    fn sync_fixture() -> (Session, u64, Vec<u64>, ItemId, TrackId) {
        let mut s = Session::default();
        let item =
            s.execute("script.importText", json!({"name":"Sync Conflicts","text":"Hello\nWorld","format":"markdown"})).unwrap()["item"].as_u64().unwrap();
        let rows: Vec<u64> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        s.execute("file.newSequence", json!({"name":"Conflicts Cut","width":64,"height":36,"fps":24})).unwrap();
        let sequence = s.state.active_sequence.unwrap();
        s.execute("script.createMarkers", json!({"item":item})).unwrap();
        let captions = s.execute("script.createCaptions", json!({"item":item})).unwrap();
        let track_id = TrackId(captions["track"].as_u64().unwrap());
        s.execute("script.createClips", json!({"item":item})).unwrap();
        (s, item, rows, sequence, track_id)
    }

    #[test]
    fn script_sync_previews_without_editing_and_syncs_once() {
        let (mut s, item, rows, _sequence, _track_id) = sync_fixture();

        s.execute("script.editLine", json!({"item":item,"line":rows[0],"text":"Hello script"})).unwrap();
        let status = s.execute("script.generatedStatus", json!({"item":item})).unwrap();
        assert_eq!(status["status"], "stale", "{status}");
        let seq_status = &status["sequences"][0];
        assert_eq!(
            (seq_status["markers"]["stale"].as_u64(), seq_status["captions"]["stale"].as_u64(), seq_status["clips"]["stale"].as_u64()),
            (Some(1), Some(1), Some(1)),
            "{status}"
        );
        let before = s.project.clone();
        let preview = s.execute("script.syncGenerated", json!({"item":item,"dryRun":true})).unwrap();
        assert_eq!(preview["dryRun"], true);
        assert_eq!(
            (preview["markers"]["updated"].as_u64(), preview["captions"]["updated"].as_u64(), preview["clips"]["updated"].as_u64()),
            (Some(1), Some(1), Some(1)),
            "{preview}"
        );
        assert!(preview["conflicts"].as_array().unwrap().is_empty(), "{preview}");
        assert_eq!(s.project.as_ref(), before.as_ref(), "dry run changes nothing");
        let synced = s.execute("script.syncGenerated", json!({"item":item})).unwrap();
        assert_eq!(
            (synced["markers"]["updated"].as_u64(), synced["captions"]["updated"].as_u64(), synced["clips"]["updated"].as_u64()),
            (Some(1), Some(1), Some(1)),
            "{synced}"
        );
        assert_eq!(s.execute("script.generatedStatus", json!({"item":item})).unwrap()["status"], "upToDate");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.as_ref(), before.as_ref(), "syncing markers, captions and clips is one undo step");
    }

    #[test]
    fn script_sync_conflict_policies_keep_or_replace_manual_edits() {
        let (mut s, item, rows, sequence, track_id) = sync_fixture();
        s.execute("script.editLine", json!({"item":item,"line":rows[0],"text":"Hello script"})).unwrap();
        s.execute("script.syncGenerated", json!({"item":item})).unwrap();
        s.execute("edit.undo", json!({})).unwrap();

        // A hand-edited generated caption is a conflict; skip keeps it while the rest syncs.
        Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().caption_track_mut(track_id).unwrap().captions[0].text = "Hand caption".into();
        s.execute("script.editLine", json!({"item":item,"line":rows[1],"text":"World script"})).unwrap();
        let status = s.execute("script.generatedStatus", json!({"item":item})).unwrap();
        assert_eq!(status["status"], "conflict", "{status}");
        let conflicts = status["sequences"][0]["conflicts"].as_array().unwrap();
        assert!(conflicts.iter().any(|conflict| conflict["kind"] == "caption" && conflict["reason"] == "edited"), "{status}");
        let before_error = s.project.clone();
        let err = s.execute("script.syncGenerated", json!({"item":item,"onConflict":"error"})).unwrap_err();
        assert!(err.to_string().contains("onConflict"), "{err}");
        assert_eq!(s.project.as_ref(), before_error.as_ref(), "error policy changes nothing");
        let skipped = s.execute("script.syncGenerated", json!({"item":item,"onConflict":"skip"})).unwrap();
        assert_eq!((skipped["captions"]["updated"].as_u64(), skipped["captions"]["skipped"].as_u64()), (Some(1), Some(1)), "{skipped}");
        assert_eq!(skipped["markers"]["updated"], 2, "{skipped}");
        assert_eq!(skipped["clips"]["updated"], 2, "{skipped}");
        let seq = s.project.sequence(sequence).unwrap();
        let track = seq.caption_track(track_id).unwrap();
        assert_eq!(track.captions[0].text, "Hand caption", "skip preserves the hand edit");
        assert_eq!(track.captions[1].text, "World script");
        let overwritten = s.execute("script.syncGenerated", json!({"item":item,"onConflict":"overwrite"})).unwrap();
        assert_eq!(overwritten["captions"]["updated"], 1, "{overwritten}");
        assert_eq!(overwritten["conflicts"][0]["reason"], "edited", "an overwritten conflict is still reported: {overwritten}");
        let seq = s.project.sequence(sequence).unwrap();
        assert_eq!(seq.caption_track(track_id).unwrap().captions[0].text, "Hello script", "overwrite replaces the hand edit");
        assert_eq!(s.execute("script.generatedStatus", json!({"item":item})).unwrap()["status"], "upToDate");
    }

    #[test]
    fn script_sync_claims_matching_old_outputs_and_flags_changed_ones() {
        let (mut s, item, _rows, sequence, track_id) = sync_fixture();

        // An old output without a stamp is untracked until rewritten; mismatching content is a conflict.
        {
            let track = Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().caption_track_mut(track_id).unwrap();
            track.captions[0].script.as_mut().unwrap().generated = None;
        }
        let status = s.execute("script.generatedStatus", json!({"item":item})).unwrap();
        assert_eq!(status["sequences"][0]["captions"]["untracked"], 1, "{status}");
        assert!(status["sequences"][0]["conflicts"].as_array().unwrap().is_empty(), "{status}");
        assert_eq!(status["status"], "stale", "{status}");
        assert_eq!(s.execute("script.syncGenerated", json!({"item":item})).unwrap()["conflicts"].as_array().unwrap().len(), 0);
        let stamped = s.project.sequence(sequence).unwrap().caption_track(track_id).unwrap().captions[0].script.unwrap();
        assert!(stamped.generated.is_some(), "a matching untracked output is claimed with a stamp");
        assert_eq!(s.execute("script.generatedStatus", json!({"item":item})).unwrap()["status"], "upToDate");

        {
            let track = Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().caption_track_mut(track_id).unwrap();
            track.captions[0].text = "Old caption".into();
            track.captions[0].script.as_mut().unwrap().generated = None;
        }
        let status = s.execute("script.generatedStatus", json!({"item":item})).unwrap();
        assert_eq!(status["status"], "conflict", "{status}");
        assert!(status["sequences"][0]["conflicts"].as_array().unwrap().iter().any(|conflict| conflict["reason"] == "untracked"), "{status}");
        let skipped = s.execute("script.syncGenerated", json!({"item":item,"onConflict":"skip"})).unwrap();
        assert_eq!(skipped["captions"]["skipped"], 1, "{skipped}");
        assert_eq!(s.project.sequence(sequence).unwrap().caption_track(track_id).unwrap().captions[0].text, "Old caption");
    }

    #[test]
    fn script_sync_targets_named_sequence_outputs_and_all_sequences() {
        let mut s = Session::default();
        let item = s.execute("script.importText", json!({"name":"Multi","text":"One\nTwo","format":"markdown"})).unwrap()["item"].as_u64().unwrap();
        let rows: Vec<u64> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        s.execute("file.newSequence", json!({"name":"Sequence A","width":64,"height":36,"fps":24})).unwrap();
        let seq_a = s.state.active_sequence.unwrap();
        s.execute("script.createMarkers", json!({"item":item})).unwrap();
        s.execute("script.createCaptions", json!({"item":item})).unwrap();
        s.execute("file.newSequence", json!({"name":"Sequence B","width":64,"height":36,"fps":24})).unwrap();
        let seq_b = s.state.active_sequence.unwrap();
        s.execute("script.createMarkers", json!({"item":item})).unwrap();
        s.execute("script.createCaptions", json!({"item":item})).unwrap();

        let clips_a = s.execute("script.createClips", json!({"item":item,"sequence":seq_a.0})).unwrap();
        assert_eq!(clips_a["sequence"], seq_a.0, "{clips_a}");
        assert_eq!(s.state.active_sequence, Some(seq_b), "clips on a named sequence keep the open sequence active");
        let script_clips = |s: &Session, sequence: ItemId| {
            s.project
                .sequence(sequence)
                .unwrap()
                .video_tracks
                .iter()
                .flat_map(|track| &track.items)
                .filter(|clip| clip.graphic.as_ref().and_then(|meta| meta.script).is_some_and(|link| link.script == ItemId(item)))
                .count()
        };
        assert_eq!(script_clips(&s, seq_a), 2);
        assert_eq!(script_clips(&s, seq_b), 0);
        let clips_b = s.execute("script.createClips", json!({"item":item})).unwrap();
        assert_eq!(clips_b["sequence"], seq_b.0, "{clips_b}");

        s.execute("script.editLine", json!({"item":item,"line":rows[0],"text":"One edited"})).unwrap();
        let status = s.execute("script.generatedStatus", json!({"item":item,"targets":"all"})).unwrap();
        assert_eq!((status["targets"].as_str(), status["status"].as_str()), (Some("all"), Some("stale")), "{status}");
        assert_eq!(status["sequences"].as_array().unwrap().len(), 2, "{status}");
        let before = s.project.clone();
        let preview = s.execute("script.syncGenerated", json!({"item":item,"targets":"all","dryRun":true})).unwrap();
        assert_eq!(
            (preview["markers"]["updated"].as_u64(), preview["captions"]["updated"].as_u64(), preview["clips"]["updated"].as_u64()),
            (Some(2), Some(2), Some(2)),
            "{preview}"
        );
        assert_eq!(s.project.as_ref(), before.as_ref(), "dry run across sequences changes nothing");
        assert!(s.execute("script.syncGenerated", json!({"item":item,"sequence":seq_a.0,"targets":"all"})).is_err());

        let synced_a = s.execute("script.syncGenerated", json!({"item":item,"sequence":seq_a.0})).unwrap();
        assert_eq!(synced_a["sequence"], seq_a.0, "{synced_a}");
        assert_eq!(
            (synced_a["markers"]["updated"].as_u64(), synced_a["captions"]["updated"].as_u64(), synced_a["clips"]["updated"].as_u64()),
            (Some(1), Some(1), Some(1)),
            "{synced_a}"
        );
        assert_eq!(s.state.active_sequence, Some(seq_b), "a named sync keeps the open sequence active");
        let caption_text = |s: &Session, sequence: ItemId| s.project.sequence(sequence).unwrap().caption_tracks[0].captions[0].text.clone();
        assert_eq!(caption_text(&s, seq_a), "One edited");
        assert_eq!(caption_text(&s, seq_b), "One", "the unnamed sequence is untouched");
        let synced_all = s.execute("script.syncGenerated", json!({"item":item,"targets":"all"})).unwrap();
        assert_eq!(
            (synced_all["markers"]["updated"].as_u64(), synced_all["captions"]["updated"].as_u64(), synced_all["clips"]["updated"].as_u64()),
            (Some(1), Some(1), Some(1)),
            "{synced_all}"
        );
        assert_eq!(synced_all["sequences"].as_array().unwrap().len(), 2, "{synced_all}");
        assert_eq!(caption_text(&s, seq_b), "One edited");
        assert_eq!(s.execute("script.generatedStatus", json!({"item":item,"targets":"all"})).unwrap()["status"], "upToDate");
    }

    #[test]
    fn script_sync_refuses_locked_tracks_without_changes() {
        let mut s = Session::default();
        let item = s.execute("script.importText", json!({"name":"Locked","text":"One","format":"markdown"})).unwrap()["item"].as_u64().unwrap();
        let rows: Vec<u64> = s.project.item(ItemId(item)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        s.execute("file.newSequence", json!({"name":"Locked Cut","width":64,"height":36,"fps":24})).unwrap();
        let sequence = s.state.active_sequence.unwrap();
        s.execute("script.createMarkers", json!({"item":item})).unwrap();
        let captions = s.execute("script.createCaptions", json!({"item":item})).unwrap();
        let track_id = TrackId(captions["track"].as_u64().unwrap());
        s.execute("script.createClips", json!({"item":item})).unwrap();
        s.execute("script.editLine", json!({"item":item,"line":rows[0],"text":"One edited"})).unwrap();
        Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().caption_track_mut(track_id).unwrap().locked = true;
        let before = s.project.clone();
        let err = s.execute("script.syncGenerated", json!({"item":item})).unwrap_err();
        assert!(err.to_string().contains("locked"), "{err}");
        assert_eq!(s.project.as_ref(), before.as_ref(), "a locked caption track refuses the whole sync");
        Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().caption_track_mut(track_id).unwrap().locked = false;
        Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().video_tracks[0].locked = true;
        let before_video = s.project.clone();
        let err = s.execute("script.syncGenerated", json!({"item":item})).unwrap_err();
        assert!(err.to_string().contains("locked"), "{err}");
        assert_eq!(s.project.as_ref(), before_video.as_ref(), "a locked video track refuses the whole sync");
        Arc::make_mut(&mut s.project).sequence_mut(sequence).unwrap().video_tracks[0].locked = false;
        let synced = s.execute("script.syncGenerated", json!({"item":item})).unwrap();
        assert_eq!(
            (synced["markers"]["updated"].as_u64(), synced["captions"]["updated"].as_u64(), synced["clips"]["updated"].as_u64()),
            (Some(1), Some(1), Some(1)),
            "{synced}"
        );
    }

    #[test]
    fn script_media_links_plan_and_persist_through_edits() {
        let mut s = Session::default();
        let clip = source(&mut s, "B-roll clip", 10);
        let script =
            s.execute("script.importText", json!({"name":"Short","text":"[Hook] Intro\n- Show B-roll\n[CTA] End","format":"markdown"})).unwrap()["item"]
                .as_u64()
                .unwrap();
        let lines: Vec<u64> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        assert_eq!(lines.len(), 3);
        let linked = s.execute("script.linkMedia", json!({"item":script,"line":lines[1],"source":clip.0,"sourceIn":24,"duration":48})).unwrap();
        assert_eq!((linked["line"].as_u64(), linked["source"].as_u64(), linked["name"].as_str()), (Some(lines[1]), Some(clip.0), Some("B-roll clip")));
        let doc = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        doc.validate().unwrap();
        let link = doc.line_media(ScriptLineId(lines[1])).expect("line media link");
        assert_eq!(link.source, Some(clip));
        assert_eq!(link.source_name, "B-roll clip");
        assert_eq!((link.source_in, link.duration), (Some(Tick(24)), Some(Tick(48))));
        assert!(link.source_identity.is_some(), "the link keeps the source identity for relink checks");

        // The link survives save/reopen in camelCase JSON with optional fields omitted when unset.
        let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        assert_eq!(reopened.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[1].media, Some(link.clone()));
        let bare = serde_json::to_value(&ScriptMediaLink {
            source: Some(clip),
            source_name: "B-roll clip".into(),
            source_in: None,
            duration: None,
            source_identity: None,
        })
        .unwrap();
        assert_eq!(bare["sourceName"], "B-roll clip");
        assert!(bare.get("sourceIn").is_none() && bare.get("duration").is_none() && bare.get("sourceIdentity").is_none(), "{bare}");
        let old_row = serde_json::from_value::<ScriptLine>(json!({"id":1,"text":"Old"})).unwrap();
        assert!(old_row.media.is_none(), "scripts saved before media links read with no media");

        let plan = s.execute("script.shootingPlan", json!({"item":script})).unwrap();
        assert_eq!(plan["totalSeconds"].as_f64(), Some(15.0));
        assert_eq!(
            (
                &plan["counts"]["lines"],
                &plan["counts"]["broll"],
                &plan["counts"]["linked"],
                &plan["counts"]["brollLinked"],
                &plan["counts"]["missing"],
                &plan["counts"]["unlinked"]
            ),
            (&json!(3), &json!(1), &json!(1), &json!(1), &json!(0), &json!(2)),
            "{plan}"
        );
        let middle = &plan["lines"][1];
        assert_eq!(middle["line"], json!(lines[1]));
        assert_eq!(middle["role"], json!("B-roll"));
        assert_eq!(middle["isBroll"], json!(true));
        assert_eq!(middle["status"], json!("linked"));
        assert_eq!(middle["sourceName"], json!("B-roll clip"));
        assert_eq!(middle["sourceIn"], json!(24));
        assert_eq!(middle["duration"], json!(48));
        assert_eq!((middle["startSeconds"].as_f64(), middle["endSeconds"].as_f64()), (Some(5.0), Some(10.0)));

        // Hostile or unknown values are refused without changing the script.
        let before = s.project.clone();
        for params in [
            json!({"item":script,"line":lines[1],"source":script}),
            json!({"item":script,"line":999999,"source":clip.0}),
            json!({"item":script,"line":lines[1],"source":clip.0,"sourceIn":5 * TICKS_PER_SECOND}),
            json!({"item":script,"line":lines[1],"source":clip.0,"sourceIn":-1}),
            json!({"item":script,"line":lines[1],"source":clip.0,"duration":0}),
            json!({"item":script,"line":lines[1],"source":clip.0,"duration":-4}),
        ] {
            assert!(s.execute("script.linkMedia", params.clone()).is_err(), "{params}");
            assert_eq!(s.project.as_ref(), before.as_ref());
        }

        // Deleting the linked item keeps the name and detaches the source so the row reads as missing.
        s.execute("project.delete", json!({"items":[clip.0]})).unwrap();
        let doc = s.project.item(ItemId(script)).unwrap().as_script().unwrap();
        let detached = doc.line_media(ScriptLineId(lines[1])).expect("missing link stays for relinking");
        assert_eq!((detached.source, detached.source_name.as_str()), (None, "B-roll clip"));
        let plan = s.execute("script.shootingPlan", json!({"item":script})).unwrap();
        assert_eq!((&plan["counts"]["linked"], &plan["counts"]["missing"], &plan["counts"]["brollLinked"]), (&json!(0), &json!(1), &json!(0)));
        assert_eq!(plan["lines"][1]["status"], json!("missing"));
        assert!(s.execute("script.unlinkMedia", json!({"item":script,"line":lines[1]})).is_ok());
        assert!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().line_media(ScriptLineId(lines[1])).is_none());
        assert!(s.execute("script.unlinkMedia", json!({"item":script,"line":lines[1]})).is_err());
    }

    #[test]
    fn script_insert_media_places_linked_clips_in_one_undo_and_clamps_short_media() {
        let mut s = Session::default();
        let clip = source(&mut s, "B-roll clip", 10);
        // A finite movie length makes the inserted span clamp to the remaining media.
        Arc::make_mut(&mut s.project).item_mut(clip).and_then(filmcraft_project::ProjectItem::as_media_mut).unwrap().info.kind =
            filmcraft_media::MediaKind::Movie;
        let script = s.execute("script.importText", json!({"name":"B-roll","text":"[Hook] One\n- Two\n[CTA] Three","format":"markdown"})).unwrap()["item"]
            .as_u64()
            .unwrap();
        let lines: Vec<u64> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let active = s.execute("file.newSequence", json!({"name":"Active Cut","width":64,"height":36,"fps":24})).unwrap()["sequence"].as_u64().unwrap();
        let named = s.execute("file.newSequence", json!({"name":"B-roll Cut","width":64,"height":36,"fps":24})).unwrap()["sequence"].as_u64().unwrap();
        s.execute("sequence.open", json!({"item":active})).unwrap();
        s.execute("script.linkMedia", json!({"item":script,"line":lines[0],"source":clip.0})).unwrap();
        s.execute("script.linkMedia", json!({"item":script,"line":lines[1],"source":clip.0,"sourceIn":4 * TICKS_PER_SECOND})).unwrap();
        let before_active = s.state.active_sequence;
        let steps = s.history.undo.len();
        let inserted = s.execute("script.insertMedia", json!({"item":script,"sequence":named})).unwrap();
        assert_eq!(s.state.active_sequence, before_active, "inserting into a named sequence keeps the open sequence active");
        assert_eq!(
            (inserted["inserted"].as_u64(), inserted["missing"].as_u64(), inserted["skipped"].as_u64(), inserted["shorter"].as_u64()),
            (Some(2), Some(0), Some(0), Some(1)),
            "{inserted}"
        );
        assert_eq!(inserted["items"].as_array().unwrap().len(), 2);
        assert_eq!(s.history.undo.len(), steps + 1, "all clips and the new track are one undo step");
        assert_eq!(s.history.undo.last().map(|step| step.0.as_str()), Some("Insert Script Media"));
        let sequence = s.project.sequence(ItemId(named)).unwrap();
        assert!(s.project.sequence(ItemId(active)).unwrap().video_tracks.iter().all(|track| track.items.is_empty()), "the open sequence is untouched");
        let track = sequence.video_tracks.iter().find(|track| track.name == "B-roll").expect("B-roll track");
        assert_eq!(track.items.len(), 2);
        let (first, second) = (&track.items[0], &track.items[1]);
        assert_eq!(first.item, clip);
        assert_eq!(second.item, clip);
        assert_eq!((first.start.0, first.duration.0), (0, 5 * TICKS_PER_SECOND));
        assert_eq!((second.start.0, second.duration.0), (5 * TICKS_PER_SECOND, TICKS_PER_SECOND), "the short source ends at its media limit");
        assert_eq!(inserted["items"][1]["short"], json!(true));
        assert!(sequence.audio_tracks.iter().all(|track| track.name != "B-roll Audio"), "audio is not placed unless asked");
        // A named line filter inserts on that line's timing; a filter naming an unlinked line inserts nothing and says so.
        let only_cta = s.execute("script.insertMedia", json!({"item":script,"sequence":named,"lines":[lines[2]],"video":true,"audio":true})).unwrap();
        assert_eq!((only_cta["inserted"].as_u64(), only_cta["skipped"].as_u64()), (Some(0), Some(1)), "{only_cta}");
        let sequence = s.project.sequence(ItemId(named)).unwrap();
        assert_eq!(sequence.video_tracks.iter().find(|track| track.name == "B-roll").unwrap().items.len(), 2);
        assert!(sequence.audio_tracks.iter().all(|track| track.items.is_empty()), "no clips are placed for an unlinked filter");
        s.execute("edit.undo", json!({})).unwrap();
        let sequence = s.project.sequence(ItemId(named)).unwrap();
        assert!(sequence.video_tracks.iter().all(|track| track.name != "B-roll"), "undo removes the created track and its clips");
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(s.project.sequence(ItemId(named)).unwrap().video_tracks.iter().find(|track| track.name == "B-roll").unwrap().items.len(), 2);
        for params in [
            json!({"item":script,"sequence":named,"video":false,"audio":false}),
            json!({"item":script,"sequence":named,"lines":[]}),
            json!({"item":script,"sequence":named,"lines":[999999]}),
            json!({"item":script,"sequence":named,"track":"V99"}),
            json!({"item":script,"sequence":named,"video":"yes"}),
            json!({"item":script,"sequence":999999}),
        ] {
            let before = s.project.clone();
            assert!(s.execute("script.insertMedia", params.clone()).is_err(), "{params}");
            assert_eq!(s.project.as_ref(), before.as_ref());
        }
    }

    #[test]
    fn script_insert_media_places_audio_only_and_rejects_unlinked_scripts() {
        let mut s = Session::default();
        let clip = source(&mut s, "Tone", 11);
        let script = s.execute("script.importText", json!({"name":"Audio","text":"[Hook] Voice","format":"markdown"})).unwrap()["item"].as_u64().unwrap();
        let line = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[0].id.0;
        let sequence = s.execute("file.newSequence", json!({"name":"Cut","width":64,"height":36,"fps":24})).unwrap()["sequence"].as_u64().unwrap();
        let before = s.project.clone();
        let err = s.execute("script.insertMedia", json!({"item":script})).unwrap_err();
        assert!(err.to_string().contains("no linked media"), "{err}");
        assert_eq!(s.project.as_ref(), before.as_ref());
        s.execute("script.linkMedia", json!({"item":script,"line":line,"source":clip.0})).unwrap();
        let inserted = s.execute("script.insertMedia", json!({"item":script,"video":false,"audio":true})).unwrap();
        assert_eq!((inserted["inserted"].as_u64(), inserted["shorter"].as_u64()), (Some(1), Some(0)), "{inserted}");
        let q = s.project.sequence(ItemId(sequence)).unwrap();
        assert!(q.video_tracks.iter().all(|track| track.items.is_empty()), "video was not requested");
        let track = q.audio_tracks.iter().find(|track| track.name == "B-roll Audio").expect("B-roll audio track");
        assert_eq!(track.items.len(), 1);
        assert_eq!((track.items[0].start.0, track.items[0].duration.0), (0, 5 * TICKS_PER_SECOND));
        assert_eq!(track.items[0].script.unwrap().line, ScriptLineId(line), "audio-only inserted clips are linked to their script line");
        assert!(q.audio_tracks.iter().all(|track| track.items.is_empty() || track.name == "B-roll Audio"));
    }

    fn linked_broll_session() -> (Session, u64, Vec<u64>, u64, ItemId) {
        let mut s = Session::default();
        let clip = source(&mut s, "B-roll clip", 10);
        let script = s.execute("script.importText", json!({"name":"B-roll Sync","text":"[Hook] One\n- Two\n[CTA] Three","format":"markdown"})).unwrap()["item"]
            .as_u64()
            .unwrap();
        let lines: Vec<u64> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let seq = s.execute("file.newSequence", json!({"name":"Cut","width":64,"height":36,"fps":24})).unwrap()["sequence"].as_u64().unwrap();
        s.execute("script.linkMedia", json!({"item":script,"line":lines[0],"source":clip.0})).unwrap();
        s.execute("script.linkMedia", json!({"item":script,"line":lines[1],"source":clip.0})).unwrap();
        let inserted = s.execute("script.insertMedia", json!({"item":script})).unwrap();
        assert_eq!(inserted["inserted"].as_u64(), Some(2));
        (s, script, lines, seq, clip)
    }

    fn broll_track(s: &Session, seq: u64) -> filmcraft_project::Track {
        s.project.sequence(ItemId(seq)).unwrap().video_tracks.iter().find(|track| track.name == "B-roll").unwrap().clone()
    }

    #[test]
    fn script_insert_media_links_clips_and_sync_media_retimes_them() {
        let (mut s, script, lines, seq, _) = linked_broll_session();
        let track = broll_track(&s, seq);
        let clip_ids: Vec<u64> = track.items.iter().map(|clip| clip.id.0).collect();
        assert_eq!(track.items[0].script.unwrap().script, ItemId(script));
        assert_eq!(track.items[0].script.unwrap().line, ScriptLineId(lines[0]));
        assert_eq!(track.items[1].script.unwrap().line, ScriptLineId(lines[1]));
        assert!(track.items[0].script.unwrap().generated.is_some(), "inserted B-roll clips carry a timing/source stamp");

        // Changing a line target duration moves the following line and retimes both clips; dryRun previews without editing.
        s.execute("script.setLineDuration", json!({"item":script,"line":lines[0],"seconds":2.0})).unwrap();
        let before = s.project.clone();
        let preview = s.execute("script.syncMedia", json!({"item":script,"dryRun":true})).unwrap();
        assert_eq!((preview["updated"].as_u64(), preview["added"].as_u64(), preview["removed"].as_u64()), (Some(2), Some(0), Some(0)), "{preview}");
        assert_eq!(preview["conflicts"].as_array().unwrap().len(), 0);
        assert_eq!(s.project.as_ref(), before.as_ref(), "dryRun changes nothing");
        let steps = s.history.undo.len();
        let retimed = s.execute("script.syncMedia", json!({"item":script})).unwrap();
        assert_eq!((retimed["updated"].as_u64(), retimed["added"].as_u64(), retimed["removed"].as_u64()), (Some(2), Some(0), Some(0)), "{retimed}");
        assert_eq!(s.history.undo.len(), steps + 1, "one undo step retimes all linked B-roll clips");
        let track = broll_track(&s, seq);
        assert_eq!(track.items.iter().map(|clip| clip.id.0).collect::<Vec<_>>(), clip_ids, "clips keep their IDs");
        assert_eq!((track.items[0].start.0, track.items[0].duration.0), (0, 2 * TICKS_PER_SECOND));
        assert_eq!((track.items[1].start.0, track.items[1].duration.0), (2 * TICKS_PER_SECOND, 5 * TICKS_PER_SECOND));

        // Saved projects keep the B-roll link on the track item.
        let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        let saved = reopened.project.sequence(ItemId(seq)).unwrap().video_tracks.iter().find(|track| track.name == "B-roll").unwrap();
        assert!(saved.items.iter().any(|clip| clip.script.is_some_and(|link| link.script == ItemId(script) && link.line == ScriptLineId(lines[1]))));
    }

    #[test]
    fn script_sync_media_adds_new_lines_removes_unlinked_lines_and_refuses_locked_tracks() {
        let (mut s, script, lines, seq, clip) = linked_broll_session();
        let original_ids: Vec<u64> = broll_track(&s, seq).items.iter().map(|clip| clip.id.0).collect();
        // Linking another line then syncing adds its missing B-roll on the existing B-roll track.
        s.execute("script.linkMedia", json!({"item":script,"line":lines[2],"source":clip.0})).unwrap();
        let added = s.execute("script.syncMedia", json!({"item":script})).unwrap();
        assert_eq!((added["updated"].as_u64(), added["added"].as_u64(), added["removed"].as_u64()), (Some(0), Some(1), Some(0)), "{added}");
        let track = broll_track(&s, seq);
        assert_eq!(track.items.len(), 3);
        assert_eq!(track.items[2].script.unwrap().line, ScriptLineId(lines[2]));
        assert_eq!((track.items[2].start.0, track.items[2].duration.0), (10 * TICKS_PER_SECOND, 5 * TICKS_PER_SECOND));
        // Unlinking a line removes its linked B-roll clip on the next sync.
        s.execute("script.unlinkMedia", json!({"item":script,"line":lines[1]})).unwrap();
        let removed = s.execute("script.syncMedia", json!({"item":script})).unwrap();
        assert_eq!(removed["removed"].as_u64(), Some(1), "{removed}");
        let track = broll_track(&s, seq);
        assert_eq!(track.items.len(), 2);
        assert!(track.items.iter().all(|clip| clip.id.0 != original_ids[1]), "the unlinked line's clip is removed");
        assert!(track.items.iter().any(|clip| clip.id.0 == original_ids[0]));
        // Locked B-roll tracks refuse syncing without changing anything.
        Arc::make_mut(&mut s.project).sequence_mut(ItemId(seq)).unwrap().video_tracks.iter_mut().find(|track| track.name == "B-roll").unwrap().locked = true;
        s.execute("script.setLineDuration", json!({"item":script,"line":lines[0],"seconds":2.0})).unwrap();
        let before = s.project.clone();
        let err = s.execute("script.syncMedia", json!({"item":script})).unwrap_err();
        assert!(err.to_string().contains("locked"), "{err}");
        assert_eq!(s.project.as_ref(), before.as_ref());
    }

    #[test]
    fn script_sync_media_reports_hand_edits_and_obeys_conflict_policy() {
        let (mut s, script, lines, seq, _) = linked_broll_session();
        let clip_ids: Vec<u64> = broll_track(&s, seq).items.iter().map(|clip| clip.id.0).collect();
        {
            let track = Arc::make_mut(&mut s.project).sequence_mut(ItemId(seq)).unwrap().video_tracks.iter_mut().find(|track| track.name == "B-roll").unwrap();
            track.items[1].start = Tick(7 * TICKS_PER_SECOND);
        }
        s.execute("script.setLineDuration", json!({"item":script,"line":lines[0],"seconds":2.0})).unwrap();
        let before = s.project.clone();
        let err = s.execute("script.syncMedia", json!({"item":script,"onConflict":"error"})).unwrap_err();
        assert!(err.to_string().contains("onConflict"), "{err}");
        assert_eq!(s.project.as_ref(), before.as_ref());
        let kept = s.execute("script.syncMedia", json!({"item":script,"onConflict":"skip"})).unwrap();
        assert_eq!((kept["updated"].as_u64(), kept["skipped"].as_u64()), (Some(1), Some(1)), "{kept}");
        assert_eq!(kept["conflicts"].as_array().unwrap().len(), 1);
        assert_eq!(kept["conflicts"][0]["kind"], "broll");
        assert_eq!(kept["conflicts"][0]["id"], json!(clip_ids[1]));
        assert_eq!(kept["conflicts"][0]["reason"], "edited");
        let track = broll_track(&s, seq);
        assert_eq!((track.items[0].start.0, track.items[0].duration.0), (0, 2 * TICKS_PER_SECOND));
        assert_eq!((track.items[1].start.0, track.items[1].id.0), (7 * TICKS_PER_SECOND, clip_ids[1]), "skip keeps the hand-moved clip");
        let overwritten = s.execute("script.syncMedia", json!({"item":script,"onConflict":"overwrite"})).unwrap();
        assert_eq!((overwritten["updated"].as_u64(), overwritten["skipped"].as_u64()), (Some(1), Some(0)), "{overwritten}");
        assert_eq!(overwritten["conflicts"].as_array().unwrap().len(), 1, "the conflict stays reported even when overwritten");
        let track = broll_track(&s, seq);
        assert_eq!((track.items[1].start.0, track.items[1].duration.0, track.items[1].id.0), (2 * TICKS_PER_SECOND, 5 * TICKS_PER_SECOND, clip_ids[1]));
    }

    #[test]
    fn script_suggest_media_ranks_text_role_and_linked_media_matches() {
        let mut s = Session::default();
        let beach1 = source(&mut s, "Beach_B-roll_01.mp4", 10);
        let beach2 = source(&mut s, "Beach_B-roll_02.mp4", 11);
        let kitchen = source(&mut s, "Kitchen_Cooking_01.mp4", 12);
        let kitchen_alt = source(&mut s, "Kitchen_Tools.mp4", 13);
        let offline = source(&mut s, "Beach_Offline.mp4", 14);
        {
            let project = Arc::make_mut(&mut s.project);
            project.item_mut(kitchen).unwrap().metadata.insert("Description".into(), "Close-up recipe prep".into());
            project.item_mut(offline).unwrap().as_media_mut().unwrap().offline = true;
        }
        let script = s
            .execute("script.importText", json!({"name":"Suggest","text":"[Hook] Welcome\n- Beach b-roll opener\n- Beach waves at sunset\n- Kitchen recipe closeup\n[CTA] Subscribe","format":"markdown"}))
            .unwrap()["item"]
            .as_u64()
            .unwrap();
        let lines: Vec<u64> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        s.execute("script.linkMedia", json!({"item":script,"line":lines[1],"source":beach2.0})).unwrap();
        let before = s.project.clone();
        let result = s.execute("script.suggestMedia", json!({"item":script})).unwrap();
        assert_eq!(s.project.as_ref(), before.as_ref(), "suggestions never change the project");
        assert_eq!((result["lineCount"].as_u64(), result["count"].as_u64()), (Some(2), Some(3)), "{result}");
        let suggestions = result["suggestions"].as_array().unwrap();
        assert_eq!(suggestions[0]["line"], json!(lines[2]), "only unlinked B-roll lines are suggested by default");
        let beach = &suggestions[0]["candidates"][0];
        assert_eq!((beach["item"].as_u64(), beach["name"].as_str()), (Some(beach1.0), Some("Beach_B-roll_01.mp4")), "{beach}");
        assert!(beach["score"].as_u64().unwrap() >= 4, "{beach}");
        let beach_reasons = beach["reasons"].as_array().unwrap().iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" | ");
        assert!(beach_reasons.contains("Matches line text: beach") && beach_reasons.contains("Related to linked media"), "{beach_reasons}");
        assert_eq!(suggestions[1]["line"], json!(lines[3]));
        let kitchen_candidates = suggestions[1]["candidates"].as_array().unwrap();
        assert_eq!(kitchen_candidates[0]["item"].as_u64(), Some(kitchen.0), "{kitchen_candidates:?}");
        assert_eq!(kitchen_candidates[1]["item"].as_u64(), Some(kitchen_alt.0), "{kitchen_candidates:?}");
        let kitchen_reasons = kitchen_candidates[0]["reasons"].as_array().unwrap().iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" | ");
        assert!(kitchen_reasons.contains("recipe"), "metadata values participate: {kitchen_reasons}");
        assert!(
            suggestions
                .iter()
                .flat_map(|row| row["candidates"].as_array().unwrap())
                .all(|candidate| candidate["item"] != json!(beach2.0) && candidate["item"] != json!(offline.0)),
            "already linked and offline media are not suggested"
        );

        let limited = s.execute("script.suggestMedia", json!({"item":script,"line":lines[3],"limit":1})).unwrap();
        assert_eq!((limited["lineCount"].as_u64(), limited["count"].as_u64()), (Some(1), Some(1)), "{limited}");
        assert_eq!(limited["suggestions"][0]["candidates"].as_array().unwrap().len(), 1);
        let explicit = s.execute("script.suggestMedia", json!({"item":script,"line":lines[0]})).unwrap();
        assert_eq!((explicit["lineCount"].as_u64(), explicit["count"].as_u64()), (Some(1), Some(0)), "{explicit}");
        for params in [
            json!({"item":script,"limit":0}),
            json!({"item":script,"limit":21}),
            json!({"item":script,"limit":"five"}),
            json!({"item":script,"line":999999}),
            json!({"item":script,"line":0}),
        ] {
            assert!(s.execute("script.suggestMedia", params.clone()).is_err(), "{params}");
            assert_eq!(s.project.as_ref(), before.as_ref());
        }
    }

    #[test]
    fn script_shooting_plan_tracks_shot_flags_and_exports_text() {
        let (mut s, script, lines, _, _) = linked_broll_session();
        let plan = s.execute("script.shootingPlan", json!({"item":script})).unwrap();
        assert_eq!((plan["counts"]["shot"].as_u64(), plan["lines"][0]["shot"].as_bool()), (Some(0), Some(false)));
        let marked = s.execute("script.setShot", json!({"item":script,"line":lines[1],"endLine":lines[2],"shot":true})).unwrap();
        assert_eq!((marked["lines"].as_u64(), marked["shot"].as_bool()), (Some(2), Some(true)), "{marked}");
        let plan = s.execute("script.shootingPlan", json!({"item":script})).unwrap();
        assert_eq!((plan["counts"]["shot"].as_u64(), plan["counts"]["brollShot"].as_u64()), (Some(2), Some(1)), "{plan}");
        assert_eq!(plan["lines"].as_array().unwrap().iter().map(|line| line["shot"].as_bool().unwrap()).collect::<Vec<_>>(), vec![false, true, true]);

        let text = s.execute("script.shootingPlanText", json!({"item":script})).unwrap();
        assert_eq!(text["format"], "text");
        let body = text["text"].as_str().unwrap_or("");
        assert!(body.contains("Shooting plan") && body.contains("Lines: 3") && body.contains("B-roll: 1"), "{body}");
        assert!(body.contains("Shot: 2/3") && body.contains("(5.0 s)"), "{body}");
        assert!(body.contains("[ ] 0.0–5.0 s · Hook: One · Media: B-roll clip"), "{body}");
        assert!(body.contains("[x] 5.0–10.0 s · B-roll: Two · Media: B-roll clip"), "{body}");
        assert!(body.contains("[x] 10.0–15.0 s · CTA: Three · No linked media"), "{body}");
        assert_eq!(text["lines"].as_array().unwrap().len(), 3);
        let markdown = s.execute("script.shootingPlanText", json!({"item":script,"format":"markdown"})).unwrap();
        let md = markdown["text"].as_str().unwrap_or("");
        assert!(md.starts_with("# B-roll Sync — Shooting plan\n\n"), "{md}");
        assert!(md.contains("- [x] 5.0–10.0 s") && md.contains("- [ ] 0.0–5.0 s"), "{md}");

        // Unsetting works on a single line; invalid input changes nothing.
        s.execute("script.setShot", json!({"item":script,"line":lines[2],"shot":false})).unwrap();
        assert_eq!(s.execute("script.shootingPlan", json!({"item":script})).unwrap()["counts"]["shot"], 1);
        let before = s.project.clone();
        for params in [
            json!({"item":script,"line":lines[0],"shot":"yes"}),
            json!({"item":script,"line":999999,"shot":true}),
            json!({"item":script,"line":lines[2],"endLine":lines[0],"shot":true}),
            json!({"item":script,"line":lines[0],"shot":true,"endLine":999999}),
        ] {
            assert!(s.execute("script.setShot", params.clone()).is_err(), "{params}");
            assert_eq!(s.project.as_ref(), before.as_ref());
        }
        assert!(s.execute("script.shootingPlanText", json!({"item":script,"format":"pdf"})).is_err());
        assert_eq!(s.project.as_ref(), before.as_ref());
        let reopened = filmcraft_format::decode(&filmcraft_format::encode(&s.project, false)).unwrap();
        assert!(reopened.project.item(ItemId(script)).unwrap().as_script().unwrap().lines[1].shot, "shot flags survive save and reopen");
    }

    #[test]
    fn script_delete_line_removes_its_linked_b_roll_in_the_same_undo() {
        let mut s = Session::default();
        let clip = source(&mut s, "B-roll clip", 12);
        let script =
            s.execute("script.importText", json!({"name":"Cleanup","text":"[Hook] One\n- Two","format":"markdown"})).unwrap()["item"].as_u64().unwrap();
        let lines: Vec<u64> = s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.iter().map(|line| line.id.0).collect();
        let seq = s.execute("file.newSequence", json!({"name":"Cut","width":64,"height":36,"fps":24})).unwrap()["sequence"].as_u64().unwrap();
        s.execute("script.linkMedia", json!({"item":script,"line":lines[1],"source":clip.0})).unwrap();
        s.execute("script.insertMedia", json!({"item":script})).unwrap();
        assert_eq!(s.project.sequence(ItemId(seq)).unwrap().video_tracks.iter().find(|track| track.name == "B-roll").unwrap().items.len(), 1);
        let steps = s.history.undo.len();
        s.execute("script.deleteLine", json!({"item":script,"line":lines[1]})).unwrap();
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.len(), 1);
        assert!(s.project.sequence(ItemId(seq)).unwrap().video_tracks.iter().find(|track| track.name == "B-roll").unwrap().items.is_empty());
        assert_eq!(s.history.undo.len(), steps + 1, "deleting the line and its B-roll is one undo step");
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.item(ItemId(script)).unwrap().as_script().unwrap().lines.len(), 2);
        assert_eq!(s.project.sequence(ItemId(seq)).unwrap().video_tracks.iter().find(|track| track.name == "B-roll").unwrap().items.len(), 1);

        // A sequence without linked B-roll clips refuses sync with a clear message.
        let empty = s.execute("file.newSequence", json!({"name":"Empty","width":64,"height":36,"fps":24})).unwrap()["sequence"].as_u64().unwrap();
        let before = s.project.clone();
        let err = s.execute("script.syncMedia", json!({"item":script,"sequence":empty})).unwrap_err();
        assert!(err.to_string().contains("no linked B-roll"), "{err}");
        assert_eq!(s.project.as_ref(), before.as_ref());
    }

    #[test]
    fn invalid_inputs_leave_project_unchanged() {
        let mut s = Session::default();
        let before = s.project.clone();
        assert!(s.execute("script.importText", json!({"name":"oversize","text":"x".repeat(ScriptDocument::MAX_TEXT_BYTES + 1)})).is_err());
        assert_eq!(s.project.as_ref(), before.as_ref());
        let script = s.execute("script.importText", json!({"name":"short","text":"x"})).unwrap()["item"].as_u64().unwrap();
        let before = s.project.clone();
        assert!(s.execute("script.deleteLine", json!({"item":script,"line":999999})).is_err());
        assert_eq!(s.project.as_ref(), before.as_ref());
    }
}
