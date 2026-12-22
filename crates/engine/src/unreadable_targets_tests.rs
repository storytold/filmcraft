//! A destructive command that is given a target it cannot read refuses it, naming the key. It
//! never falls back to what it acts on when no target is given (every transcript, the selection,
//! the first caption track): a caller who named something did not mean that.

use filmcraft_project::{ClipId, ItemId};
use filmcraft_time::Tick;
use serde_json::{Value, json};

use crate::{EngineError, Session};

/// The demo project with linked selection off, after `setup` has given the command something to
/// act on when no target is named.
fn session(setup: fn(&mut Session, &Ids)) -> (Session, Ids) {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s.execute("sequence.linkedSelection", json!({"on": false})).unwrap();
    s.state.selection.clear();
    s.state.project_selection.clear();
    let q = s.active_sequence().unwrap();
    let (v, a) = (&q.video_tracks[0].items[0], &q.audio_tracks[0].items[0]);
    let item = |name: &str| s.project.items.values().find(|i| i.name == name).map(|i| i.id).unwrap_or_else(|| panic!("no item {name}"));
    let ids = Ids { clip: v.id, start: v.start, audio: a.id, ocean: item("Ocean_Sunset.mp4"), dunes: item("Desert_Dunes.mp4") };
    assert_ne!(v.item, ids.dunes, "the replacement differs from the clip");
    setup(&mut s, &ids);
    (s, ids)
}

struct Ids {
    clip: ClipId,
    start: Tick,
    audio: ClipId,
    ocean: ItemId,
    dunes: ItemId,
}

fn project(s: &Session) -> String {
    serde_json::to_string(&*s.project).unwrap_or_default()
}

fn transcripts(s: &mut Session, ids: &Ids) {
    for i in [ids.ocean, ids.dunes] {
        s.execute("transcript.set", json!({"item": i.0, "transcript": {"words": [{"text": "keep", "start": 0, "end": 1000}]}})).unwrap();
    }
}

fn select_clip(s: &mut Session, ids: &Ids) {
    // the audio tracks' sync lock would refuse the ripple, with or without a target
    let audio = s.active_sequence().unwrap().audio_tracks.len();
    for n in 1..=audio {
        s.execute("timeline.setTrack", json!({"track": format!("A{n}"), "syncLock": false})).unwrap();
    }
    s.state.selection = vec![ids.clip];
    s.execute("playhead.set", json!({"time": (ids.start + Tick::from_seconds_f64(1.0)).0})).unwrap();
}

fn select_clip_with_effect(s: &mut Session, ids: &Ids) {
    s.execute("effects.apply", json!({"clips": [ids.clip.0], "effect": "gaussian_blur"})).unwrap();
    s.state.selection = vec![ids.clip];
}

fn select_clip_and_bin_item(s: &mut Session, ids: &Ids) {
    s.state.selection = vec![ids.clip];
    s.state.project_selection = vec![ids.dunes];
}

fn select_clip_and_open_source(s: &mut Session, ids: &Ids) {
    s.execute("source.open", json!({"item": ids.dunes.0})).unwrap();
    // Match Frame lines the Source playhead up with the program playhead: leave media before it
    s.execute("playhead.set", json!({"time": ids.start.0})).unwrap();
    s.execute("source.setPlayhead", json!({"frame": 50})).unwrap();
    s.state.selection = vec![ids.clip];
}

fn select_typed_audio(s: &mut Session, ids: &Ids) {
    s.execute("essentialSound.setType", json!({"clips": [ids.audio.0], "type": "dialogue"})).unwrap();
    s.state.selection = vec![ids.audio];
}

fn caption_track(s: &mut Session, _: &Ids) {
    s.execute("captions.newTrack", json!({})).unwrap();
}

fn selected_mask(s: &mut Session, ids: &Ids) {
    s.execute("masks.add", json!({"clip": ids.clip.0, "shape": "ellipse"})).unwrap();
}

fn selected_poster(s: &mut Session, ids: &Ids) {
    s.execute("clip.setPosterFrame", json!({"item": ids.dunes.0, "seconds": 1.0})).unwrap();
    s.state.project_selection = vec![ids.dunes];
}

