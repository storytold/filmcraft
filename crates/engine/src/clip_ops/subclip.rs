use super::common::{items_p, media_root};
use super::enabled::{selected_audio_clips, subclip_source};
use super::track_channels::{combine_tracks, item_audio_channels, set_clip_channels, split_mxf};
use super::{
    AudioChannelMap, AudioChannels, ClipId, EngineError, ItemId, ItemKind, Label, Result, Session, Tick, TimeRange, Value, bad, bool_p, item_p, json,
    parse_timecode, str_p,
};
use filmcraft_media::MediaInfo;
use filmcraft_project::{Project, ProjectItem, marked_end};

// ---------------------------------------------------------------------------------------------
// Clip: subclips, Modify
// ---------------------------------------------------------------------------------------------

/// What Make Subclip would subclip: (parent media item, media range, name, label).
fn subclip_plan(s: &Session, p: &Value) -> Result<(ItemId, TimeRange, String, Label)> {
    Ok(if let Some(c) = clip_p_or_selection(s, p) {
        let q = s.active_sequence().ok_or(EngineError::NoSequence)?;
        let (_, it) = q.find_item(c).ok_or_else(|| bad("clip.makeSubclip", "no such clip"))?;
        let (root, _, _) = media_root(&s.project, it.item).ok_or_else(|| bad("clip.makeSubclip", "only media clips can be subclipped"))?;
        (root, TimeRange::from_bounds(it.source_in, it.source_out()), it.name.clone(), it.label)
    } else {
        let item = item_p(p, "item").or_else(|| subclip_source(s)).ok_or_else(|| bad("clip.makeSubclip", "open a clip in the Source monitor"))?;
        let (root, m, sub) = media_root(&s.project, item).ok_or_else(|| bad("clip.makeSubclip", "only media clips can be subclipped"))?;
        let pi = s.project.item(item).ok_or_else(|| EngineError::Other("no such item".into()))?;
        let rate = m.frame_rate();
        let still = s.prefs.timeline.still_duration(rate);
        let is_still = matches!(m.info.kind, filmcraft_media::MediaKind::Still);
        let full = sub.unwrap_or(TimeRange::new(Tick::ZERO, if m.info.duration.0 > 0 && !is_still { m.info.duration } else { still }));
        let range = if sub.is_some() {
            full
        } else {
            let a = m.mark_in.unwrap_or(full.start);
            let b = marked_end(m.mark_out, rate).unwrap_or(full.end());
            TimeRange::from_bounds(a, b)
        };
        (root, range, pi.name.clone(), pi.label)
    })
}

/// The Make Subclip dialog's opening values in source frames and exact ticks.
pub fn subclip_defaults(s: &Session, p: &Value) -> Option<Value> {
    let (parent, range, base, _) = subclip_plan(s, p).ok()?;
    let rate = s.project.item_rate(parent);
    Some(json!({"name": format!("{base}.Subclip"), "startFrame": rate.frame_at(range.start), "endFrame": rate.frame_at(range.end()),
        "start": range.start.0, "end": range.end().0, "fps": rate.as_f64(), "rateNum": rate.num, "rateDen": rate.den}))
}

pub(super) fn make_subclip(s: &mut Session, p: &Value) -> Result<Value> {
    let (parent, range, base, label) = subclip_plan(s, p)?;
    let custom = if let Some(clip) = clip_p_or_selection(s, p) {
        s.active_sequence().and_then(|q| q.find_item(clip)).and_then(|(_, it)| it.custom_label_color)
    } else {
        item_p(p, "item").or_else(|| subclip_source(s)).and_then(|id| s.project.item(id)).and_then(|it| it.custom_label_color)
    };

    let rate = s.project.item_rate(parent);
    let a = p
        .get("start")
        .and_then(Value::as_i64)
        .map(Tick)
        .or_else(|| p.get("startFrame").and_then(Value::as_i64).map(|f| rate.tick_of(f)))
        .unwrap_or(range.start);
    let b =
        p.get("end").and_then(Value::as_i64).map(Tick).or_else(|| p.get("endFrame").and_then(Value::as_i64).map(|f| rate.tick_of(f))).unwrap_or(range.end());
    if b <= a || a < Tick::ZERO {
        return Err(bad("clip.makeSubclip", "the subclip's end must be after its start"));
    }
    let restrict = bool_p(p, "restrictTrims").unwrap_or(true);
    let name = str_p(p, "name").map(str::to_string).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("{base}.Subclip"));
    let bin = s.project.root.parent_of(parent).filter(|b| *b != s.project.root.id);
    let id = s.edit("Make Subclip", |pr, st| {
        let id = pr.add_item(&name, label, ItemKind::Subclip { parent, range: TimeRange::from_bounds(a, b), restrict_trims: restrict }, bin);
        if let Some(item) = pr.item_mut(id) {
            item.custom_label_color = custom;
        }
        st.project_selection = vec![id];
        Ok(id)
    })?;
    Ok(json!({"item": id.0}))
}

