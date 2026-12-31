use serde_json::json;

use crate::Session;
use filmcraft_project::ClipId;
use filmcraft_time::{TICKS_PER_SECOND, Tick};

fn demo() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn captions_import_edit_export_and_burn_in() {
    let dir = std::env::temp_dir().join(format!("fc-cap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let srt = dir.join("talk.srt");
    std::fs::write(
        &srt,
        "\u{feff}1\r\n00:00:00,500 --> 00:00:02,000\r\nHello there\r\n\r\n2\r\n00:00:02,500 --> 00:00:04,000\r\nSecond line\r\nwith two rows\r\n",
    )
    .unwrap();
    let mut s = demo();
    let r = s.execute("file.import", json!({"paths": [srt.to_string_lossy()]})).unwrap();
    assert_eq!(r["documents"][0]["captions"], 2, "{r}");
    let q = s.active_sequence().unwrap();
    let rate = q.settings.frame_rate;
    let tr = q.caption_tracks[0].clone();
    assert_eq!(tr.name, "talk");
    assert_eq!(tr.captions[0].start, rate.snap_nearest(Tick(TICKS_PER_SECOND / 2)), "snapped to frames");
    let first = tr.captions[0].id;
    let second = tr.captions[1].id;

    // edit text, split, merge, trim, move, add at playhead, delete — each one undoable
    s.execute("captions.setText", json!({"caption": first.0, "text": "Hi!", "speaker": "Ann"})).unwrap();
    let split_at = rate.tick_of(rate.frame_at(tr.captions[1].start) + 10);
    let r = s.execute("captions.split", json!({"caption": second.0, "time": split_at.0})).unwrap();
    let right = ClipId(r["captions"][0].as_u64().unwrap());
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].captions.len(), 3);
    s.execute("captions.merge", json!({"captions": [second.0, right.0]})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].captions.len(), 2);
    s.execute("captions.trim", json!({"caption": second.0, "edge": "out", "deltaFrames": 12})).unwrap();
    s.execute("captions.move", json!({"captions": [second.0], "deltaFrames": 24})).unwrap();
    s.execute("playhead.set", json!({"seconds": 8.0})).unwrap();
    let r = s.execute("captions.add", json!({"text": "Added"})).unwrap();
    let added = ClipId(r["caption"].as_u64().unwrap());
    assert_eq!(s.state.caption_selection, vec![added]);
    s.execute("edit.clear", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().find_caption(added).is_none(), "Clear deletes selected captions");
    s.execute("edit.undo", json!({})).unwrap();
    assert!(s.active_sequence().unwrap().find_caption(added).is_some());
    let list = s.execute("captions.list", json!({})).unwrap();
    assert_eq!(list["tracks"][0]["captions"][0]["text"], "Hi!");
    assert_eq!(list["tracks"][0]["captions"][0]["speaker"], "Ann");
    s.active_sequence().unwrap().check().unwrap();

    // export in all three formats and read back: same texts
    for ext in ["srt", "vtt", "scc"] {
        let path = dir.join(format!("out.{ext}")).to_string_lossy().to_string();
        let r = s.execute("captions.export", json!({"path": path})).unwrap();
        assert_eq!(r["captions"], 3, "{ext}: {r}");
        let back = filmcraft_captions::parse(&std::fs::read(&path).unwrap(), filmcraft_captions::Format::from_name(ext).unwrap()).unwrap();
        let texts: Vec<String> = back.cues.iter().map(|c| filmcraft_project::plain_text(&c.text)).collect();
        assert_eq!(texts.len(), 3, "{ext}");
        assert_eq!(texts[0], "Hi!", "{ext}");
    }

    // the program renders captions; hiding the track removes them
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    let with = s.render_program(0.25).unwrap();
    s.execute("captions.hideAll", json!({})).unwrap();
    let without = s.render_program(0.25).unwrap();
    let diff = with.px.iter().zip(&without.px).filter(|(a, b)| (*a - *b).abs() > 0.05).count();
    assert!(diff > 200, "captions change the picture ({diff} samples)");
    let half = with.w * 4 * (with.h / 2);
    let top_diff = with.px[..half].iter().zip(&without.px[..half]).filter(|(a, b)| (*a - *b).abs() > 0.05).count();
    assert_eq!(top_diff, 0, "bottom-anchored captions stay in the lower half");
    s.execute("captions.showAll", json!({})).unwrap();
    let plan = filmcraft_render::plan::plan_frame(
        &s.project,
        s.state.active_sequence.unwrap(),
        s.playhead(),
        filmcraft_render::RenderOptions { scale: 0.25, captions: true, ..Default::default() },
        filmcraft_render::plan::DeviceCaps::ALL,
        &s.media.provider(s.project.clone(), s.services.clone()),
    );
    let cpu = filmcraft_render::plan::execute_cpu(&plan);
    let pd = cpu.px.iter().zip(&with.px).filter(|(a, b)| (*a - *b).abs() > 0.02).count();
    assert!(pd < cpu.px.len() / 200, "the GPU plan matches the CPU render ({pd})");

    // save/open keeps caption tracks
    let proj = dir.join("cap.fcproj").to_string_lossy().to_string();
    s.execute("file.saveAs", json!({"path": proj})).unwrap();
    let before = s.active_sequence().unwrap().caption_tracks.clone();
    s.execute("file.open", json!({"path": proj})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks, before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn caption_track_follows_sync_locked_insert() {
    let mut s = demo();
    s.execute("captions.newTrack", json!({"format": "CEA-608"})).unwrap();
    s.execute("playhead.set", json!({"seconds": 4.0})).unwrap();
    s.execute("captions.add", json!({"text": "later"})).unwrap();
    let start = s.active_sequence().unwrap().caption_tracks[0].captions[0].start;
    let item = s.project.items.values().find(|i| i.as_media().is_some_and(|m| m.info.has_video())).unwrap().id;
    s.execute("source.open", json!({"item": item.0})).unwrap();
    s.execute("playhead.set", json!({"seconds": 0.0})).unwrap();
    s.execute("source.insert", json!({})).unwrap();
    let after = s.active_sequence().unwrap().caption_tracks[0].captions[0].start;
    assert!(after > start, "caption moved right with the insert");
    s.active_sequence().unwrap().check().unwrap();
}

#[test]
fn caption_commands_need_tracks_and_navigate() {
    let mut s = demo();
    assert!(s.execute("captions.split", json!({})).is_err(), "disabled without captions");
    for (sec, text) in [(1.0, "one"), (3.0, "two"), (6.0, "three")] {
        s.execute("playhead.set", json!({"seconds": sec})).unwrap();
        s.execute("captions.add", json!({"text": text, "durationSeconds": 1.0})).unwrap();
    }
    s.execute("playhead.set", json!({"seconds": 0.0})).unwrap();
    s.execute("captions.next", json!({})).unwrap();
    s.execute("captions.next", json!({})).unwrap();
    let id = s.state.caption_selection[0];
    assert_eq!(s.active_sequence().unwrap().find_caption(id).unwrap().1.text, "two");
    s.execute("captions.previous", json!({})).unwrap();
    let id = s.state.caption_selection[0];
    assert_eq!(s.active_sequence().unwrap().find_caption(id).unwrap().1.text, "one");
    s.execute("captions.setStyle", json!({"color": "#ffff00", "anchor": "top", "size": 40})).unwrap();
    let st = &s.active_sequence().unwrap().caption_tracks[0].style;
    assert_eq!(st.color, [255, 255, 0, 255]);
    assert!(s.execute("captions.setStyle", json!({"anchor": "sideways"})).is_err());
    s.execute("captions.setTimes", json!({"caption": id.0, "startSeconds": 0.5, "endSeconds": 2.5})).unwrap();
    assert!(s.execute("captions.setTimes", json!({"caption": id.0, "endSeconds": 3.5})).is_err(), "would overlap `two`");
    s.execute("captions.deleteTrack", json!({"track": "C1"})).unwrap();
    assert!(s.active_sequence().unwrap().caption_tracks.is_empty());
}

#[test]
fn caption_list_track_filter_never_falls_back_to_every_track() {
    let mut s = demo();
    s.execute("captions.newTrack", json!({})).unwrap();
    s.execute("captions.newTrack", json!({})).unwrap();
    let all = s.execute("captions.list", json!({})).unwrap();
    let ids: Vec<u64> = all["tracks"].as_array().unwrap().iter().map(|t| t["id"].as_u64().unwrap()).collect();
    assert_eq!(ids.len(), 2, "{all}");
    for (i, id) in ids.iter().enumerate() {
        for sel in [json!(id), json!(format!("C{}", i + 1))] {
            let r = s.execute("captions.list", json!({"track": sel})).unwrap();
            let got: Vec<u64> = r["tracks"].as_array().unwrap().iter().map(|t| t["id"].as_u64().unwrap()).collect();
            assert_eq!(got, vec![*id], "{sel}");
        }
    }
    let missing = ids.iter().max().unwrap() + 999;
    for sel in [json!(missing), json!("C3"), json!("C0"), json!("nope")] {
        assert!(s.execute("captions.list", json!({"track": sel})).is_err(), "{sel} names no caption track");
    }
}

/// A sequence at `fps` whose time code starts at frame `start` (drop-frame when the rate has it),
/// with a caption at `seconds`; returns the session and the caption's start.
fn timecoded_sequence(fps: f64, start: i64, seconds: f64) -> (Session, Tick) {
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Master", "fps": fps, "video": 1, "audio": 0})).unwrap();
    s.edit_sequence("Timing", |q, _, _| {
        q.settings.drop_frame = q.settings.frame_rate.supports_drop_frame();
        q.start_timecode = start;
        Ok(())
    })
    .unwrap();
    s.execute("playhead.set", json!({"seconds": seconds})).unwrap();
    s.execute("captions.add", json!({"text": "Hello"})).unwrap();
    let at = s.active_sequence().unwrap().caption_tracks[0].captions[0].start;
    (s, at)
}

/// The first time code of an SCC or MCC file.
fn first_time_code(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).lines().find_map(|l| l.split_once('\t')).map(|(tc, _)| tc.to_string()).unwrap()
}

