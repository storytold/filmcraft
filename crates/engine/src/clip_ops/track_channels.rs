//! Modify ▸ Audio Channels on an MXF with a stream per sound track. Its channel numbers count
//! through all the tracks, as when the file was read as one stream: a pick that one track holds
//! plays that stream, and any other pick reads the item as one stream.

use std::collections::BTreeSet;
use std::sync::Arc;

use filmcraft_project::{Sequence, TrackItem};

use super::enabled::selected_audio_clips;
use super::{AudioChannelMap, AudioChannels, ClipId, EngineError, ItemId, ItemKind, MediaClip, Project, Result, Session, TrackKind};
use crate::EditorState;
use crate::media_pool::{combined_audio, mxf_layout};

fn channel(c: u32) -> u16 {
    u16::try_from(c).unwrap_or(u16::MAX)
}

fn total(layout: &[u32]) -> u32 {
    layout.iter().fold(0, |sum, &c| sum.saturating_add(c))
}

/// The media item of `item` (a subclip's is its parent's) and its tracks' channel counts, when it
/// is an MXF with a stream per track.
pub(super) fn split_mxf(p: &Project, item: ItemId) -> Option<(ItemId, Vec<u32>)> {
    let (root, m, _) = p.resolve_media(item)?;
    let layout = mxf_layout(&m.info);
    (!layout.is_empty()).then_some((root, layout))
}

/// How many source channels Modify ▸ Audio Channels offers for `m`, and its map when none is set:
/// one clip per track for an MXF with a stream per track, else stereo pairs.
pub fn item_audio_channels(m: &MediaClip) -> (u16, AudioChannelMap) {
    let layout = mxf_layout(&m.info);
    if layout.is_empty() {
        let n = m.info.audio().map_or(2, |a| a.channels) as u16;
        return (n, AudioChannelMap::for_format(AudioChannels::Stereo, n));
    }
    let mut first = 0u32;
    let clips = layout
        .iter()
        .map(|&own| {
            let end = first.saturating_add(own);
            let clip = (channel(first)..channel(end)).collect();
            first = end;
            clip
        })
        .collect();
    let format = if layout.iter().all(|&c| c == 1) {
        AudioChannels::Mono
    } else if layout.iter().all(|&c| c == 2) {
        AudioChannels::Stereo
    } else {
        AudioChannels::Adaptive
    };
    (channel(total(&layout)), AudioChannelMap { format, clips })
}

/// The track of `layout` holding every channel of `picked`, and their numbers in it. `picked` is
/// numbered through the file; a channel past its last plays the first, as in the renderer.
fn pick_track(layout: &[u32], picked: &[u16]) -> Option<(usize, Vec<u16>)> {
    if picked.is_empty() {
        return None;
    }
    let total = total(layout);
    let mut first = 0u32;
    for (stream, &own) in layout.iter().enumerate() {
        let end = first.saturating_add(own);
        let held: Option<Vec<u16>> = picked
            .iter()
            .map(|&c| {
                let c = if u32::from(c) < total { u32::from(c) } else { 0 };
                (first..end).contains(&c).then(|| channel(c - first))
            })
            .collect();
        if let Some(held) = held {
            return Some((stream, held));
        }
        first = end;
    }
    None
}

/// The channels `clip`, on a track of format `track`, plays, numbered through the file. None for
/// a stream the file does not have.
fn file_wide(layout: &[u32], clip: &TrackItem, track: AudioChannels) -> Option<Vec<u16>> {
    let own = *layout.get(clip.audio_stream)?;
    let first = total(layout.get(..clip.audio_stream)?);
    let picked = if clip.source_channels.is_empty() {
        // as the renderer picks: all six of a six-channel stream (the first six of a larger one on a 5.1 track), else two
        let six = own == 6 || (own > 6 && track == AudioChannels::Surround51);
        (0..if six { 6 } else { channel(own.min(2)) }).collect()
    } else {
        clip.source_channels.clone()
    };
    Some(picked.into_iter().map(|c| channel(first.saturating_add(if u32::from(c) < own { u32::from(c) } else { 0 }))).collect())
}