/// `clip` param, else the timeline selection when nothing is loaded in the Source monitor and no
/// `item` is given.
fn clip_p_or_selection(s: &Session, p: &Value) -> Option<ClipId> {
    if let Some(c) = crate::commands::clip_p(p, "clip") {
        return Some(c);
    }
    if item_p(p, "item").is_some() || subclip_source(s).is_some() {
        return None;
    }
    s.state.selection.first().copied()
}

pub(super) fn edit_subclip(s: &mut Session, p: &Value) -> Result<Value> {
    let item = item_p(p, "item")
        .or_else(|| s.state.project_selection.iter().copied().find(|i| s.project.item(*i).is_some_and(|it| matches!(it.kind, ItemKind::Subclip { .. }))))
        .ok_or_else(|| bad("clip.editSubclip", "select a subclip"))?;
    let Some(ItemKind::Subclip { parent, range, restrict_trims }) = s.project.item(item).map(|i| i.kind.clone()) else {
        return Err(bad("clip.editSubclip", "not a subclip"));
    };
    let rate = s.project.item_rate(parent);
    let a = p
        .get("start")
        .and_then(Value::as_i64)
        .map(Tick)
        .or_else(|| p.get("startFrame").and_then(Value::as_i64).map(|f| rate.tick_of(f)))
        .unwrap_or(range.start);
    let b =
        p.get("end").and_then(Value::as_i64).map(Tick).or_else(|| p.get("endFrame").and_then(Value::as_i64).map(|f| rate.tick_of(f))).unwrap_or(range.end());
    if b <= a || a < Tick::ZERO {
        return Err(bad("clip.editSubclip", "the subclip's end must be after its start"));
    }
    let restrict = bool_p(p, "restrictTrims").unwrap_or(restrict_trims);
    let convert = bool_p(p, "convertToMaster").unwrap_or(false);
    // Convert to Master clones the media the chain of subclips ends in, not only the parent
    let parent_media = s.project.resolve_media(parent).map(|(id, m, _)| (id, m.clone()));
    s.edit("Edit Subclip", |pr, _| {
        let it = pr.item_mut(item).ok_or_else(|| bad("clip.editSubclip", "no such item"))?;
        if convert {
            // a master clip of the whole media, marked with the subclip's range; the parent's
            // markers inside that range come along (they were the subclip's inherited markers)
            let (media, mut m) = parent_media.ok_or_else(|| bad("clip.editSubclip", "the subclip's media is gone"))?;
            let fd = m.frame_rate().frame_duration();
            m.mark_in = Some(a);
            m.mark_out = Some((b - fd).max(a));
            m.markers.retain(|k| k.start >= a && k.start < b);
            it.kind = ItemKind::Media(Box::new(m));
            copy_file_tc(pr, media, item);
        } else {
            it.kind = ItemKind::Subclip { parent, range: TimeRange::from_bounds(a, b), restrict_trims: restrict };
        }
        Ok(())
    })?;
    if convert {
        s.media.remove(item);
    }
    Ok(json!({"item": item.0, "converted": convert}))
}

fn parse_format(f: &str) -> Option<AudioChannels> {
    match f.to_ascii_lowercase().as_str() {
        "mono" => Some(AudioChannels::Mono),
        "stereo" => Some(AudioChannels::Stereo),
        "5.1" | "surround51" | "surround" => Some(AudioChannels::Surround51),
        "adaptive" => Some(AudioChannels::Adaptive),
        _ => None,
    }
}

