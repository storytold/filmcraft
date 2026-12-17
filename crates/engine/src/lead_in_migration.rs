//! Load-time migration for projects saved before MXF sources dropped an undecodable lead-in
//! (#5004, #5730).
//!
//! An MXF file cut inside an open GOP starts with pictures that predict from a GOP the file does
//! not contain. Its source now presents from the first key picture instead, and its sound from
//! the same moment, so what the file stores at `t` past its first stored picture now sits at
//! media time `t - lead_in`. A project saved before kept every media time (clip source
//! in-points, frame holds, keyframes, subclip ranges, marks, markers, script marks) counted from
//! the first stored picture. Reopened as it was, each of its edits would select pictures and
//! sound `lead_in` later than the ones it was cut on.
//!
//! Opening such a project moves those times back by the lead-in once
//! ([`filmcraft_project::Project::shift_media_time`], as a relink onto a file that starts later
//! does), and stores the info the file reads as now. As in the still migration, the legacy state
//! is recognised by its shape, not by the file's schema version: the stored duration is longer
//! than the source's by exactly the lead-in it drops. A fresh import stores the source's own
//! duration, so it never matches; once migrated, neither does the project, so a second open
//! moves nothing. A file that cannot be opened keeps its stored times until a later open, or until
//! Link Media links it again ([`crate::relink`]), which moves them the same way.
//!
//! Pictures and points follow these rules:
//! - an edit's span (a clip's in-point, a keyframe, a subclip's range) and a point in time (a
//!   mark, a marker, a script mark) move back by the lead-in, so they keep the sound they were
//!   cut on;
//! - a single picture (a frame hold, a script take's chosen thumbnail) keeps that picture. An
//!   MPEG-2 track without usable temporal offsets was shown by older builds in the order the file
//!   stores its pictures, so its pictures now sit at other times than a move by the lead-in gives:
//!   each moves to where its source presents it now
//!   ([`filmcraft_media::MediaSource::picture_time_from_earlier_reading`]). A span shows its
//!   pictures in their order now; the old one, stored order, can't be played again from an
//!   in-point, and a span keeps step with its sound.
//!
//! Where a saved time falls inside the dropped lead-in:
//! - an edit's span keeps its timeline place and length: its in-point goes before the source's
//!   start, where the source shows its first picture and plays silence (as it does for any time
//!   before its start), and every picture after the lead-in stays where it was cut;
//! - a single point (a mark, a marker, a script mark, a frame hold, a thumbnail) moves to the
//!   source's first picture.
//!
//! A file whose identity differs from the one the project recorded is another file at the same
//! path, not the file the project was cut on: it is left as it is, whatever its duration. A file
//! whose bytes are still on their way (the web) is neither: the migration reports it
//! ([`LeadInPending`]) and the caller installs nothing until the bytes are there, so the project
//! never plays its old times against the new start.
//!
//! The migrated project keeps the schema it was read at, so a build from before would read its
//! moved times against the old start. The first save over it keeps the file as it was beside it
//! (as an upgrade of the schema does).
//!
//! A proxy attached before was made from the source as it read then, starting at the first
//! stored picture: its pictures, and its sound, run `lead_in` behind the item's media times. It
//! is marked out of date ([`filmcraft_project::MediaClip::proxy_is_stale`]), so the original
//! plays, picture and sound from one source, until the proxy is made again.

use filmcraft_media::{MediaSource, SharedSource};
use filmcraft_project::{FileRecord, ItemId, ItemKind, Project};
use filmcraft_time::Tick;

use crate::media_pool::LeadInProbe;
use crate::{MediaPool, Services};

/// The migration could not decide on these items: their files' bytes are still on their way. The
/// file names, for the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadInPending(pub Vec<String>);

impl std::fmt::Display for LeadInPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: still loading; open the project again once the media has loaded", self.0.join(", "))
    }
}

impl From<LeadInPending> for crate::EngineError {
    fn from(e: LeadInPending) -> Self {
        crate::EngineError::Other(e.to_string())
    }
}