/// Read the item `id`, an MXF with a stream per track, as one stream with all its channels. The
/// clips already made from it, copied ones included, keep playing what they played.
pub(super) fn combine_tracks(p: &mut Project, st: &mut EditorState, id: ItemId) {
    let Some((root, layout)) = split_mxf(p, id) else { return };
    let uses: BTreeSet<ItemId> = p.items.keys().copied().filter(|i| p.resolve_media(*i).is_some_and(|(r, ..)| r == root)).collect();
    let keep = |clip: &mut TrackItem, track: AudioChannels| {
        if uses.contains(&clip.item)
            && let Some(channels) = file_wide(&layout, clip, track)
        {
            clip.source_channels = channels;
            clip.audio_stream = 0;
        }
    };
    for it in p.items.values_mut() {
        if let ItemKind::Sequence(q) = &mut it.kind
            && q.audio_tracks.iter().flat_map(|t| &t.items).any(|c| uses.contains(&c.item))
        {
            for t in &mut Arc::make_mut(q).audio_tracks {
                let track = t.channels;
                for clip in &mut t.items {
                    keep(clip, track);
                }
            }
        }
    }
    for (kind, _, clip) in &mut st.clipboard {
        if *kind == TrackKind::Audio {
            keep(clip, AudioChannels::Stereo);
        }
    }
    if let Some(m) = p.item_mut(root).and_then(|it| it.as_media_mut()) {
        m.info = combined_audio(&m.info);
    }
}

/// A copied clip that still numbers its channels through an MXF that has a stream per track (the
/// file was read as one stream when the clip was copied, and that was undone since): put it on the
/// track that holds them.
pub(crate) fn fit_to_tracks(p: &Project, clip: &mut TrackItem) {
    let Some((_, layout)) = split_mxf(p, clip.item) else { return };
    let past_first = clip.audio_stream == 0 && layout.first().is_some_and(|&own| clip.source_channels.iter().any(|&c| u32::from(c) >= own));
    if past_first && let Some((stream, channels)) = pick_track(&layout, &clip.source_channels) {
        clip.audio_stream = stream;
        clip.source_channels = channels;
    }
}

fn audio_clip(q: &Sequence, clip: ClipId) -> Option<&TrackItem> {
    q.audio_tracks.iter().find_map(|t| t.item(clip))
}

/// Set the source channels `picked` on the clips `clips` of sequence `seq`. For an audio clip of
/// an MXF with a stream per track they are numbered through the file; none picked leaves the clip
/// on its track, playing that track's default.
pub(super) fn set_clip_channels(p: &mut Project, st: &mut EditorState, seq: ItemId, clips: &[ClipId], picked: &[u16]) -> Result<()> {
    let q = p.sequence(seq).ok_or(EngineError::NoSequence)?;
    // a pick that no single track holds reads the file as one stream first
    let across: BTreeSet<ItemId> = clips
        .iter()
        .filter_map(|&c| {
            let (root, layout) = split_mxf(p, audio_clip(q, c)?.item)?;
            (!picked.is_empty() && pick_track(&layout, picked).is_none()).then_some(root)
        })
        .collect();
    for id in across {
        combine_tracks(p, st, id);
    }
    let q = p.sequence(seq).ok_or(EngineError::NoSequence)?;
    let set: Vec<(ClipId, usize, Vec<u16>)> = clips
        .iter()
        .filter_map(|&c| {
            let (_, it) = q.find_item(c)?;
            let held = audio_clip(q, c).and_then(|a| split_mxf(p, a.item)).and_then(|(_, layout)| pick_track(&layout, picked));
            let (stream, channels) = held.unwrap_or_else(|| (it.audio_stream, picked.to_vec()));
            Some((c, stream, channels))
        })
        .collect();
    let q = p.sequence_mut(seq).ok_or(EngineError::NoSequence)?;
    for (c, stream, channels) in set {
        if let Some((_, it)) = q.find_item_mut(c) {
            it.audio_stream = stream;
            it.source_channels = channels;
        }
    }
    Ok(())
}

/// For the Modify ▸ Audio Channels dialog on timeline clips, when a selected one is of an MXF with
/// a stream per track: how many channels to offer (the file's), and the ones the selected clips
/// play (none when they differ). None for other selections.
pub fn selected_clip_channels(s: &Session) -> Option<(u16, Vec<u16>)> {
    let q = s.active_sequence()?;
    let mut offered = None;
    let mut played = BTreeSet::new();
    for c in selected_audio_clips(s) {
        let Some((track, it)) = q.audio_tracks.iter().find_map(|t| Some((t.channels, t.item(c)?))) else { continue };
        match split_mxf(&s.project, it.item) {
            Some((_, layout)) => {
                offered = offered.max(Some(channel(total(&layout))));
                played.insert(file_wide(&layout, it, track).unwrap_or_default());
            }
            None => {
                played.insert(it.source_channels.clone());
            }
        }
    }
    let same = if played.len() == 1 { played.pop_first().unwrap_or_default() } else { Vec::new() };
    offered.map(|n| (n, same))
}