pub(super) fn audio_channels(s: &mut Session, p: &Value) -> Result<Value> {
    let items: Vec<ItemId> =
        items_p(s, p).into_iter().filter(|i| s.project.item(*i).and_then(|it| it.as_media()).is_some_and(|m| m.info.has_audio())).collect();
    // `channels` is the only thing the timeline-clip branch below reads, so it alone decides
    // which branch runs: no project item selected used to fall into it too (on the theory that
    // there was nothing else to do), but a `channels`-less call with no item selected (e.g. a
    // stray `format` with an empty project selection, #1845) then reset the selected clips'
    // `source_channels` to `[]` via `unwrap_or_default()` instead of being rejected.
    if items.is_empty() && p.get("channels").is_none() {
        return Err(bad("clip.audioChannels", "select a clip with audio, or a project item to set its format"));
    }
    if p.get("channels").is_some() {
        // timeline audio clips: which source channels each plays
        let clips = match p.get("clips").and_then(Value::as_array) {
            Some(a) if a.iter().all(Value::is_u64) => a.iter().filter_map(|v| v.as_u64().map(ClipId)).collect(),
            _ => selected_audio_clips(s),
        };
        let chans: Vec<u16> =
            p.get("channels").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_u64().map(|c| c as u16)).collect()).unwrap_or_default();
        if clips.is_empty() {
            return Err(bad("clip.audioChannels", "select a clip with audio"));
        }
        s.edit("Modify Audio Channels", |pr, st| {
            let seq = st.active_sequence.ok_or(EngineError::NoSequence)?;
            set_clip_channels(pr, st, seq, &clips, &chans)
        })?;
        return Ok(json!({"clips": clips.iter().map(|c| c.0).collect::<Vec<_>>(), "channels": chans}));
    }
    let format = match str_p(p, "format") {
        Some(f) => Some(parse_format(f).ok_or_else(|| bad("clip.audioChannels", "format is mono, stereo, 5.1 or adaptive"))?),
        None => None,
    };
    let custom: Option<Vec<Vec<u16>>> = p
        .get("clips")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|c| c.as_array().map(|x| x.iter().filter_map(|v| v.as_u64().map(|n| n as u16)).collect()).unwrap_or_default()).collect());
    let mut out = Vec::new();
    let mut maps = Vec::new();
    for i in &items {
        let Some(m) = s.project.item(*i).and_then(|it| it.as_media()) else { continue };
        let (n, unset) = item_audio_channels(m);
        let chosen = format.or_else(|| m.interpret.audio_channels.as_ref().map(|a| a.format));
        let map = match &custom {
            Some(c) => {
                if c.is_empty() || c.iter().any(|x| x.is_empty() || x.iter().any(|ch| *ch >= n)) {
                    return Err(bad("clip.audioChannels", format!("each clip needs source channels between 0 and {}", n - 1)));
                }
                AudioChannelMap { format: chosen.unwrap_or(unset.format), clips: c.clone() }
            }
            None => chosen.map_or(unset, |f| AudioChannelMap::for_format(f, n)),
        };
        out.push(json!({"item": i.0, "format": format!("{:?}", map.format), "clips": map.clips}));
        maps.push((*i, map));
    }
    s.edit("Modify Audio Channels", |pr, st| {
        for (i, map) in maps {
            // An MXF with a stream per track places one clip per track by itself. Any other map
            // of its channels reads the item as one stream.
            let per_track = split_mxf(pr, i).and(pr.item(i).and_then(|it| it.as_media())).map(|m| item_audio_channels(m).1.clips == map.clips);
            if per_track == Some(false) {
                combine_tracks(pr, st, i);
            }
            if let Some(m) = pr.item_mut(i).and_then(|it| it.as_media_mut()) {
                if per_track == Some(true) {
                    m.interpret.audio_channels = None;
                    continue;
                }
                // the default stereo pair is no override
                m.interpret.audio_channels = if map == AudioChannelMap::for_format(AudioChannels::Stereo, 2) { None } else { Some(map) };
            }
        }
        Ok(())
    })?;
    Ok(json!({"items": out}))
}