#[test]
fn an_unreadable_target_is_refused_and_changes_nothing() {
    type Params = fn(&Ids) -> Value;
    #[rustfmt::skip]
    let rows: &[(&str, fn(&mut Session, &Ids), Params, &[Params])] = &[
        ("transcript.delete", transcripts, |_| json!({}), &[
            |i| json!({"item": [i.ocean.0]}),
            |i| json!({"item": i.ocean.0.to_string()}),
            |i| json!({"item": {"id": i.ocean.0}}),
            |_| json!({"item": null}),
            |_| json!({"item": true}),
            |i| json!({"items": i.ocean.0}),
            |_| json!({"items": []}),
            |i| json!({"items": [i.ocean.0.to_string()]}),
            |i| json!({"item": i.ocean.0, "items": [i.dunes.0]}),
        ]),
        ("edit.rippleDeleteHead", select_clip, |_| json!({}), &[
            |i| json!({"clips": i.clip.0}),
            |i| json!({"clip": [i.clip.0]}),
        ]),
        ("edit.removeAttributes", select_clip_with_effect, |_| json!({}), &[
            |i| json!({"clips": i.clip.0.to_string()}),
            |_| json!({"clip": null}),
        ]),
        ("clip.replaceFromBin", select_clip_and_bin_item, |i| json!({"clips": [i.clip.0]}), &[
            |i| json!({"clips": {"id": i.clip.0}, "item": i.dunes.0}),
            |i| json!({"clips": [i.clip.0], "item": i.dunes.0.to_string()}),
            |i| json!({"clips": [i.clip.0], "item": [i.dunes.0]}),
        ]),
        ("clip.replaceFromSource", select_clip_and_open_source, |_| json!({}), &[
            |_| json!({"clips": true}),
        ]),
        ("clip.replaceFromSourceMatchFrame", select_clip_and_open_source, |_| json!({}), &[
            |i| json!({"clip": [i.clip.0]}),
        ]),
        ("essentialSound.clearType", select_typed_audio, |_| json!({}), &[
            |_| json!({"clips": "all"}),
            |i| json!({"clip": [i.audio.0]}),
        ]),
        ("captions.deleteTrack", caption_track, |_| json!({}), &[
            |_| json!({"track": true}),
            |_| json!({"track": null}),
        ]),
        ("masks.remove", selected_mask, |_| json!({}), &[
            |_| json!({"mask": "0"}),
            |i| json!({"clip": i.clip.0.to_string()}),
            |_| json!({"effect": true}),
        ]),
        ("clip.clearPosterFrame", selected_poster, |_| json!({}), &[
            |i| json!({"item": i.dunes.0.to_string()}),
            |i| json!({"item": [i.dunes.0]}),
        ]),
    ];
    let mut wrong = Vec::new();
    for (id, setup, untargeted, bad) in rows {
        // with no target, the command acts on what it falls back to (so there is something to lose)
        let (mut s, ids) = session(*setup);
        let before = project(&s);
        s.execute(id, untargeted(&ids)).unwrap_or_else(|e| panic!("{id} with no target: {e}"));
        assert_ne!(project(&s), before, "{id} with no target changes the project");

        for params in *bad {
            let (mut s, ids) = session(*setup);
            let params = params(&ids);
            let before = project(&s);
            match s.execute(id, params.clone()) {
                Err(EngineError::BadParams { msg, .. }) if msg.contains('`') => {}
                other => wrong.push(format!("{id} {params}: expected a refusal naming the key, got {other:?}")),
            }
            if project(&s) != before {
                wrong.push(format!("{id} {params}: changed the project"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Clear Poster Frame refuses an unreadable `item` before anything about the clip it would fall
/// back to, such as a selected adjustment layer, which has no poster frame.
#[test]
fn clear_poster_frame_names_an_unreadable_item_before_the_selection() {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    let layer = s.execute("file.newAdjustmentLayer", json!({"seconds": 4})).unwrap()["item"].as_u64().unwrap();
    s.state.project_selection = vec![ItemId(layer)];
    match s.execute("clip.clearPosterFrame", json!({"item": null})) {
        Err(EngineError::BadParams { msg, .. }) => assert!(msg.contains("`item`"), "{msg}"),
        other => panic!("expected `item` to be refused, got {other:?}"),
    }
}

/// A side, mode or kind of trim that FilmCraft does not know used to trim the end of the clip, as a
/// regular trim, without a word.
#[test]
fn an_unknown_edge_or_kind_of_trim_is_refused() {
    let (mut s, ids) = session(|_, _| {});
    let clip = ids.clip.0;
    let caption = s.execute("captions.add", json!({"text": "keep"})).unwrap()["caption"].clone();
    let before = project(&s);
    let points = s.state.edit_points.clone();
    for wrong in [json!("start"), json!("In"), json!(""), json!(1)] {
        for (command, key, params) in [
            ("timeline.trim", "edge", json!({"clip": clip, "deltaFrames": -5})),
            ("timeline.trim", "mode", json!({"clip": clip, "edge": "out", "deltaFrames": -5})),
            ("timeline.rateStretch", "edge", json!({"clip": clip, "deltaFrames": -5})),
            ("captions.trim", "edge", json!({"caption": caption, "deltaFrames": -5})),
            ("trim.selectEditPoint", "edge", json!({"clip": clip})),
            ("trim.selectEditPoint", "kind", json!({"clip": clip, "edge": "out"})),
            ("trim.selectNearest", "kind", json!({})),
            ("sequence.applyVideoTransition", "edge", json!({"clip": clip})),
        ] {
            let mut params = params;
            params[key] = wrong.clone();
            let error = s.execute(command, params.clone()).err().unwrap_or_else(|| panic!("{command} {params} ran")).to_string();
            assert!(error.contains(&format!("`{key}` must be")), "{command} names the key: {error}");
        }
    }
    assert_eq!(project(&s), before);
    assert_eq!(s.state.edit_points, points);

    // left out, they still mean the end of the clip, trimmed as a regular trim
    let range = |s: &Session| s.active_sequence().unwrap().find_item(ids.clip).map(|(_, i)| (i.start, i.end())).unwrap();
    let was = range(&s);
    s.execute("timeline.trim", json!({"clip": clip, "deltaFrames": -5})).unwrap();
    assert_eq!(range(&s), (was.0, was.1 - s.sequence_rate().tick_of(5)));
}