/// Move the media times of every MXF item in `p` whose stored info counts the lead-in its source
/// now drops. Runs while a project is installed, before it is presented, so no undo step is
/// created; `before_change` sees the project before the first change. The number of items moved;
/// [`LeadInPending`], with nothing changed, when some file's bytes are still on their way.
pub fn migrate_dropped_lead_ins(
    p: &mut Project,
    pool: &MediaPool,
    services: &dyn Services,
    before_change: impl FnOnce(&Project),
) -> Result<usize, LeadInPending> {
    let mut legacy: Vec<(ItemId, SharedSource)> = Vec::new();
    let mut pending = Vec::new();
    for (id, item) in &p.items {
        let Some(m) = item.as_media() else { continue };
        let (source, identity) = match pool.mxf_lead_in(p, *id, services) {
            LeadInProbe::Skip => continue,
            LeadInProbe::Pending => {
                pending.push(item.name.clone());
                continue;
            }
            LeadInProbe::Opened { source, identity } => (source, identity),
        };
        // another file at the item's path, when both identities are known, is not the one it was cut on
        let saved = m.original().and_then(|o| o.identity).or(m.identity);
        if let (Some(saved), Some(now)) = (saved, identity)
            && saved != now
        {
            continue;
        }
        if counted_lead_in(p, *id, &*source).is_some() {
            legacy.push((*id, source));
        }
    }
    if !pending.is_empty() {
        return Err(LeadInPending(pending));
    }
    if !legacy.is_empty() {
        before_change(p);
    }
    let moved = legacy.len();
    for (id, source) in legacy {
        let lead_in = source.dropped_lead_in();
        move_edits_past_lead_in(p, id, lead_in, &*source);
        let now = source.info();
        let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) else { continue };
        let skipped = now.frame_rate().frame_at(lead_in);
        // a start set by hand (Modify Timecode) is the user's and stays
        if let (Some(then), Some(tc)) = (m.info.start_timecode, now.start_timecode)
            && then.saturating_add(skipped) == tc
        {
            m.info.start_timecode = Some(tc);
        }
        m.info.duration = now.duration;
    }
    Ok(moved)
}

/// Whether `source`, the file now behind `item`, drops a lead-in that `item`'s stored info still
/// counts: the lead-in, when its stored duration is longer than the source's by exactly that.
pub(crate) fn counted_lead_in(p: &Project, item: ItemId, source: &dyn MediaSource) -> Option<Tick> {
    let m = p.item(item)?.as_media()?;
    let lead_in = source.dropped_lead_in();
    (lead_in > Tick::ZERO && m.info.duration == source.info().duration + lead_in).then_some(lead_in)
}

/// Move `item`'s edits from a reading of its file that counted `lead_in` onto `source`, which
/// drops it (see the module docs): spans and points in time back by the lead-in, pictures to
/// where `source` presents them, points before its start to its first picture; a proxy made from
/// the old reading is marked out of date. Its stored info is the caller's.
pub(crate) fn move_edits_past_lead_in(p: &mut Project, item: ItemId, lead_in: Tick, source: &dyn MediaSource) {
    p.shift_media_time(item, lead_in);
    let users: Vec<ItemId> = p.items.keys().copied().filter(|id| p.resolve_media(*id).is_some_and(|(root, _, _)| root == item)).collect();
    // a picture held keeps its picture: from the time the uniform move gave it back to the one it had
    let picture = |moved: Tick| source.picture_time_from_earlier_reading(moved + lead_in).unwrap_or(Tick::ZERO);
    for it in p.items.values_mut() {
        match &mut it.kind {
            ItemKind::Sequence(seq) => {
                if !seq.all_tracks().any(|t| t.items.iter().any(|ti| users.contains(&ti.item) && ti.frame_hold.is_some())) {
                    continue;
                }
                for t in std::sync::Arc::make_mut(seq).all_tracks_mut() {
                    for ti in t.items.iter_mut().filter(|ti| users.contains(&ti.item)) {
                        if let Some(h) = &mut ti.frame_hold {
                            *h = picture(*h);
                        }
                    }
                }
            }
            ItemKind::Script(doc) => {
                let takes = || doc.slates.iter().flat_map(|slate| &slate.takes).filter(|take| take.source.is_some_and(|s| users.contains(&s)));
                if takes().next().is_none() {
                    continue;
                }
                for take in std::sync::Arc::make_mut(doc).slates.iter_mut().flat_map(|slate| &mut slate.takes) {
                    if !take.source.is_some_and(|s| users.contains(&s)) {
                        continue;
                    }
                    // the uniform move leaves a thumbnail where it was: it shows the picture it showed
                    take.thumbnail_time = take.thumbnail_time.map(|t| source.picture_time_from_earlier_reading(t).unwrap_or(Tick::ZERO));
                    // a mark moved before the source's start would not cue: its first picture
                    // (one already before it, from a relink onto other footage, keeps its signed time)
                    for mark in &mut take.marks {
                        if mark.source_time < Tick::ZERO && mark.source_time + lead_in >= Tick::ZERO {
                            mark.source_time = Tick::ZERO;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let Some(m) = p.item_mut(item).and_then(|i| i.as_media_mut()) else { return };
    m.mark_in = m.mark_in.map(|t| t.max(Tick::ZERO));
    m.mark_out = m.mark_out.map(|t| t.max(Tick::ZERO));
    m.markers.iter_mut().for_each(|mk| mk.start = mk.start.max(Tick::ZERO));
    if m.proxy.is_some() {
        let file = m.original().map_or_else(String::new, |o| o.file.clone());
        m.proxy_made_from = Some(FileRecord { file, stamp: None, identity: None });
    }
}
