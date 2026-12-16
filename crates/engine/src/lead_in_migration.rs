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
//! moves nothing. A file that cannot be opened keeps its stored times until a later open.
//!
//! Where a saved time falls inside the dropped lead-in:
//! - an edit's span keeps its timeline place and length: its in-point goes before the source's
//!   start, where the source shows its first picture and plays silence (as it does for any time
//!   before its start), and every picture after the lead-in stays where it was cut;
//! - a single point (a mark, a marker, a frame hold) moves to the source's first picture.
//!
//! A proxy attached before was made from the source as it read then, starting at the first
//! stored picture: its pictures, and its sound, run `lead_in` behind the item's media times. It
//! is marked out of date ([`filmcraft_project::MediaClip::proxy_is_stale`]), so the original
//! plays, picture and sound from one source, until the proxy is made again.

use filmcraft_project::{FileRecord, ItemId, ItemKind, Project};
use filmcraft_time::Tick;

use crate::{MediaPool, Services};

/// Move the media times of every MXF item in `p` whose stored info counts the lead-in its source
/// now drops. Runs while a project is installed, before it is presented, so no undo step is
/// created; `before_change` sees the project before the first change.
pub fn migrate_dropped_lead_ins(p: &mut Project, pool: &MediaPool, services: &dyn Services, before_change: impl FnOnce(&Project)) {
    let legacy: Vec<(ItemId, Tick, filmcraft_media::MediaInfo)> = p
        .items
        .iter()
        .filter_map(|(id, item)| {
            let stored = &item.as_media()?.info;
            let (lead_in, now) = pool.mxf_lead_in(p, *id, services)?;
            (lead_in > Tick::ZERO && stored.duration == now.duration + lead_in).then_some((*id, lead_in, now))
        })
        .collect();
    if !legacy.is_empty() {
        before_change(p);
    }
    for (id, lead_in, now) in legacy {
        p.shift_media_time(id, lead_in);
        clamp_points(p, id);
        let Some(m) = p.item_mut(id).and_then(|i| i.as_media_mut()) else { continue };
        let skipped = now.frame_rate().frame_at(lead_in);
        // a start set by hand (Modify Timecode) is the user's and stays
        if let (Some(then), Some(tc)) = (m.info.start_timecode, now.start_timecode)
            && then.saturating_add(skipped) == tc
        {
            m.info.start_timecode = Some(tc);
        }
        m.info.duration = now.duration;
        if m.proxy.is_some() {
            let file = m.original().map_or_else(String::new, |o| o.file.clone());
            m.proxy_made_from = Some(FileRecord { file, stamp: None, identity: None });
        }
    }
}

/// The points [`Project::shift_media_time`] moved before the start of `item`'s source: its own
/// marks and markers, and the frame holds of clips that show it, move to its first picture.
fn clamp_points(p: &mut Project, item: ItemId) {
    let users: Vec<ItemId> = p.items.keys().copied().filter(|id| p.resolve_media(*id).is_some_and(|(root, _, _)| root == item)).collect();
    for it in p.items.values_mut() {
        let ItemKind::Sequence(seq) = &mut it.kind else { continue };
        if !seq.all_tracks().any(|t| t.items.iter().any(|ti| users.contains(&ti.item) && ti.frame_hold.is_some_and(|h| h < Tick::ZERO))) {
            continue;
        }
        for t in std::sync::Arc::make_mut(seq).all_tracks_mut() {
            for ti in t.items.iter_mut().filter(|ti| users.contains(&ti.item)) {
                if let Some(h) = &mut ti.frame_hold {
                    *h = (*h).max(Tick::ZERO);
                }
            }
        }
    }
    if let Some(m) = p.item_mut(item).and_then(|i| i.as_media_mut()) {
        m.mark_in = m.mark_in.map(|t| t.max(Tick::ZERO));
        m.mark_out = m.mark_out.map(|t| t.max(Tick::ZERO));
        m.markers.iter_mut().for_each(|mk| mk.start = mk.start.max(Tick::ZERO));
    }
}
