//! Individual linked-clip selection and deletion (#680, #1163).

use crate::Session;
use filmcraft_project::ClipId;
use filmcraft_time::Tick;
use serde_json::json;

fn paired_sequence() -> (Session, [(ClipId, ClipId); 2]) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Individual selection", "video": 1, "audio": 1})).unwrap();
    let item = s.project.items.values().find(|i| i.has_video() && i.has_audio() && i.as_media().is_some()).unwrap().id;
    for frame in [0, 48] {
        s.execute("timeline.place", json!({"item": item.0, "frame": frame, "duration": s.sequence_rate().tick_of(48).0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    let pairs = [0, 1].map(|n| (q.video_tracks[0].items[n].id, q.audio_tracks[0].items[n].id));
    (s, pairs)
}

#[test]
fn linked_false_is_local_to_selection_and_respects_add_toggle() {
    for audio in [false, true] {
        let (mut s, [(video, sound), _]) = paired_sequence();
        let (selected, partner) = if audio { (sound, video) } else { (video, sound) };
        s.execute("timeline.select", json!({"clips": [selected.0]})).unwrap();
        assert_eq!(s.state.selection.len(), 2, "ordinary selection includes the partner");
        s.execute("timeline.select", json!({"clips": [selected.0], "linked": false})).unwrap();
        assert_eq!(s.state.selection, vec![selected]);
        assert!(s.state.linked_selection, "Alt selection does not change the global toggle");
        s.execute("timeline.select", json!({"clips": [partner.0], "add": true, "linked": false})).unwrap();
        assert_eq!(s.state.selection, vec![selected, partner]);
        s.execute("timeline.select", json!({"clips": [selected.0], "toggle": true, "linked": false})).unwrap();
        assert_eq!(s.state.selection, vec![partner]);
        s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
        for params in [json!({"clips": [selected.0]}), json!({"clips": [selected.0], "linked": true})] {
            s.execute("timeline.select", params).unwrap();
            assert_eq!(s.state.selection, vec![selected], "the global off toggle still applies");
        }
        s.execute("sequence.linkedSelection", json!({"on": true})).unwrap();
        s.execute("timeline.select", json!({"clips": [selected.0]})).unwrap();
        assert_eq!(s.state.selection.len(), 2);
    }
}

#[test]
fn implicit_clear_keeps_an_individually_selected_partner_and_undo() {
    for audio in [false, true] {
        let (mut s, [(video, sound), _]) = paired_sequence();
        let (selected, partner) = if audio { (sound, video) } else { (video, sound) };
        // Alt-click and the marquee preview can already hold a precise transient selection.
        // Test deletion independently of the timeline.select parameter handling.
        s.state.selection = vec![selected];
        let before = s.project.clone();
        s.execute("edit.clear", json!({})).unwrap();
        let q = s.active_sequence().unwrap();
        assert!(q.find_item(selected).is_none());
        assert!(q.find_item(partner).is_some(), "the unselected linked partner stays");
        assert!(s.state.linked_selection);
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(*s.project, *before, "one undo restores the pair");
    }
}

#[test]
fn implicit_ripple_delete_keeps_the_partner_on_an_unsynced_track() {
    for audio in [false, true] {
        let (mut s, [(video, sound), (next_video, next_sound)]) = paired_sequence();
        let (selected, partner, next, partner_next, partner_track) =
            if audio { (sound, video, next_sound, next_video, "V1") } else { (video, sound, next_video, next_sound, "A1") };
        s.execute("timeline.setTrack", json!({"track": partner_track, "syncLock": false})).unwrap();
        s.state.selection = vec![selected];
        let before = s.project.clone();
        s.execute("edit.rippleDelete", json!({})).unwrap();
        let q = s.active_sequence().unwrap();
        q.check().unwrap();
        assert!(q.find_item(selected).is_none());
        assert_eq!(q.find_item(partner).unwrap().1.start, Tick::ZERO);
        assert_eq!(q.find_item(next).unwrap().1.start, Tick::ZERO, "the selected track closes its gap");
        assert_eq!(q.find_item(partner_next).unwrap().1.start, s.sequence_rate().tick_of(48), "the unsynced partner track stays put");
        assert!(s.state.linked_selection);
        let after = s.project.clone();
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(*s.project, *before);
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(*s.project, *after);
    }
}

#[test]
fn individual_ripple_sync_lock_conflict_is_atomic() {
    for audio in [false, true] {
        let (mut s, [(video, sound), _]) = paired_sequence();
        let selected = if audio { sound } else { video };
        s.state.selection = vec![selected];
        let before = s.project.clone();
        let history = (s.history.undo.len(), s.history.redo.len());
        let error = s.execute("edit.rippleDelete", json!({})).unwrap_err();
        assert!(error.to_string().to_lowercase().contains("sync"), "{error}");
        assert_eq!(*s.project, *before, "a conflict must not delete either clip");
        assert_eq!(s.state.selection, vec![selected]);
        assert_eq!((s.history.undo.len(), s.history.redo.len()), history);
        assert!(s.state.linked_selection);
    }
}

#[test]
fn explicit_clear_and_ripple_targets_keep_the_linked_selection_setting() {
    for command in ["edit.clear", "edit.rippleDelete"] {
        for key in ["clip", "clips"] {
            for linked in [false, true] {
                let (mut s, [(video, sound), (next, _)]) = paired_sequence();
                for track in ["V1", "A1"] {
                    s.execute("timeline.setTrack", json!({"track": track, "syncLock": false})).unwrap();
                }
                s.execute("sequence.linkedSelection", json!({"on": linked})).unwrap();
                s.state.selection = vec![next];
                let params = if key == "clip" { json!({"clip": video.0}) } else { json!({"clips": [video.0]}) };
                s.execute(command, params).unwrap();
                let q = s.active_sequence().unwrap();
                assert!(q.find_item(video).is_none(), "{command} {key}");
                assert_eq!(q.find_item(sound).is_none(), linked, "{command} {key}: explicit targets retain link expansion");
                assert!(q.find_item(next).is_some(), "explicit targets do not delete the current selection");
            }
        }
    }
}

/// Grouped clips select (and so drag) together; Alt-click still picks one member.
#[test]
fn grouped_clips_select_together() {
    let (mut s, [(v0, a0), (v1, a1)]) = paired_sequence();
    s.execute("timeline.select", json!({"clips": [v0.0, v1.0], "linked": false})).unwrap();
    s.execute("clip.group", json!({})).unwrap();
    s.execute("timeline.select", json!({"clips": [v0.0]})).unwrap();
    for c in [v0, a0, v1, a1] {
        assert!(s.state.selection.contains(&c), "group member {c:?} is selected");
    }
    // the linked partner of a grouped clip brings the group along
    s.execute("timeline.select", json!({"clips": [a0.0]})).unwrap();
    for c in [v0, a0, v1, a1] {
        assert!(s.state.selection.contains(&c), "{c:?} is selected from the partner");
    }
    s.execute("timeline.select", json!({"clips": [v0.0], "linked": false})).unwrap();
    assert_eq!(s.state.selection, vec![v0], "Alt-click selects one member");
    s.execute("timeline.select", json!({"clips": [v0.0, v1.0], "linked": false})).unwrap();
    s.execute("clip.ungroup", json!({})).unwrap();
    s.execute("timeline.select", json!({"clips": [v0.0]})).unwrap();
    assert!(!s.state.selection.contains(&v1), "ungrouped clips select alone");
}

/// Copies of a group (Option-drag, copy and paste) form a group of their own: selecting a copy
/// leaves the originals alone, so the next drag moves or copies only what was clicked.
#[test]
fn copies_of_a_group_do_not_join_the_original_group() {
    for how in ["drag", "paste"] {
        let (mut s, [(v0, a0), (v1, a1)]) = paired_sequence();
        let originals = [v0, a0, v1, a1];
        s.execute("timeline.select", json!({"clips": [v0.0, a0.0, v1.0, a1.0], "linked": false})).unwrap();
        s.execute("clip.group", json!({})).unwrap();
        s.execute("timeline.select", json!({"clips": [v0.0]})).unwrap();
        let end = s.active_sequence().unwrap().duration();
        if how == "drag" {
            let q = s.active_sequence().unwrap();
            let moves: Vec<_> = originals
                .iter()
                .map(|c| {
                    let (t, i) = q.find_item(*c).unwrap();
                    json!({"clip": c.0, "track": t.0, "time": (i.start + end).0})
                })
                .collect();
            s.execute("timeline.move", json!({"moves": moves, "copy": true, "linked": false})).unwrap();
        } else {
            s.execute("edit.copy", json!({})).unwrap();
            s.set_playhead(end);
            s.execute("edit.paste", json!({})).unwrap();
        }
        let q = s.active_sequence().unwrap();
        let copies: Vec<_> = q.all_tracks().flat_map(|t| t.items.iter()).filter(|i| !originals.contains(&i.id)).map(|i| i.id).collect();
        assert_eq!(copies.len(), 4, "{how}: the whole group was copied");
        let g = |c| q.find_item(c).unwrap().1.group;
        assert!(g(copies[0]).is_some() && copies.iter().all(|c| g(*c) == g(copies[0])), "{how}: the copies are one group");
        assert_ne!(g(copies[0]), g(v0), "{how}: not the originals' group");
        s.execute("timeline.select", json!({"clips": [copies[0].0]})).unwrap();
        assert_eq!(s.state.selection.len(), 4, "{how}: a copy selects its own group");
        assert!(originals.iter().all(|c| !s.state.selection.contains(c)), "{how}: the originals stay unselected");
        s.execute("timeline.select", json!({"clips": [v0.0]})).unwrap();
        assert!(copies.iter().all(|c| !s.state.selection.contains(c)), "{how}: an original does not select the copies");
    }
}

/// A copy of one half of a linked pair is not linked: it has no partner to follow. Option-drag
/// copies came out that way; a pasted half carried a link of its own with no other member.
#[test]
fn a_copied_half_of_a_linked_pair_is_not_linked() {
    for how in ["drag", "paste", "paste insert"] {
        let (mut s, [(v0, a0), _]) = paired_sequence();
        s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
        s.execute("timeline.select", json!({"clips": [v0.0]})).unwrap();
        assert_eq!(s.state.selection, vec![v0]);
        let end = s.active_sequence().unwrap().duration();
        match how {
            "drag" => {
                let t = s.active_sequence().unwrap().find_item(v0).unwrap().0;
                s.execute("timeline.move", json!({"moves": [{"clip": v0.0, "track": t.0, "time": end.0}], "copy": true, "linked": false})).unwrap();
            }
            _ => {
                s.execute("edit.copy", json!({})).unwrap();
                s.set_playhead(end);
                s.execute(if how == "paste" { "edit.paste" } else { "edit.pasteInsert" }, json!({})).unwrap();
            }
        }
        let q = s.active_sequence().unwrap();
        let copies: Vec<_> = q.video_tracks[0].items.iter().filter(|i| i.start >= end).collect();
        assert_eq!(copies.len(), 1, "{how}: one clip was copied");
        assert_eq!(copies[0].link, None, "{how}: the copy has no partner to follow");
        assert!(q.audio_tracks[0].items.iter().all(|i| i.end() <= end), "{how}: no sound was copied");
        let link = |c| q.find_item(c).unwrap().1.link;
        assert!(link(v0).is_some() && link(v0) == link(a0), "{how}: the original pair stays linked");
    }
}

/// A pair copied together pastes as a pair: the pasted picture and sound share one link, a new
/// one, so they follow each other and not the originals.
#[test]
fn a_pair_copied_together_pastes_with_one_new_link() {
    for how in ["paste", "paste insert"] {
        let (mut s, [(v0, _), _]) = paired_sequence();
        s.execute("timeline.select", json!({"clips": [v0.0]})).unwrap();
        assert_eq!(s.state.selection.len(), 2, "{how}: Linked Selection selects the pair");
        let end = s.active_sequence().unwrap().duration();
        s.execute("edit.copy", json!({})).unwrap();
        s.set_playhead(end);
        s.execute(if how == "paste" { "edit.paste" } else { "edit.pasteInsert" }, json!({})).unwrap();
        let q = s.active_sequence().unwrap();
        let pasted = |t: &filmcraft_project::Track| t.items.iter().filter(|i| i.start >= end).map(|i| i.link).collect::<Vec<_>>();
        let (picture, sound) = (pasted(&q.video_tracks[0]), pasted(&q.audio_tracks[0]));
        assert_eq!((picture.len(), sound.len()), (1, 1), "{how}: the picture and the sound were pasted");
        assert!(picture[0].is_some() && picture[0] == sound[0], "{how}: the pasted pair shares one link");
        assert_ne!(picture[0], q.find_item(v0).unwrap().1.link, "{how}: a new link, not the originals'");
    }
}

/// A pasted clip whose linked partner finds no track of its kind is not linked: a pair pasted into
/// a sequence without audio tracks places its picture alone.
#[test]
fn a_pasted_clip_whose_partner_finds_no_track_is_not_linked() {
    let (mut s, [(v0, _), _]) = paired_sequence();
    s.execute("timeline.select", json!({"clips": [v0.0]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "No audio tracks", "video": 1, "audio": 0})).unwrap();
    assert!(s.active_sequence().unwrap().audio_tracks.is_empty(), "the new sequence has no audio track");
    s.set_playhead(Tick::ZERO);
    s.execute("edit.paste", json!({})).unwrap();
    let q = s.active_sequence().unwrap();
    assert_eq!(q.video_tracks[0].items.len(), 1, "the picture was pasted");
    assert_eq!(q.video_tracks[0].items[0].link, None, "its sound found no track, so it has no partner to follow");
}

/// Toggling a partly selected group flips the whole group one way: the requested clip decides
/// add or remove once, instead of each member flipping its own state.
#[test]
fn toggling_a_partly_selected_group_flips_it_as_a_whole() {
    let (mut s, [(v0, a0), (v1, a1)]) = paired_sequence();
    let group = [v0, a0, v1, a1];
    s.execute("timeline.select", json!({"clips": [v0.0, v1.0], "linked": false})).unwrap();
    s.execute("clip.group", json!({})).unwrap();
    // only v1 selected: toggling the unselected v0 adds the whole group
    s.execute("timeline.select", json!({"clips": [v1.0], "linked": false})).unwrap();
    s.execute("timeline.select", json!({"clips": [v0.0], "toggle": true})).unwrap();
    assert!(group.iter().all(|c| s.state.selection.contains(c)), "the whole group is selected: {:?}", s.state.selection);
    assert_eq!(s.state.selection.len(), 4, "no member is listed twice");
    // only v0 selected: toggling the selected v0 removes the whole group
    s.execute("timeline.select", json!({"clips": [v0.0], "linked": false})).unwrap();
    s.execute("timeline.select", json!({"clips": [v0.0], "toggle": true})).unwrap();
    assert!(s.state.selection.is_empty(), "the whole group is deselected: {:?}", s.state.selection);
}

/// One sound linked across `n` audio tracks: the same 48-frame sound placed at frame 0 on A1 to
/// An of a new sequence, then linked. Returns the sounds, A1's first.
fn sound_linked_across(s: &mut Session, n: usize) -> Vec<ClipId> {
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("file.newSequence", json!({"name": "Linked sounds", "video": 1, "audio": n})).unwrap();
    let item = s.project.items.values().find(|i| i.has_audio() && i.as_media().is_some()).unwrap().id;
    let len = s.sequence_rate().tick_of(48);
    for k in 1..=n {
        s.execute("timeline.place", json!({"item": item.0, "frame": 0, "track": format!("A{k}"), "duration": len.0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    assert!(q.audio_tracks.iter().all(|t| t.items.len() == 1), "one sound on each audio track");
    let sounds: Vec<ClipId> = q.audio_tracks.iter().map(|t| t.items[0].id).collect();
    s.execute("clip.link", json!({"clips": sounds.iter().map(|c| c.0).collect::<Vec<_>>()})).unwrap();
    let q = s.active_sequence().unwrap();
    let link = q.find_item(sounds[0]).unwrap().1.link;
    assert!(link.is_some() && sounds.iter().all(|c| q.find_item(*c).unwrap().1.link == link), "the sounds share one link");
    sounds
}

/// The clips of `q` whose link no other clip of `q` carries.
fn lone_links(q: &filmcraft_project::Sequence) -> Vec<ClipId> {
    let items: Vec<_> = q.all_tracks().flat_map(|t| t.items.iter()).collect();
    items.iter().filter(|i| i.link.is_some_and(|l| items.iter().filter(|o| o.link == Some(l)).count() < 2)).map(|i| i.id).collect()
}

/// Linked sounds copied from A1 and A2 and pasted (or Option-dragged) onto A1 alone both land on
/// A1. An overwrite puts the second over the first, so the survivor kept a link with no other
/// member, and the selection named the clip the overwrite removed.
fn two_linked_sounds_onto_one_track(how: &str) {
    let mut s = Session::default();
    let sounds = sound_linked_across(&mut s, 2);
    s.execute("timeline.select", json!({"clips": [sounds[0].0]})).unwrap();
    assert_eq!(s.state.selection.len(), 2, "{how}: Linked Selection selects both sounds");
    let end = s.active_sequence().unwrap().duration();
    if how == "drag" {
        let a1 = s.active_sequence().unwrap().audio_tracks[0].id;
        let moves: Vec<_> = sounds.iter().map(|c| json!({"clip": c.0, "track": a1.0, "time": end.0})).collect();
        s.execute("timeline.move", json!({"moves": moves, "copy": true, "linked": false})).unwrap();
    } else {
        s.execute("edit.copy", json!({})).unwrap();
        s.execute("file.newSequence", json!({"name": "One audio track", "video": 1, "audio": 1})).unwrap();
        s.set_playhead(Tick::ZERO);
        s.execute("edit.paste", json!({})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    assert_eq!(lone_links(q), Vec::<ClipId>::new(), "{how}: no clip keeps a link with no other member");
    // the copy at `end` on A1 for a drag, the one clip of the new sequence for a paste
    let survivors: Vec<ClipId> = if how == "drag" {
        q.audio_tracks[0].items.iter().filter(|i| i.start == end).map(|i| i.id).collect()
    } else {
        q.audio_tracks[0].items.iter().map(|i| i.id).collect()
    };
    assert_eq!(survivors.len(), 1, "{how}: one copy survives the overwrite");
    assert!(!sounds.contains(&survivors[0]), "{how}: the survivor is a new copy");
    assert_eq!(s.state.selection, survivors, "{how}: the selection holds the surviving copy and nothing else");
    q.check().unwrap();
}

#[test]
fn linked_sounds_pasted_onto_one_track_leave_no_lone_link() {
    two_linked_sounds_onto_one_track("paste");
}

#[test]
fn linked_sounds_option_dragged_onto_one_track_leave_no_lone_link() {
    two_linked_sounds_onto_one_track("drag");
}

/// Three linked sounds pasted into a sequence with two audio tracks: A3's sound falls back to A2
/// and replaces A2's. The two survivors still share the link, so they stay linked; pasted into one
/// track, the lone survivor is not linked.
#[test]
fn linked_sounds_pasted_onto_fewer_tracks_keep_the_link_only_with_a_partner() {
    for (tracks, linked) in [(2, true), (1, false)] {
        let mut s = Session::default();
        let sounds = sound_linked_across(&mut s, 3);
        s.execute("timeline.select", json!({"clips": [sounds[0].0]})).unwrap();
        assert_eq!(s.state.selection.len(), 3, "Linked Selection selects all three sounds");
        s.execute("edit.copy", json!({})).unwrap();
        s.execute("file.newSequence", json!({"name": "Fewer audio tracks", "video": 1, "audio": tracks})).unwrap();
        s.set_playhead(Tick::ZERO);
        s.execute("edit.paste", json!({})).unwrap();
        let q = s.active_sequence().unwrap();
        let pasted: Vec<_> = q.audio_tracks.iter().flat_map(|t| t.items.iter()).collect();
        assert_eq!(pasted.len(), tracks, "{tracks} tracks: one sound survives on each track");
        assert_eq!(lone_links(q), Vec::<ClipId>::new(), "{tracks} tracks: no clip keeps a link with no other member");
        assert_eq!(pasted.iter().all(|i| i.link.is_some()), linked, "{tracks} tracks: linked only with a partner");
        let mut selected = s.state.selection.clone();
        selected.sort_by_key(|c| c.0);
        let mut survivors: Vec<ClipId> = pasted.iter().map(|i| i.id).collect();
        survivors.sort_by_key(|c| c.0);
        assert_eq!(selected, survivors, "{tracks} tracks: the selection holds the surviving sounds and nothing else");
    }
}