/// SCC and MCC time codes count from the sequence's start time code, as marker and EDL exports and
/// an MXF export's time code do, so the captions line up with a master that starts at 01:00:00;00.
/// An export's caption sidecar keeps the master's time codes too.
#[test]
fn scc_and_mcc_export_count_from_the_sequence_start_timecode() {
    let dir = std::env::temp_dir().join(format!("fc-cap-tc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut s, start) = timecoded_sequence(29.97, 107_892, 2.0); // 01:00:00;00
    let rate = filmcraft_captions::scc::RATE;
    let expected = rate.tick_of(107_892 + rate.frame_at(rate.snap_nearest(start)));
    for ext in ["scc", "mcc"] {
        let path = dir.join(format!("master.{ext}"));
        s.execute("captions.export", json!({"path": path.to_string_lossy()})).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let first = first_time_code(&bytes);
        assert!(first.starts_with("01:00:0"), "{ext}: the first time code is {first}");
        assert!(first.contains(';'), "{ext}: a 29.97 drop-frame sequence writes drop-frame time codes: {first}");
        let back = filmcraft_captions::parse(&bytes, filmcraft_captions::Format::from_name(ext).unwrap()).unwrap();
        assert_eq!(back.cues[0].start, expected, "{ext}: the caption keeps its place after the start time code");
    }
    // A ranged export's sidecar counts from the time code of its first frame, as an MXF export does.
    for ext in ["scc", "mcc"] {
        let out = dir.join(format!("range-{ext}.wav")).to_string_lossy().to_string();
        let range = json!({"range": "custom", "startTime": rate.tick_of(30).0, "endTime": rate.tick_of(150).0});
        let mut params = json!({"format": "wav", "path": out, "captionSidecar": ext, "wait": true});
        params.as_object_mut().unwrap().extend(range.as_object().unwrap().clone());
        s.execute("file.exportMedia", params).unwrap();
        let bytes = std::fs::read(dir.join(format!("range-{ext}.{ext}"))).unwrap();
        let back = filmcraft_captions::parse(&bytes, filmcraft_captions::Format::from_name(ext).unwrap()).unwrap();
        assert_eq!(back.cues[0].start, expected, "{ext} sidecar: the caption keeps its time code");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Re-importing an SCC or MCC export counts its time codes back from the sequence's start time
/// code, so the caption lands where it was; a file that counts from zero keeps its times.
#[test]
fn scc_and_mcc_import_count_from_the_sequence_start_timecode() {
    let dir = std::env::temp_dir().join(format!("fc-cap-tc-in-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut s, start) = timecoded_sequence(29.97, 107_892, 2.0); // 01:00:00;00
    for ext in ["scc", "mcc"] {
        for df in [true, false] {
            let path = dir.join(format!("master-{df}.{ext}")).to_string_lossy().to_string();
            s.execute("captions.export", json!({"path": path, "dropFrame": df})).unwrap();
            let r = s.execute("file.import", json!({"paths": [path]})).unwrap();
            assert_eq!(r["documents"][0]["warnings"], json!([]), "{r}");
            let back = s.active_sequence().unwrap().caption_tracks[0].captions[0].start;
            assert_eq!(back, start, "{ext}, drop-frame {df}: the caption lands where it was");
        }
    }
    // The same caption in a file that counts from 00:00:00;00 keeps its time, with a warning.
    let zero = dir.join("zero.scc");
    std::fs::write(&zero, "Scenarist_SCC V1.0\n\n00:00:01;19\t9420 9420 94ae 94ae 9476 9476 97a1 97a1 c8e5 ecec ef80 942f 942f\n\n00:00:05;00\t942c 942c\n\n")
        .unwrap();
    let r = s.execute("file.import", json!({"paths": [zero.to_string_lossy()]})).unwrap();
    let warnings = r["documents"][0]["warnings"].to_string();
    assert!(warnings.contains("start before the sequence's start timecode 01;00;00;00"), "{r}");
    let kept = filmcraft_captions::scc::RATE.tick_of(60); // 00:00:02;00, where the file shows it
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].captions[0].start, kept);
    let _ = std::fs::remove_dir_all(&dir);
}

/// On a 25 fps sequence that starts at 01:00:00:00, a caption at 2 s carries the label an MXF
/// export gives that frame, 01:00:02:00, in SCC and MCC, drop-frame or not. A ranged sidecar
/// agrees with `captions.export` frame for frame, even where 25 and 29.97 fps frames don't line up.
#[test]
fn scc_and_mcc_keep_the_start_label_on_other_rates() {
    let dir = std::env::temp_dir().join(format!("fc-cap-tc-25-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let scc = filmcraft_captions::scc::RATE;
    let first = |path: &std::path::Path, ext: &str| {
        let doc = filmcraft_captions::parse(&std::fs::read(path).unwrap(), filmcraft_captions::Format::from_name(ext).unwrap()).unwrap();
        doc.cues[0].start
    };
    let (mut s, _) = timecoded_sequence(25.0, 90_000, 2.0); // 01:00:00:00
    for ext in ["scc", "mcc"] {
        for df in [true, false] {
            let path = dir.join(format!("master-{df}.{ext}"));
            s.execute("captions.export", json!({"path": path.to_string_lossy(), "dropFrame": df})).unwrap();
            let label = filmcraft_time::format_timecode_frames(scc.frame_at(first(&path, ext)), scc, df);
            assert_eq!(label, if df { "01;00;02;00" } else { "01:00:02:00" }, "{ext}, drop-frame {df}");
        }
    }
    // 1.12 s from a range that starts at 0.04 s: 32.4 frames at 29.97 from the range start, 33.6
    // from the sequence start
    let (mut s, _) = timecoded_sequence(25.0, 90_000, 1.12);
    let direct = dir.join("direct.scc");
    s.execute("captions.export", json!({"path": direct.to_string_lossy(), "dropFrame": false})).unwrap();
    let out = dir.join("range.wav").to_string_lossy().to_string();
    let range = json!({"range": "custom", "startTime": TICKS_PER_SECOND / 25, "endTime": 3 * TICKS_PER_SECOND});
    let mut params = json!({"format": "wav", "path": out, "captionSidecar": "scc", "wait": true});
    params.as_object_mut().unwrap().extend(range.as_object().unwrap().clone());
    s.execute("file.exportMedia", params).unwrap();
    assert_eq!(first(&dir.join("range.scc"), "scc"), first(&direct, "scc"), "the sidecar and captions.export agree");
    let _ = std::fs::remove_dir_all(&dir);
}

fn caption_spans(s: &Session) -> Vec<(f64, f64, String)> {
    let secs = |t: Tick| (t.seconds() * 10.0).round() / 10.0; // the demo sequence snaps to 23.976 fps frames
    s.active_sequence().unwrap().caption_tracks[0].captions.iter().map(|c| (secs(c.start), secs(c.end()), c.text.clone())).collect()
}

/// (clip id, start) of the clips on V1, and every caption's start.
fn v1_and_caption_starts(s: &Session) -> (Vec<(u64, Tick)>, Vec<Tick>) {
    let q = s.active_sequence().unwrap();
    (q.video_tracks[0].items.iter().map(|i| (i.id.0, i.start)).collect(), q.caption_tracks[0].captions.iter().map(|c| c.start).collect())
}

#[test]
fn timeline_move_takes_the_listed_captions_along_in_one_undo_step() {
    let mut s = demo();
    for (sec, text) in [(1.0, "early"), (9.0, "late one"), (12.0, "late two")] {
        s.execute("playhead.set", json!({"seconds": sec})).unwrap();
        s.execute("captions.add", json!({"text": text, "durationSeconds": 1.0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    let ids: Vec<u64> = q.caption_tracks[0].captions.iter().map(|c| c.id.0).collect();
    let (clip, start) = (q.video_tracks[0].items[2].id, q.video_tracks[0].items[2].start);
    let (clips_before, caps_before) = v1_and_caption_starts(&s);
    let undo_before = s.history.undo.len();
    let shift = 2 * TICKS_PER_SECOND;

    // the captions named move by the clip's own offset; `early` is not named and stays
    let r = s
        .execute(
            "timeline.move",
            json!({"moves": [{"clip": clip.0, "track": "V1", "time": (start + Tick(shift)).0}], "linked": false, "captions": [ids[1], ids[2], ids[1]]}),
        )
        .unwrap();
    assert_eq!(r["captions"], json!([ids[1], ids[2]]), "each caption once");
    let (clips_after, caps_after) = v1_and_caption_starts(&s);
    assert_eq!(clips_after.iter().find(|c| c.0 == clip.0).unwrap().1, start + Tick(shift));
    assert_eq!(caps_after, vec![caps_before[0], caps_before[1] + Tick(shift), caps_before[2] + Tick(shift)]);
    assert_eq!(s.history.undo.len(), undo_before + 1, "clips and captions are one undo step");
    s.active_sequence().unwrap().check().unwrap();

    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(v1_and_caption_starts(&s), (clips_before, caps_before), "undo restores both");
}

#[test]
fn timeline_move_with_captions_that_cannot_follow_changes_nothing() {
    let mut s = demo();
    for (sec, text) in [(2.0, "stays"), (5.0, "moves")] {
        s.execute("playhead.set", json!({"seconds": sec})).unwrap();
        s.execute("captions.add", json!({"text": text, "durationSeconds": 1.0})).unwrap();
    }
    let q = s.active_sequence().unwrap();
    let moving = q.caption_tracks[0].captions[1].id.0;
    let (clip, start) = (q.video_tracks[0].items[1].id, q.video_tracks[0].items[1].start);
    let before = v1_and_caption_starts(&s);
    let undo_before = s.history.undo.len();

    // 4 s earlier would put `moves` on top of `stays`: the clip does not move either
    let back = Tick(start.0 - 4 * TICKS_PER_SECOND).max(Tick::ZERO);
    let r = s.execute("timeline.move", json!({"moves": [{"clip": clip.0, "track": "V1", "time": back.0}], "linked": false, "captions": [moving]}));
    assert!(r.is_err(), "the captions cannot follow: {r:?}");
    assert_eq!(v1_and_caption_starts(&s), before);
    assert_eq!(s.history.undo.len(), undo_before, "a refused move leaves no undo step");

    // a copy leaves the originals where they are, so there is nothing for captions to follow
    let r = s.execute("timeline.move", json!({"moves": [{"clip": clip.0, "track": "V2", "time": start.0}], "copy": true, "captions": [moving]}));
    assert!(r.is_err());
    assert_eq!(v1_and_caption_starts(&s), before);

    // a caption that does not exist, or sits on a locked track, refuses the move as well
    let missing = s.execute(
        "timeline.move",
        json!({"moves": [{"clip": clip.0, "track": "V1", "time": (start + Tick(TICKS_PER_SECOND)).0}], "captions": [987_654_321u64]}),
    );
    assert!(missing.is_err());
    assert_eq!(v1_and_caption_starts(&s), before, "the clip did not move either");
    s.execute("captions.setTrack", json!({"track": "C1", "locked": true})).unwrap();
    let locked =
        s.execute("timeline.move", json!({"moves": [{"clip": clip.0, "track": "V1", "time": (start + Tick(TICKS_PER_SECOND)).0}], "captions": [moving]}));
    assert!(locked.is_err());
    assert_eq!(v1_and_caption_starts(&s), before);
    assert_eq!(s.history.undo.len(), undo_before + 1, "only the lock itself was recorded");
    s.active_sequence().unwrap().check().unwrap();
}

/// One caption at 5 s, and the second clip of V1 (its id and start).
fn caption_and_second_clip(s: &mut Session) -> (u64, filmcraft_project::ClipId, Tick) {
    s.execute("playhead.set", json!({"seconds": 5.0})).unwrap();
    s.execute("captions.add", json!({"text": "one", "durationSeconds": 1.0})).unwrap();
    let q = s.active_sequence().unwrap();
    (q.caption_tracks[0].captions[0].id.0, q.video_tracks[0].items[1].id, q.video_tracks[0].items[1].start)
}

#[test]
fn timeline_move_refuses_a_malformed_captions_list() {
    let mut s = demo();
    let (cap, clip, start) = caption_and_second_clip(&mut s);
    let before = v1_and_caption_starts(&s);
    let undo_before = s.history.undo.len();
    let later = (start + Tick(TICKS_PER_SECOND)).0;
    // an absent `captions` is an empty list; anything but an array of caption ids is refused
    for captions in [json!("x"), json!(5), json!(null), json!({"id": cap}), json!([cap, "oops"]), json!([cap, null]), json!([cap, -1]), json!([cap, 1.5])] {
        let r = s.execute("timeline.move", json!({"moves": [{"clip": clip.0, "track": "V1", "time": later}], "linked": false, "captions": captions}));
        assert!(r.is_err(), "{captions} should be refused");
        assert_eq!(v1_and_caption_starts(&s), before, "{captions}: nothing moved, the clip included");
    }
    assert_eq!(s.history.undo.len(), undo_before, "refused moves leave no undo step");
    s.execute("timeline.move", json!({"moves": [{"clip": clip.0, "track": "V1", "time": later}], "linked": false})).unwrap();
}

#[test]
fn timeline_move_checks_the_captions_even_when_the_clips_keep_their_time() {
    let mut s = demo();
    let (cap, clip, start) = caption_and_second_clip(&mut s);
    let before = v1_and_caption_starts(&s);
    let same_time =
        |track: &str, captions: serde_json::Value| json!({"moves": [{"clip": clip.0, "track": track, "time": start.0}], "linked": false, "captions": captions});

    // a clip that only changes track gives the captions an offset of zero, but an unknown id is still refused
    assert!(s.execute("timeline.move", same_time("V2", json!([987_654_321u64]))).is_err());
    assert_eq!(v1_and_caption_starts(&s), before);
    // a real caption is accepted, and is not reported as moved: it did not
    let r = s.execute("timeline.move", same_time("V2", json!([cap]))).unwrap();
    assert!(r.get("captions").is_none(), "no caption moved: {r}");
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].captions[0].start, before.1[0]);
    // a locked caption track is refused at an offset of zero too
    s.execute("captions.setTrack", json!({"track": "C1", "locked": true})).unwrap();
    assert!(s.execute("timeline.move", same_time("V1", json!([cap]))).is_err());
    assert_eq!(s.active_sequence().unwrap().video_tracks[1].items.iter().filter(|i| i.id == clip).count(), 1, "the clip stayed on V2");
    // when they do move, the reply lists them
    s.execute("captions.setTrack", json!({"track": "C1", "locked": false})).unwrap();
    let later = (start + Tick(TICKS_PER_SECOND)).0;
    let r = s.execute("timeline.move", json!({"moves": [{"clip": clip.0, "track": "V2", "time": later}], "linked": false, "captions": [cap]})).unwrap();
    assert_eq!(r["captions"], json!([cap]), "{r}");
}

/// An insert already carries the unlocked, sync-locked caption tracks (once), so naming captions as
/// well would shift them a second time: the combination is refused.
#[test]
fn timeline_move_with_insert_leaves_sync_locked_captions_to_the_insert() {
    let mut s = demo();
    let (cap, clip, _) = caption_and_second_clip(&mut s);
    let before = v1_and_caption_starts(&s);
    let undo_before = s.history.undo.len();
    // inserted at the start, the clip lands before the caption, which the insert pushes later
    let to = 0;
    let r = s.execute("timeline.move", json!({"moves": [{"clip": clip.0, "track": "V1", "time": to}], "linked": false, "insert": true, "captions": [cap]}));
    assert!(r.is_err(), "insert and captions together are refused");
    assert_eq!(v1_and_caption_starts(&s), before);
    assert_eq!(s.history.undo.len(), undo_before);
    // the insert alone is unchanged, and still moves the sync-locked caption itself
    s.execute("timeline.move", json!({"moves": [{"clip": clip.0, "track": "V1", "time": to}], "linked": false, "insert": true})).unwrap();
    assert_ne!(s.active_sequence().unwrap().caption_tracks[0].captions[0].start, before.1[0], "the insert shifted the caption on its own");
}

#[test]
fn captions_duplicate_copies_and_overwrites() {
    let mut s = demo();
    for (sec, text) in [(1.0, "one"), (3.0, "two")] {
        s.execute("playhead.set", json!({"seconds": sec})).unwrap();
        s.execute("captions.add", json!({"text": text, "durationSeconds": 1.0})).unwrap();
    }
    let one = s.active_sequence().unwrap().caption_tracks[0].captions[0].id;
    // Option-drag: a copy 5 s later, the original stays; the copy is selected
    let r = s.execute("captions.duplicate", json!({"captions": [one.0], "delta": 5 * TICKS_PER_SECOND})).unwrap();
    assert_eq!(caption_spans(&s), vec![(1.0, 2.0, "one".into()), (3.0, 4.0, "two".into()), (6.0, 7.0, "one".into())]);
    assert_eq!(s.state.caption_selection.len(), 1);
    assert_eq!(r["captions"][0].as_u64(), Some(s.state.caption_selection[0].0));
    // a copy dropped half over `two` overwrites that half
    s.execute("captions.duplicate", json!({"captions": [one.0], "delta": TICKS_PER_SECOND * 3 / 2})).unwrap();
    assert_eq!(caption_spans(&s)[1..3], [(2.5, 3.5, "one".into()), (3.5, 4.0, "two".into())]);
    // never before zero; zero delta is nothing
    s.execute("captions.duplicate", json!({"captions": [one.0], "delta": -100 * TICKS_PER_SECOND})).unwrap();
    assert_eq!(caption_spans(&s)[0], (0.0, 1.0, "one".into()));
    assert!(s.execute("captions.duplicate", json!({"captions": [one.0], "delta": 0})).is_err());
    assert!(s.execute("captions.duplicate", json!({"captions": [one.0]})).is_err(), "needs a delta");
    assert!(s.execute("captions.duplicate", json!({"captions": [], "delta": TICKS_PER_SECOND})).is_err(), "needs a caption");
    let before = s.active_sequence().unwrap().caption_tracks[0].captions.len();
    s.execute("captions.duplicate", json!({"captions": [one.0, one.0], "delta": 20 * TICKS_PER_SECOND})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].captions.len(), before + 1, "a caption named twice is copied once");
    s.active_sequence().unwrap().check().unwrap();
}

#[test]
fn captions_copy_cut_and_paste() {
    let mut s = demo();
    // Copy / Paste with only captions selected copies captions, pasted at the playhead
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    s.execute("captions.add", json!({"text": "hi", "durationSeconds": 1.0})).unwrap();
    assert!(s.state.selection.is_empty());
    assert_eq!(s.execute("edit.copy", json!({})).unwrap()["copied"], 1);
    s.execute("playhead.set", json!({"seconds": 10.0})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(caption_spans(&s), vec![(1.0, 2.0, "hi".into()), (10.0, 11.0, "hi".into())]);
    assert!((s.playhead().seconds() - 11.0).abs() < 0.05, "the playhead moves past the paste");
    // Cut takes it away and Paste puts it back
    s.execute("edit.cut", json!({})).unwrap();
    assert_eq!(caption_spans(&s), vec![(1.0, 2.0, "hi".into())]);
    s.execute("playhead.set", json!({"seconds": 4.0})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    assert_eq!(caption_spans(&s)[1], (4.0, 5.0, "hi".into()));
    // copying clips afterwards makes Paste place clips again, not captions
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    assert!(s.state.caption_clipboard.is_empty() && !s.state.clipboard.is_empty());
    // undo takes back a caption paste as one step
    let mut s = demo();
    s.execute("captions.add", json!({"text": "x", "durationSeconds": 1.0})).unwrap();
    s.execute("edit.copy", json!({})).unwrap();
    s.execute("playhead.set", json!({"seconds": 5.0})).unwrap();
    s.execute("edit.paste", json!({})).unwrap();
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(caption_spans(&s).len(), 1);
}

#[test]
fn set_style_font_style() {
    let mut s = demo();
    s.execute("captions.add", json!({"text": "Styled", "seconds": 1.0})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].style.font_style, "SemiBold");
    s.execute("captions.setStyle", json!({"fontStyle": " Medium "})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].style.font_style, "Medium");
    assert_eq!(s.execute("captions.list", json!({})).unwrap()["tracks"][0]["style"]["fontStyle"], "Medium");
    s.execute("captions.setStyle", json!({"reset": true})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].style.font_style, "SemiBold");
}

/// The caption track language reaches TTML, and import can set it (#4025).
#[test]
fn caption_track_language_survives_import_and_ttml_export() {
    let dir = std::env::temp_dir().join(format!("fc-cap-lang-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let srt = dir.join("pt.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:02,000\nOlá\n").unwrap();
    let ttml = dir.join("out.ttml").to_string_lossy().to_string();
    let mut s = demo();
    let r = s.execute("captions.import", json!({"path": srt.to_string_lossy()})).unwrap();
    s.execute("captions.setTrack", json!({"track": "C1", "language": "pt-BR"})).unwrap();
    s.execute("captions.export", json!({"path": ttml, "track": "C1"})).unwrap();
    let xml = std::fs::read_to_string(&ttml).unwrap();
    assert!(xml.contains(r#"xml:lang="pt-BR""#), "{xml}");
    assert_eq!(r["language"], "en", "an SRT says nothing of its language: {r}");
    // import takes a language, and a TTML file brings its own
    let r = s.execute("captions.import", json!({"path": srt.to_string_lossy(), "language": "es-419"})).unwrap();
    assert_eq!(r["language"], "es-419");
    let r = s.execute("captions.import", json!({"path": ttml})).unwrap();
    assert_eq!(r["language"], "pt-BR");
    let list = s.execute("captions.list", json!({})).unwrap();
    let langs: Vec<&str> = list["tracks"].as_array().unwrap().iter().map(|t| t["language"].as_str().unwrap()).collect();
    assert_eq!(langs, ["pt-BR", "es-419", "pt-BR"], "new tracks go on top: {list}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `captions.export` lists the characters an SCC or MCC file cannot carry (#4023).
#[test]
fn caption_export_warns_about_characters_608_and_708_cannot_carry() {
    let dir = std::env::temp_dir().join(format!("fc-cap-charset-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = demo();
    s.execute("captions.newTrack", json!({"format": "CEA-608", "language": "pt-BR"})).unwrap();
    s.execute("captions.add", json!({"text": "Espere… isso é “demais” — não?", "seconds": 0.0, "durationSeconds": 2.0})).unwrap();
    let export = |s: &mut Session, ext: &str| s.execute("captions.export", json!({"path": dir.join(format!("cc.{ext}")).to_string_lossy()})).unwrap();
    let ellipsis = "CEA-608 has no \"…\" (U+2026): dropped once, first in the caption at 00:00:00;00";
    assert_eq!(export(&mut s, "scc")["warnings"], json!([ellipsis]));
    let em_dash = "CEA-708 has no \"—\" (U+2014): written as \"?\" once, first in the caption at 00:00:00;00";
    assert_eq!(export(&mut s, "mcc")["warnings"], json!([ellipsis, em_dash]));
    assert_eq!(export(&mut s, "srt")["warnings"], json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The data lines of an MCC file (one packet each).
fn mcc_packets(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path).unwrap().lines().filter(|l| l.contains('\t')).count()
}

/// The frames an export of `range` writes at MCC's 29.97 fps.
fn mcc_frames(range: filmcraft_time::TimeRange) -> usize {
    let (f0, f1) = filmcraft_export::frame_span(filmcraft_captions::mcc::RATE, range);
    usize::try_from(f1 - f0).unwrap()
}

/// `captions.export {"everyFrame": true}` writes an MCC packet on every frame of what an Entire
/// Sequence export renders, for SDI and frame-wrapped MXF (#4024); without it only the frames
/// with caption data get one.
#[test]
fn caption_export_writes_an_mcc_packet_on_every_frame_on_request() {
    let dir = std::env::temp_dir().join(format!("fc-cap-mcc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cc.mcc");
    let mut s = demo();
    s.execute("sequence.settings", json!({"fps": 29.97})).unwrap();
    s.execute("captions.add", json!({"text": "First", "seconds": 1.0, "durationSeconds": 1.0})).unwrap();
    s.execute("captions.add", json!({"text": "Last", "seconds": 3.0, "durationSeconds": 1.0})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let range = filmcraft_export::export_range(&s.project, seq, &filmcraft_export::ExportSettings::default()).unwrap();
    let frames = mcc_frames(range);
    s.execute("captions.export", json!({"path": path.to_string_lossy()})).unwrap();
    let sparse = mcc_packets(&path);
    assert!(sparse < frames, "{sparse} packets, {frames} frames");
    let r = s.execute("captions.export", json!({"path": path.to_string_lossy(), "everyFrame": true})).unwrap();
    assert_eq!(mcc_packets(&path), frames, "one packet per exported frame");
    assert_eq!(r["bytes"].as_u64(), Some(std::fs::metadata(&path).unwrap().len()), "{r}");
    let back = filmcraft_captions::parse(&std::fs::read(&path).unwrap(), filmcraft_captions::Format::Mcc).unwrap();
    assert_eq!(back.cues.len(), 2, "the captions still read back");
    // only for MCC
    let srt = dir.join("cc.srt").to_string_lossy().to_string();
    let err = s.execute("captions.export", json!({"path": srt, "everyFrame": true})).unwrap_err();
    assert!(err.to_string().contains("for MCC"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An Entire Sequence export of an empty sequence still renders a frame, so `everyFrame` on an
/// empty caption track writes that frame's packet.
#[test]
fn caption_export_every_frame_of_an_empty_sequence_writes_one_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.mcc");
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Empty", "fps": 29.97, "video": 1, "audio": 0})).unwrap();
    s.execute("captions.newTrack", json!({})).unwrap();
    s.execute("captions.export", json!({"path": path.to_string_lossy(), "everyFrame": true})).unwrap();
    let seq = s.state.active_sequence.unwrap();
    let range = filmcraft_export::export_range(&s.project, seq, &filmcraft_export::ExportSettings::default()).unwrap();
    assert_eq!(mcc_frames(range), 1, "{range:?}");
    assert_eq!(mcc_packets(&path), 1, "one packet for the one frame an export renders");
}

/// MCC is written at 29.97 fps, so `everyFrame` matches the video frames only in a 29.97 fps
/// sequence and is refused at any other rate, and past the 24 hours an MCC time code counts
/// rather than cut short. A sparse MCC exports in every case.
#[test]
fn caption_export_every_frame_needs_29_97_fps_and_at_most_24_hours() {
    let dir = std::env::temp_dir().join(format!("fc-cap-mcc-rate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cc.mcc").to_string_lossy().to_string();
    let mut s = Session::default();
    s.execute("file.newSequence", json!({"name": "Captions", "fps": 29.97, "video": 1, "audio": 0})).unwrap();
    s.execute("captions.add", json!({"text": "First", "seconds": 1.0, "durationSeconds": 1.0})).unwrap();
    // (sequence fps, everyFrame allowed)
    for (fps, allowed) in [(23.976, false), (24.0, false), (25.0, false), (29.97, true), (30.0, false), (50.0, false), (59.94, false)] {
        s.execute("sequence.settings", json!({"fps": fps})).unwrap();
        let r = s.execute("captions.export", json!({"path": path, "everyFrame": true}));
        assert_eq!(r.is_ok(), allowed, "{fps} fps: {r:?}");
        if let Err(e) = r {
            assert!(e.to_string().contains("needs 29.97 fps video"), "{fps} fps: {e}");
        }
        assert!(s.execute("captions.export", json!({"path": path})).is_ok(), "{fps} fps, sparse");
    }
    // a programme (here only captions) longer than an MCC time code's day
    s.execute("sequence.settings", json!({"fps": 29.97})).unwrap();
    s.execute("captions.add", json!({"text": "Late", "seconds": 25.0 * 3600.0})).unwrap();
    let err = s.execute("captions.export", json!({"path": path, "everyFrame": true})).unwrap_err();
    assert!(err.to_string().contains("24 hours"), "{err}");
    assert!(s.execute("captions.export", json!({"path": path})).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// An export's MCC sidecar with `captionSidecarEveryFrame` has a packet on every frame it
/// exports, and is refused when the export is not 29.97 fps or the sidecar not MCC.
#[test]
fn mcc_sidecar_has_a_packet_on_every_exported_frame_on_request() {
    let dir = std::env::temp_dir().join(format!("fc-cap-mcc-sidecar-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = demo();
    s.execute("sequence.settings", json!({"fps": 29.97})).unwrap();
    s.execute("captions.add", json!({"text": "First", "seconds": 1.0, "durationSeconds": 1.0})).unwrap();
    let range = filmcraft_time::TimeRange::new(Tick(TICKS_PER_SECOND / 2), Tick(3 * TICKS_PER_SECOND));
    let export = |s: &mut Session, name: &str, extra: serde_json::Value| {
        let out = dir.join(format!("{name}.wav")).to_string_lossy().to_string();
        let mut p = json!({"format": "wav", "path": out, "wait": true, "range": "custom", "startTime": range.start.0, "endTime": range.end().0});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        s.execute("file.exportMedia", p)
    };
    export(&mut s, "sparse", json!({"captionSidecar": "mcc"})).unwrap();
    let sparse = mcc_packets(&dir.join("sparse.mcc"));
    export(&mut s, "padded", json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true})).unwrap();
    let frames = mcc_frames(range);
    assert!(sparse < frames, "{sparse} packets, {frames} frames");
    assert_eq!(mcc_packets(&dir.join("padded.mcc")), frames, "one packet per exported frame");
    let err = export(&mut s, "srt", json!({"captionSidecar": "srt", "captionSidecarEveryFrame": true})).unwrap_err();
    assert!(err.to_string().contains("for MCC"), "{err}");
    let err = export(&mut s, "pal", json!({"captionSidecar": "mcc", "captionSidecarEveryFrame": true, "fps": 25})).unwrap_err();
    assert!(err.to_string().contains("needs 29.97 fps video"), "{err}");
    let err = export(&mut s, "none", json!({"captionSidecarEveryFrame": true})).unwrap_err();
    assert!(err.to_string().contains("set captionSidecar to mcc"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The frame each MCC packet is labelled with (`HH:MM:SS;FF`, counted at MCC's 29.97 fps, drop-frame).
fn mcc_label_frames(bytes: &[u8]) -> Vec<i64> {
    let rate = filmcraft_captions::mcc::RATE;
    let labels = String::from_utf8_lossy(bytes).lines().filter_map(|l| l.split_once('\t').map(|(tc, _)| tc.to_string())).collect::<Vec<_>>();
    labels
        .iter()
        .map(|tc| {
            let f: Vec<i64> = tc.split([':', ';']).map(|n| n.parse().unwrap()).collect();
            let label = Tick(TICKS_PER_SECOND * (f[0] * 3600 + f[1] * 60 + f[2])) + filmcraft_time::FrameRate::new(30, 1).tick_of(f[3]);
            filmcraft_captions::label_frame(label, rate, true)
        })
        .collect()
}

/// A ranged MCC sidecar with a packet on every frame, from a master starting at 01:00:00;00: the
/// packets carry the master's time codes (#4130) and cover exactly the exported frames, one label
/// after the other, rather than the sequence's first frames (#4024).
#[test]
fn every_frame_mcc_sidecar_of_a_range_pads_the_exported_frames_with_master_time_codes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _) = timecoded_sequence(29.97, 107_892, 12.0); // 01:00:00;00, a caption at 12 s
    let rate = filmcraft_captions::mcc::RATE;
    let (in_frame, out_frame) = (300, 600); // 01:00:10;00 up to 01:00:20;00
    let export = |s: &mut Session, name: &str, every_frame: bool| {
        let out = dir.path().join(format!("{name}.wav")).to_string_lossy().to_string();
        let p = json!({"format": "wav", "path": out, "wait": true, "range": "custom", "startTime": rate.tick_of(in_frame).0,
            "endTime": rate.tick_of(out_frame).0, "captionSidecar": "mcc", "captionSidecarEveryFrame": every_frame});
        s.execute("file.exportMedia", p).unwrap();
        std::fs::read(dir.path().join(format!("{name}.mcc"))).unwrap()
    };
    let sparse = export(&mut s, "sparse", false);
    let padded = export(&mut s, "padded", true);
    assert_eq!(first_time_code(&padded), "01:00:10;00", "the first packet is the first exported frame's");
    let frames = mcc_label_frames(&padded);
    let exported: Vec<i64> = (107_892 + in_frame..107_892 + out_frame).collect();
    assert!(frames.len() >= exported.len(), "{} packets for {} frames", frames.len(), exported.len());
    assert_eq!(frames[..exported.len()], exported[..], "a packet on every exported frame, each labelled one frame after the last");
    assert!(frames[exported.len()..].iter().all(|f| *f >= 107_892 + out_frame), "only end-of-caption packets after the last frame");
    // the caption keeps the time codes the sparse sidecar gives it
    let read = |b: &[u8]| {
        filmcraft_captions::parse(b, filmcraft_captions::Format::Mcc).unwrap().cues.iter().map(|c| (c.start, c.end, c.text.clone())).collect::<Vec<_>>()
    };
    let caption = read(&sparse);
    assert_eq!(caption.len(), 1, "{caption:?}");
    assert_eq!(read(&padded), caption, "padding keeps the caption's time codes");
}

/// An every-frame MCC sidecar is a continuous stream for a frame-wrapped MXF even with no captions:
/// with no caption track and with one empty track the export writes the same MCC, one empty
/// packet per exported frame labelled with its master time code (#5757 review).
#[test]
fn every_frame_mcc_sidecar_is_written_with_no_caption_track_or_an_empty_one() {
    let dir = tempfile::tempdir().unwrap();
    let rate = filmcraft_captions::mcc::RATE;
    let (in_frame, out_frame) = (300, 600); // 01:00:10;00 up to 01:00:20;00
    let export = |empty_track: bool| {
        let mut s = Session::default();
        s.execute("file.newSequence", json!({"name": "Master", "fps": 29.97, "video": 1, "audio": 0})).unwrap();
        s.edit_sequence("Timing", |q, _, _| {
            q.settings.drop_frame = true;
            q.start_timecode = 107_892; // 01:00:00;00
            Ok(())
        })
        .unwrap();
        if empty_track {
            s.execute("captions.newTrack", json!({})).unwrap();
        }
        let name = if empty_track { "empty" } else { "none" };
        let out = dir.path().join(format!("{name}.wav")).to_string_lossy().to_string();
        let p = json!({"format": "wav", "path": out, "wait": true, "range": "custom", "startTime": rate.tick_of(in_frame).0,
            "endTime": rate.tick_of(out_frame).0, "captionSidecar": "mcc", "captionSidecarEveryFrame": true});
        let r = s.execute("file.exportMedia", p).unwrap();
        let mcc = dir.path().join(format!("{name}.mcc"));
        assert!(mcc.exists(), "{name}: the MCC is written: {r}");
        std::fs::read(mcc).unwrap()
    };
    let (none, empty) = (export(false), export(true));
    let exported: Vec<i64> = (107_892 + in_frame..107_892 + out_frame).collect();
    for (name, bytes) in [("no track", &none), ("an empty track", &empty)] {
        assert_eq!(mcc_label_frames(bytes), exported, "{name}: one packet per exported frame, master time codes");
        assert!(filmcraft_captions::parse(bytes, filmcraft_captions::Format::Mcc).unwrap().cues.is_empty(), "{name}: no captions");
    }
    assert_eq!(mcc_label_frames(&none), mcc_label_frames(&empty), "an empty track makes no difference");
}

/// A caption at the In point of a ranged MCC sidecar with a packet on every frame: the file has no
/// frames before the range to load it in, so it shows from about its start frame (painted on), not
/// once a load of two characters a frame is done. The sparse sidecar loads it before the range.
#[test]
fn every_frame_mcc_sidecar_shows_a_caption_at_the_in_point_from_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _) = timecoded_sequence(29.97, 107_892, 25.0); // 01:00:00;00, a caption after the range
    let rate = filmcraft_captions::mcc::RATE;
    let (in_frame, out_frame) = (300, 600); // 01:00:10;00 up to 01:00:20;00
    s.execute("playhead.set", json!({"frame": in_frame})).unwrap();
    s.execute("captions.add", json!({"text": "A caption at the In point, long enough to load", "durationSeconds": 3.0})).unwrap();
    let export = |s: &mut Session, name: &str, every_frame: bool| {
        let out = dir.path().join(format!("{name}.wav")).to_string_lossy().to_string();
        let p = json!({"format": "wav", "path": out, "wait": true, "range": "custom", "startTime": rate.tick_of(in_frame).0,
            "endTime": rate.tick_of(out_frame).0, "captionSidecar": "mcc", "captionSidecarEveryFrame": every_frame});
        s.execute("file.exportMedia", p).unwrap();
        std::fs::read(dir.path().join(format!("{name}.mcc"))).unwrap()
    };
    let sparse = export(&mut s, "sparse", false);
    let padded = export(&mut s, "padded", true);
    let shown = |b: &[u8]| {
        let cues = filmcraft_captions::parse(b, filmcraft_captions::Format::Mcc).unwrap().cues;
        assert_eq!(cues.len(), 1, "{cues:?}");
        rate.frame_at(cues[0].start)
    };
    let master_in = 107_892 + in_frame;
    assert_eq!(shown(&sparse), master_in, "the sparse sidecar loads it before the range");
    let load = master_in - mcc_label_frames(&sparse)[0];
    assert_eq!(mcc_label_frames(&padded)[0], master_in, "no packet before the range");
    let late = shown(&padded) - master_in;
    assert!((0..load / 4).contains(&late), "shown {late} frames after the In point; a load takes {load}");
}

#[test]
fn caption_track_styles_copy_paste_and_saved_presets_are_undoable_and_persisted() {
    let dir = std::env::temp_dir().join(format!("fc-caption-style-presets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = demo();
    s.caption_style_presets.set_dir(&dir);
    let first = s.execute("captions.newTrack", json!({"name": "First"})).unwrap()["track"].as_u64().unwrap();
    let second = s.execute("captions.newTrack", json!({"name": "Second"})).unwrap()["track"].as_u64().unwrap();
    s.execute("playhead.set", json!({"seconds": 1.0})).unwrap();
    s.execute("captions.add", json!({"track": first, "text": "Keep my timing"})).unwrap();
    s.execute("playhead.set", json!({"seconds": 4.0})).unwrap();
    s.execute("captions.add", json!({"track": second, "text": "Also keep mine"})).unwrap();
    s.execute("captions.setStyle", json!({"track": first, "font": "Inter", "size": 42.0, "color": "#22aaff", "anchor": "top"})).unwrap();
    let first_style = s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == first).unwrap().style.clone();
    let second_captions = s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == second).unwrap().captions.clone();

    s.execute("captions.copyStyle", json!({"track": first})).unwrap();
    s.execute("captions.setStyle", json!({"track": second, "size": 24.0, "anchor": "bottom"})).unwrap();
    s.execute("captions.pasteStyle", json!({"track": second})).unwrap();
    let target = s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == second).unwrap();
    assert_eq!(target.style, first_style);
    assert_eq!(target.captions, second_captions, "style paste preserves caption text and timing");
    s.execute("edit.undo", json!({})).unwrap();
    let target = s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == second).unwrap();
    assert_eq!(target.style.size, 24.0, "pasting a style is one undo step");

    s.execute("captions.stylePreset.save", json!({"track": first, "name": "Broadcast Blue"})).unwrap();
    s.execute("captions.setStyle", json!({"track": first, "size": 18.0})).unwrap();
    s.execute("captions.stylePreset.apply", json!({"track": first, "name": "Broadcast Blue"})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == first).unwrap().style, first_style);
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(s.active_sequence().unwrap().caption_tracks.iter().find(|t| t.id.0 == first).unwrap().style.size, 18.0);
    let list = s.execute("captions.stylePreset.list", json!({})).unwrap();
    assert_eq!(list["presets"][0]["name"], "Broadcast Blue");

    let mut loaded = crate::captions::CaptionStyleLibrary::default();
    loaded.set_dir(&dir);
    assert_eq!(loaded.find("Broadcast Blue"), Some(first_style));
    assert!(loaded.delete("Broadcast Blue").unwrap());
    assert!(loaded.find("Broadcast Blue").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn caption_style_preset_commands_reject_hostile_parameters_without_mutation() {
    let mut s = demo();
    s.execute("captions.newTrack", json!({"name": "Hostile test"})).unwrap();
    let original_style = s.active_sequence().unwrap().caption_tracks[0].style.clone();
    for name in [String::new(), "x".repeat(101), "line\nbreak".to_string()] {
        assert!(s.execute("captions.stylePreset.save", json!({"track": "C1", "name": name})).is_err());
    }
    assert!(s.execute("captions.stylePreset.apply", json!({"track": "C1", "name": "missing"})).is_err());
    assert!(s.execute("captions.stylePreset.delete", json!({"name": "missing"})).is_err());
    assert!(s.execute("captions.pasteStyle", json!({"track": "C1"})).is_err());
    assert!(s.caption_style_presets.all().is_empty());
    assert_eq!(s.active_sequence().unwrap().caption_tracks[0].style, original_style);
}

#[test]
fn caption_style_preset_save_does_not_replace_a_file_that_failed_to_load() {
    let dir = std::env::temp_dir().join(format!("fc-caption-style-presets-invalid-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("caption-style-presets.json");
    let original = b"not a valid preset file";
    std::fs::write(&path, original).unwrap();

    let mut library = crate::captions::CaptionStyleLibrary::default();
    library.set_dir(&dir);
    assert!(library.save("Replacement", Default::default()).is_err());
    assert!(library.all().is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), original);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn caption_style_preset_save_and_load_share_unicode_name_normalization() {
    let dir = std::env::temp_dir().join(format!("fc-caption-style-presets-unicode-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut library = crate::captions::CaptionStyleLibrary::default();
    library.set_dir(&dir);
    library.save("Café", Default::default()).unwrap();
    library.save("CAFÉ", Default::default()).unwrap();
    assert_eq!(library.all().len(), 1);

    let mut loaded = crate::captions::CaptionStyleLibrary::default();
    loaded.set_dir(&dir);
    assert_eq!(loaded.all().len(), 1);
    assert!(loaded.find("CAFÉ").is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn caption_style_preset_save_requires_a_persistence_directory() {
    let mut library = crate::captions::CaptionStyleLibrary::default();
    assert!(library.save("Temporary", Default::default()).is_err());
    assert!(library.all().is_empty());

    let mut session = demo();
    session.execute("captions.newTrack", json!({"name": "No persistence"})).unwrap();
    assert!(session.execute("captions.stylePreset.save", json!({"track": "C1", "name": "Temporary"})).is_err());
    assert!(session.caption_style_presets.all().is_empty());
}

/// `toggle` takes a selected caption out of the selection and puts another in, leaving the other
/// captions and the clip selection as they are.
#[test]
fn select_toggle_removes_a_selected_caption_and_keeps_the_rest() {
    let mut s = demo();
    s.execute("captions.newTrack", json!({"format": "Subtitle"})).unwrap();
    let add = |s: &mut Session, at: f64| {
        s.execute("captions.add", json!({"track": "C1", "text": "Hi", "time": Tick::from_seconds_f64(at).0, "durationSeconds": 1.0})).unwrap()["caption"]
            .as_u64()
            .unwrap()
    };
    let (a, b) = (add(&mut s, 1.0), add(&mut s, 3.0));
    let clip = s.active_sequence().unwrap().video_tracks[0].items[0].id;
    s.execute("timeline.select", json!({"clips": [clip.0]})).unwrap();
    s.execute("captions.select", json!({"captions": [a, b], "add": true})).unwrap();
    s.execute("captions.select", json!({"captions": [a], "add": true, "toggle": true})).unwrap();
    assert_eq!(s.state.caption_selection, vec![ClipId(b)], "the toggled caption left the selection");
    assert!(s.state.selection.contains(&clip), "the clip stays selected");
    s.execute("captions.select", json!({"captions": [a], "add": true, "toggle": true})).unwrap();
    assert_eq!(s.state.caption_selection, vec![ClipId(b), ClipId(a)], "and toggles back in");
}

/// An export's STL, SCC or MCC caption sidecar reports what the file could not hold as it is, the
/// same warnings `captions.export` gives for the same captions; an SRT sidecar reports none.
#[test]
fn caption_sidecar_reports_what_the_file_could_not_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut s = demo();
    s.execute("sequence.settings", json!({"fps": 29.97})).unwrap();
    s.execute("captions.add", json!({"text": "Привет, мир — ok", "seconds": 1.0, "durationSeconds": 2.0})).unwrap();
    let rows = (1..=20).map(|i| format!("Row {i}")).collect::<Vec<_>>().join("\n");
    s.execute("captions.add", json!({"text": rows, "seconds": 4.0, "durationSeconds": 2.0})).unwrap();
    let drop_frame = s.active_sequence().unwrap().settings.drop_frame;
    let export = |s: &mut Session, sidecar: &str| {
        let out = dir.join(format!("{sidecar}.wav")).to_string_lossy().to_string();
        let p =
            json!({"format": "wav", "path": out, "wait": true, "range": "custom", "startTime": 0, "endTime": 7 * TICKS_PER_SECOND, "captionSidecar": sidecar});
        s.execute("file.exportMedia", p).unwrap()
    };
    for format in ["stl", "scc", "mcc"] {
        let direct = s.execute("captions.export", json!({"path": dir.join(format!("direct.{format}")).to_string_lossy(), "dropFrame": drop_frame})).unwrap();
        let lost = direct["warnings"].as_array().unwrap();
        assert!(!lost.is_empty(), "{format}: the captions lose something: {direct}");
        let v = export(&mut s, format);
        let sidecar = &v["captionSidecar"];
        assert!(std::path::Path::new(sidecar["path"].as_str().unwrap_or_default()).exists(), "{format}: {v}");
        assert_eq!(&sidecar["warnings"], &direct["warnings"], "{format}: the sidecar names what captions.export names");
    }
    let v = export(&mut s, "srt");
    assert_eq!(v["captionSidecar"]["warnings"], json!([]), "SubRip holds the text as it is: {v}");
}

/// Animated captions: a highlight colour turns the spoken-word
/// highlight on, "none" turns it off, a bad value is refused and changes nothing; the project
/// file keeps it.
#[test]
fn set_style_highlight_turns_animated_captions_on_and_off() {
    let mut s = demo();
    s.execute("captions.add", json!({"text": "Animated words", "seconds": 1.0})).unwrap();
    let style = |s: &Session| s.active_sequence().unwrap().caption_tracks[0].style.clone();
    assert_eq!(style(&s).highlight, None, "plain captions by default");
    s.execute("captions.setStyle", json!({"highlight": "#ffc800"})).unwrap();
    assert_eq!(style(&s).highlight, Some([255, 200, 0, 255]));
    assert_eq!(s.execute("captions.list", json!({})).unwrap()["tracks"][0]["style"]["highlight"], "#ffc800ff");
    let saved = serde_json::to_string(&style(&s)).unwrap();
    assert_eq!(serde_json::from_str::<filmcraft_project::CaptionStyle>(&saved).unwrap(), style(&s));
    for bad in [json!("yellowish"), json!(42), json!({"r": 1}), json!([255, 200, 0, "bad"]), json!([255, 200, 0]), json!("ffc800"), json!("#ffc8"), json!("#")]
    {
        assert!(s.execute("captions.setStyle", json!({"highlight": bad})).is_err(), "{bad}");
    }
    assert_eq!(style(&s).highlight, Some([255, 200, 0, 255]), "a refused value changes nothing");
    s.execute("captions.setStyle", json!({"highlight": "none"})).unwrap();
    assert_eq!(style(&s).highlight, None);
    // older projects without the field read as plain captions
    let old: filmcraft_project::CaptionStyle = serde_json::from_str(r#"{"font":"Inter"}"#).unwrap();
    assert_eq!(old.highlight, None);
}

/// Animated caption styles: each name is accepted and reported, an unknown name is refused and
/// changes nothing, and the project round-trips the chosen style; older projects play as the
/// word highlight.
#[test]
fn set_style_animation_selects_each_style_and_refuses_unknown_names() {
    use filmcraft_project::{CaptionAnimation, CaptionStyle};
    let mut s = demo();
    s.execute("captions.add", json!({"text": "Animated words", "seconds": 1.0})).unwrap();
    let style = |s: &Session| s.active_sequence().unwrap().caption_tracks[0].style.clone();
    assert_eq!(style(&s).animation, CaptionAnimation::Highlight, "the word highlight by default");
    for animation in CaptionAnimation::ALL {
        let name = animation.name();
        s.execute("captions.setStyle", json!({"animation": name})).unwrap();
        assert_eq!(style(&s).animation, animation);
        assert_eq!(s.execute("captions.list", json!({})).unwrap()["tracks"][0]["style"]["animation"], name);
    }
    s.execute("captions.setStyle", json!({"animation": "karaoke"})).unwrap();
    for bad in ["wobble", "", "1"] {
        assert!(s.execute("captions.setStyle", json!({"animation": bad})).is_err(), "{bad}");
    }
    assert_eq!(style(&s).animation, CaptionAnimation::Karaoke, "a refused value changes nothing");
    let saved = serde_json::to_string(&style(&s)).unwrap();
    assert_eq!(serde_json::from_str::<CaptionStyle>(&saved).unwrap(), style(&s));
    let old: CaptionStyle = serde_json::from_str(r#"{"font":"Inter"}"#).unwrap();
    assert_eq!(old.animation, CaptionAnimation::Highlight, "older projects play as the word highlight");
}

/// Animation settings: intensity and speed clamp to their ranges, direction and mode validate,
/// `captions.list` reports them, a reset restores the defaults and the project keeps them.
#[test]
fn set_style_animation_settings_clamp_validate_and_report() {
    use filmcraft_project::{CaptionAnimationMode, CaptionDirection, CaptionStyle};
    let mut s = demo();
    s.execute("captions.add", json!({"text": "Animated words", "seconds": 1.0})).unwrap();
    let style = |s: &Session| s.active_sequence().unwrap().caption_tracks[0].style.clone();
    let initial = style(&s);
    assert_eq!((initial.animation_intensity, initial.animation_speed), (1.0, 1.0));
    assert_eq!(initial.animation_direction, CaptionDirection::Bottom);
    assert_eq!(initial.animation_mode, CaptionAnimationMode::Continuous);
    s.execute("captions.setStyle", json!({"animationIntensity": 5.0, "animationSpeed": 0.0, "animationDirection": "left", "animationMode": "entry"})).unwrap();
    assert_eq!(style(&s).animation_intensity, 3.0, "clamped high");
    assert!((style(&s).animation_speed - 0.1).abs() < 1e-6, "clamped low");
    assert_eq!(style(&s).animation_direction, CaptionDirection::Left);
    assert_eq!(style(&s).animation_mode, CaptionAnimationMode::Entry);
    let listed = s.execute("captions.list", json!({})).unwrap();
    let shown = &listed["tracks"][0]["style"];
    assert_eq!(shown["animationIntensity"], 3.0);
    assert!((shown["animationSpeed"].as_f64().unwrap() - 0.1).abs() < 1e-6, "{shown}");
    assert_eq!(shown["animationDirection"], "left");
    assert_eq!(shown["animationMode"], "entry");
    for (key, bad) in
        [("animationDirection", json!("diagonal")), ("animationMode", json!("loop")), ("animationIntensity", json!("high")), ("animationSpeed", json!("fast"))]
    {
        assert!(s.execute("captions.setStyle", json!({key: bad})).is_err(), "{key}: {bad}");
    }
    assert_eq!(style(&s).animation_direction, CaptionDirection::Left, "refused values change nothing");
    let saved = serde_json::to_string(&style(&s)).unwrap();
    assert_eq!(serde_json::from_str::<CaptionStyle>(&saved).unwrap(), style(&s));
    s.execute("captions.setStyle", json!({"reset": true})).unwrap();
    assert_eq!(style(&s), CaptionStyle::default());
}