/// The metadata field in which Modify Timecode keeps the file's own start while the item has the one
/// the user set ("none": the file has none); setting a start reads it from the file where it can. A
/// project saved by an older version can still hold it after a read anew or a relink, so what it
/// says may be of a file the item no longer uses until a start is set with the file readable.
pub(crate) const FILE_TC: &str = "File Timecode";

/// The hidden metadata field holding a start the user set while the file couldn't say its own, equal
/// to the one [`FILE_TC`] kept. That one may be of another file, so the two being equal doesn't make
/// the start the file's own.
pub(crate) const UNVERIFIED_START: &str = "Unverified Start Timecode";

/// Gives `it` what a file says that was read anew or linked. Its start is then that file's own, so
/// what Modify Timecode kept of the file before goes.
pub(crate) fn take_file_info(it: &mut ProjectItem, info: MediaInfo) {
    it.metadata.remove(FILE_TC);
    it.metadata.remove(UNVERIFIED_START);
    if let Some(m) = it.as_media_mut() {
        m.info = info;
    }
}

/// Gives `copy`, which has the start of `from`, what Modify Timecode kept beside it: without that the
/// start would pass for the file's own, and there would be nothing to reset it to.
pub(crate) fn copy_file_tc(p: &mut Project, from: ItemId, copy: ItemId) {
    for key in [FILE_TC, UNVERIFIED_START] {
        let kept = p.item(from).and_then(|it| it.metadata.get(key)).cloned();
        if let (Some(kept), Some(it)) = (kept, p.item_mut(copy)) {
            it.metadata.insert(key.into(), kept);
        }
    }
}

/// Whether the start `it` has is one the user set with Modify Timecode, where its file's own is
/// `file_start`. It isn't one the file says too, nor one [`FILE_TC`] says, unless the user set it
/// while the file couldn't be asked ([`UNVERIFIED_START`]).
pub(crate) fn start_set_by_hand(it: &ProjectItem, file_start: Option<i64>) -> bool {
    let start = it.as_media().and_then(|m| m.info.start_timecode);
    let unverified = || it.metadata.get(UNVERIFIED_START).is_some_and(|set| set.parse().ok() == start);
    start != file_start && it.metadata.get(FILE_TC).is_some_and(|own| own.parse().ok() != start || unverified())
}

/// The own start of `item`'s file, read from the file (None inside: the file has none). None where
/// the file doesn't open, or counts its timecode at another rate or drop-frame than `info`, the
/// item's: it isn't then the file `info` describes until it is read anew, and its start would read
/// as another in that count. Err while the host (the browser) is still fetching the bytes, there in
/// a moment; no mark of that deferred read is left for the next read, and an earlier read's stays.
fn file_own_start(s: &Session, item: ItemId, info: &MediaInfo) -> Result<Option<Option<i64>>> {
    let _earlier = crate::transcript::KeepEarlierDeferral(filmcraft_media::pending::take());
    let opened = s.media.open_copy(&s.project, item, &*s.services, s.media.last_change());
    if filmcraft_media::pending::take() {
        return Err(EngineError::Other("the clip's file is still loading; try again in a moment".into()));
    }
    let count = |i: &MediaInfo| (i.frame_rate(), i.drop_frame_timecode);
    Ok(opened.ok().and_then(|(src, _)| (count(src.info()) == count(info)).then_some(src.info().start_timecode)))
}

/// The watcher may not have seen a replacement yet. As in media_watch::due_reads,
/// only trust a settled read of the same file with a known, matching stamp.
fn imported_start_is_current(s: &Session, item: ItemId, media: &filmcraft_project::MediaClip) -> bool {
    let filmcraft_project::MediaRef::File { path } = &media.media else { return false };
    let Some(read) = media.last_read.as_ref() else { return false };
    let Some(stamp) = read.stamp.as_ref() else { return false };
    if media.offline || read.identity.is_none() || s.pending_reads.awaits(path) {
        return false;
    }
    // The slate shown while the file was away repeats the clip's own info, so it says nothing of the file.
    if s.media.offline_status(item).is_some() {
        return false;
    }
    // Undo can restore older MediaInfo while take_records installs a newer read.
    // That path drops the cached source. Require an open original that agrees
    // with this clip's timecode before skipping the independent reader.
    let Some(source) = s.media.cached(item) else { return false };
    let timing = |info: &MediaInfo| (info.start_timecode, info.frame_rate(), info.drop_frame_timecode);
    if timing(source.info()) != timing(&media.info) {
        return false;
    }
    let Ok(file) = s.media.follow(path) else { return false };
    read.file == crate::doc_path::spelled_out(&file) && s.services.file_stamp(&file).ok().flatten().as_ref() == Some(stamp)
}

pub(super) fn modify_timecode(s: &mut Session, p: &Value) -> Result<Value> {
    let item = item_p(p, "item")
        .or_else(|| s.state.project_selection.iter().copied().find(|i| s.project.item(*i).and_then(|it| it.as_media()).is_some()))
        .ok_or_else(|| bad("clip.modifyTimecode", "select a clip"))?;
    let project_item = s.project.item(item);
    let m = project_item.and_then(|i| i.as_media()).ok_or_else(|| bad("clip.modifyTimecode", "not a media clip"))?;
    let rate = m.frame_rate();
    let reset = bool_p(p, "reset").unwrap_or(false);
    // in the media's own count, as the Metadata panel and the dialog show it
    let drop_frame = m.info.drop_frame_timecode;
    let frame = if let Some(tc) = str_p(p, "timecode") {
        Some(parse_timecode(tc, rate, drop_frame, 0).map_err(|e| bad("clip.modifyTimecode", format!("timecode: {e:?}")))?)
    } else {
        p.get("frame").and_then(Value::as_i64)
    };
    let tape = str_p(p, "tapeName").map(str::to_string);
    if frame.is_none() && tape.is_none() && !reset {
        return Err(bad("clip.modifyTimecode", "need `timecode`, `frame`, `tapeName` or `reset`"));
    }
    if frame.is_some_and(|f| f < 0) {
        return Err(bad("clip.modifyTimecode", "timecode must not be negative"));
    }
    // The file says its own start; what was kept of it is for one that can't be read here. A reset
    // waits for one the host is still fetching: what was kept may be another file's. A start set by
    // hand needn't, and keeps what was kept meanwhile.
    let file_start = match (reset, frame) {
        (true, _) => file_own_start(s, item, &m.info)?,
        // An unchanged file needs no stream scan on its first edit. A previously saved
        // start can belong to a different file, even if the current stamp matches.
        (false, Some(_)) if project_item.is_some_and(|i| !i.metadata.contains_key(FILE_TC)) && imported_start_is_current(s, item, m) => {
            Some(m.info.start_timecode)
        }
        (false, Some(_)) => file_own_start(s, item, &m.info).unwrap_or_default(),
        (false, None) => None,
    };
    let r = s.edit("Modify Timecode", |pr, _| {
        let it = pr.item_mut(item).ok_or_else(|| bad("clip.modifyTimecode", "no such item"))?;
        let cur = it.as_media().and_then(|m| m.info.start_timecode);
        if reset {
            it.metadata.remove(UNVERIFIED_START);
            let kept = it.metadata.remove(FILE_TC).map(|own| own.parse().ok());
            if let Some(own) = file_start.or(kept)
                && let Some(m) = it.as_media_mut()
            {
                m.info.start_timecode = own;
            }
        } else if let Some(f) = frame {
            // beside it, the own start of the file the item has: one an older version kept can be
            // of a file a relink replaced, and the start set may be that one's
            let kept = it.metadata.get(FILE_TC).map(|own| own.parse().ok());
            let own = file_start.or(kept).unwrap_or(cur);
            it.metadata.insert(FILE_TC.into(), own.map_or_else(|| "none".into(), |c| c.to_string()));
            if file_start.is_some() || own != Some(f) {
                it.metadata.remove(UNVERIFIED_START);
            } else if cur != Some(f) {
                // set again to the start it has, it stays as it was noted
                it.metadata.insert(UNVERIFIED_START.into(), f.to_string());
            }
            if let Some(m) = it.as_media_mut() {
                m.info.start_timecode = Some(f);
            }
        }
        if let Some(t) = &tape {
            if t.is_empty() {
                it.metadata.remove("Tape Name");
            } else {
                it.metadata.insert("Tape Name".into(), t.clone());
            }
        }
        Ok(it.as_media().and_then(|m| m.info.start_timecode))
    })?;
    Ok(json!({"item": item.0, "startTimecode": r}))
}
