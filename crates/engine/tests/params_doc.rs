//! Which parameter keys a command takes, by its params doc, and the warning for the others (#4599).

use filmcraft_engine::params_doc::doc_keys;
use filmcraft_engine::{command_specs, unknown_params, unknown_params_warning};
use serde_json::{Value, json};

#[test]
fn a_doc_names_its_keys_or_is_not_checked() {
    let rows: &[(&str, Option<&[&str]>)] = &[
        ("{}", Some(&[])),
        (r#"{"name":str,"parent":binId?}"#, Some(&["name", "parent"])),
        (r#"{"left":id,"followLinks"?:bool}"#, Some(&["left", "followLinks"])),
        (r#"{"delta":ticks|"deltaFrames":i64}"#, Some(&["delta", "deltaFrames"])),
        (r#"{"clip":id,"effect":index|id}|{"none":true}"#, Some(&["clip", "effect", "none"])),
        (r#"{"path":str} | {"back":true}"#, Some(&["path", "back"])),
        (r#"{"format":"srt|vtt"? (default: from the extension),"track":id?}"#, Some(&["format", "track"])),
        (r#"{"params":{param:value}?,"reverse":bool?}"#, Some(&["params", "reverse"])),
        // a key inside a nested value is not one of the command's own
        (r#"{"cameras":[{"angle":n,"name":str?}]?,"audio":str?}"#, Some(&["cameras", "audio"])),
        (r#"{"effect":"gaussian_blur|Gaussian Blur|…"}"#, Some(&["effect"])),
        (r#"{"preset":str?,"wait":bool?, …settings params}"#, None),
        (r#"{…settings params, "path":str?}"#, None),
        // `…` in a value's place stands for the value
        (r#"{"caption":id?,"start":…,"end":…}"#, Some(&["caption", "start", "end"])),
        // each spelling a handler reads, with its own type
        (r#"{"clips":[id]?|"clip":id?,"time":ticks?|"frame":i64?}"#, Some(&["clips", "clip", "time", "frame"])),
        // a note after the doc is not a key, and prose without parentheses is not a doc
        (r#"{"clips":[id]?} (explicit clips work without a selection)"#, Some(&["clips"])),
        (r#"{} (opens a dialog (agents use another command))"#, Some(&[])),
        (r#"{"clips":[id]?} (unclosed"#, None),
        (r#"{"a":str} (note) {"b":str}"#, None),
        (r#"{"a":str} + match options"#, None),
        ("as graphics.template.export", None),
        (r#"{"a":str"#, None),
    ];
    for (doc, want) in rows {
        assert_eq!(doc_keys(doc).as_deref(), *want, "{doc}");
    }
}

#[test]
fn unknown_params_by_the_params_doc() {
    let none: &[&str] = &[];
    let rows: Vec<(&str, &str, Value, &[&str])> = vec![
        ("a typo", "file.newBin", json!({"nme": "Selects"}), &["nme"]),
        ("the doc's keys", "file.newBin", json!({"name": "Selects", "parent": 1}), none),
        ("an extra key", "effects.setParam", json!({"clip": 1, "effect": 0, "param": "x", "value": 1, "bogusKey": 1}), &["bogusKey"]),
        ("an alternative in one entry", "timeline.trim", json!({"clip": 1, "edge": "in", "deltaFrames": 2}), none),
        ("seconds for time", "timeline.razor", json!({"seconds": 3.5}), none),
        ("timecode for time", "timeline.razor", json!({"timecode": "00:00:01:00"}), none),
        ("not a time form", "timeline.razor", json!({"secs": 3.5}), &["secs"]),
        ("a whole-doc alternative", "effects.select", json!({"none": true}), none),
        // `name` is a key of each camera, not of the command, so it doesn't hide the typo
        ("a nested key at the top", "multicam.editCameras", json!({"audoi": "all", "name": "Wide"}), &["audoi", "name"]),
        ("nested keys in place", "multicam.editCameras", json!({"cameras": [{"angle": 0, "name": "Wide"}], "audio": "all"}), none),
        ("clip for clips", "clip.enable", json!({"clip": 1}), none),
        ("wait", "file.newBin", json!({"name": "x", "wait": true}), none),
        ("an open doc isn't checked", "export.quick", json!({"anything": 1}), none),
        ("a doc with `…` values", "captions.setTimes", json!({"caption": 1, "startTme": 0}), &["startTme"]),
        ("a doc with a note after it", "edit.clear", json!({"clip": 1, "rippel": true}), &["rippel"]),
        ("params that aren't an object", "file.newBin", json!("x"), none),
        ("an unknown command", "no.such.command", json!({"x": 1}), none),
        // keys their docs used to leave out, though the commands read them
        ("generator", "file.newColorMatte", json!({"color": "#ff0000", "seconds": 2, "width": 640, "height": 360, "name": "Red", "bin": 1}), none),
        ("generator", "file.newCountingLeader", json!({"seconds": 2, "width": 640, "height": 360, "name": "Leader"}), none),
        ("generator", "file.newBarsAndTone", json!({"seconds": 2, "width": 640, "height": 360, "name": "Bars"}), none),
        ("generator", "file.newBlackVideo", json!({"seconds": 2, "width": 640, "height": 360, "name": "Black"}), none),
        ("generator", "file.newTransparentVideo", json!({"seconds": 2, "width": 640, "height": 360, "name": "Clear"}), none),
        (
            "transition",
            "effects.apply",
            json!({"clip": 1, "effect": "cross_dissolve", "edge": "in", "frames": 12, "align": "center", "params": {}, "reverse": true}),
            none,
        ),
        (
            "export",
            "file.exportMedia",
            json!({"path": "a.mp4", "gpuRendering": "off", "maxThreads": 2, "maxBitrateKbps": 9000, "keyframeDistance": 48, "sdr": true}),
            none,
        ),
        ("vertical text", "graphics.newVerticalText", json!({"text": "A", "newClip": true, "font": "x", "fontStyle": "Bold", "track": 1}), none),
        // vertical text has no paragraph box: `graphics.newText` applies `box` only when not vertical
        ("box on vertical text", "graphics.newVerticalText", json!({"text": "A", "box": [10, 10]}), &["box"]),
        ("template", "file.newProjectFromTemplate", json!({"template": "t", "force": true}), none),
        ("one path", "file.import", json!({"path": "a.wav"}), none),
        ("keyframe value", "effects.addKeyframe", json!({"clip": 1, "effect": "motion", "param": "scale", "time": 0, "value": 40.0}), none),
        ("reconnect", "media.reconnectFullRes", json!({"item": 1, "path": "a.mov", "force": true}), none),
        ("a new drag", "masks.translate", json!({"delta": [3, 1], "merge": "drag-1", "begin": true}), none),
    ];
    for (what, id, params, want) in rows {
        assert_eq!(unknown_params(id, &params), *want, "{what}: {id} {params}");
    }
}

/// `timeline.razor` declares `time` and the other forms `time_p` reads: `frame`, `seconds` and
/// `timecode`.
#[test]
fn every_time_form_is_taken_and_a_typo_is_not() {
    for key in ["time", "frame", "seconds", "timecode"] {
        assert_eq!(unknown_params("timeline.razor", &json!({key: 1})), Vec::<String>::new(), "{key}");
    }
    for key in ["tme", "secnds", "timecod", "fram"] {
        assert_eq!(unknown_params("timeline.razor", &json!({key: 1})), [key], "{key}");
    }
}

/// A key a command reads is taken, even when the command reads it through a helper it shares with
/// others: `edit_mask` reads `time`, `merge` and `begin` for every mask edit, `keyframe_op` reads
/// `mask`, `merge` and `begin` for every keyframe edit, `caption_ids` takes `caption` or
/// `captions`, `layers_p` falls back to `layer`, `strip_p` takes `track` for `strip`, and `angle_p`
/// reads `pageRelative`. A few commands read a second spelling themselves. `layer` is not taken
/// where it can never be used: commands that only run with two or three layers selected (the
/// selection wins over `layer`), and `graphics.distribute`, which needs three layers.
#[test]
fn keys_a_shared_helper_reads_are_taken() {
    let masks = ["masks.set", "masks.moveVertex", "masks.translate", "masks.addVertex", "masks.removeVertex", "masks.toggleVertexSmooth", "masks.roundCorners"];
    let keyframes = ["effects.addKeyframe", "effects.deleteKeyframe", "effects.moveKeyframe", "effects.setKeyframe", "effects.setInterpolation"];
    let captions =
        ["captions.merge", "captions.setText", "captions.setTimes", "captions.trim", "captions.move", "captions.duplicate", "captions.delete", "captions.goTo"];
    let layers = ["graphics.align", "graphics.alignFrame.left", "graphics.alignFrame.vcenter", "graphics.moveLayers"];
    let strips = [
        "mixer.setStrip",
        "mixer.setValue",
        "mixer.touch",
        "mixer.release",
        "mixer.deleteSubmix",
        "mixer.addInsert",
        "mixer.removeInsert",
        "mixer.setInsert",
        "mixer.addSend",
        "mixer.setSend",
        "mixer.removeSend",
        "mixer.setKeyframe",
        "mixer.deleteKeyframe",
        "mixer.moveKeyframe",
        "mixer.clearLane",
        "mixer.writeAutomation",
    ];
    let cases: [(&[&str], Value); 32] = [
        (&masks, json!({"time": 0, "merge": "drag-1", "begin": true})),
        (&masks, json!({"frame": 1, "seconds": 1.0, "timecode": "00:00:01:00"})),
        (&keyframes, json!({"mask": 0, "merge": true, "begin": true})),
        (&["effects.setInterpolation"], json!({"time": 0})),
        (&captions, json!({"caption": 1})),
        (&captions, json!({"captions": [1]})),
        (&layers, json!({"layer": 0})),
        (&strips, json!({"track": "A1"})),
        (&["clipMixer.setMode", "clipMixer.touch", "clipMixer.release"], json!({"strip": "A1"})),
        (&["clipMixer.touch", "clipMixer.release"], json!({"param": "pan"})),
        // found by recording the keys each command reads over the engine, automation and CLI tests
        (&["clip.breakoutToMono", "clip.generateAudioWaveform", "file.reveal", "media.makeOffline", "transcript.plan"], json!({"item": 1})),
        (&["clip.editOffline"], json!({"items": [1]})),
        (&["edit.find", "file.newSearchBin", "project.editSearchBin"], json!({"op": "contains"})),
        (&["graphics.setRoll"], json!({"preroll": 0, "easeIn": 0, "easeOut": 0, "postroll": 0})),
        (&["graphics.setResponsiveTime"], json!({"intro": 0, "outro": 0})),
        (&["graphics.template.export"], json!({"author": "a", "license": "b", "tags": ["c"]})),
        (&["lumetri.presets"], json!({"names": ["a"]})),
        (&["media.search"], json!({"match": {"fileName": true}})),
        (&["project.freeform.reset", "project.freeform.restoreArrangement"], json!({"width": 800})),
        (&["mediaBrowser.import"], json!({"path": "a"})),
        (&["mediaBrowser.openInSource"], json!({"paths": ["a"]})),
        (&["presets.apply", "presets.applyEffect"], json!({"name": "a"})),
        (&["multicam.cut"], json!({"clips": [1], "audioOnly": true})),
        (&["multicam.switchAngle", "multicam.cut", "multicam.cutToCamera"], json!({"camera": 1, "pageRelative": true})),
        (&["sequence.removeTransition"], json!({"transition": 1})),
        (&["timeline.rateStretch"], json!({"deltaFrames": 2})),
        (&["markers.addFlashCue"], json!({"durationFrames": 2})),
        (&["clip.enable", "multicam.cut", "sequence.joinThroughEdits"], json!({"clip": 1})),
        // read through a copy of the params handed to another handler
        (&["file.exportEdl", "file.exportFcp7Xml", "file.exportFcpxml", "file.exportOtio"], json!({"sequence": 1})),
        (&["media.reconnectFullRes", "media.replaceFootage"], json!({"confirmScriptSameFootage": true, "alignTimecode": true})),
        (&["graphics.newText", "graphics.newShape", "graphics.newRectangle"], json!({"frame": 1, "timecode": "00:00:01:00"})),
        // docs the parser could not read before, so these commands were not checked at all
        (&["graphics.newFromFile"], json!({"frame": 1, "seconds": 1.0, "timecode": "00:00:01:00"})),
    ];
    let mut warned = Vec::new();
    for (ids, params) in cases {
        for id in ids {
            let unknown = unknown_params(id, &params);
            if !unknown.is_empty() {
                warned.push(format!("{id} {unknown:?}"));
            }
        }
    }
    assert_eq!(warned, Vec::<String>::new());
    for id in ["graphics.alignGroup.top", "graphics.alignSelection.left", "graphics.distribute", "graphics.distributeHorizontally"] {
        assert_eq!(unknown_params(id, &json!({"layer": 0})), ["layer"], "{id}");
    }
}

/// Only the spellings a doc declares are taken: no other form of a key is inferred from its name,
/// so a key the handler never reads still warns.
#[test]
fn a_spelling_the_doc_does_not_declare_warns() {
    let rows: [(&str, Value, &str); 7] = [
        ("media.search", json!({"items": [1]}), "items"),
        ("timeline.razor", json!({"clips": [1]}), "clips"),
        ("timeline.razor", json!({"frames": 30}), "frames"),
        ("timeline.razor", json!({"ticks": 123}), "ticks"),
        ("file.newBin", json!({"parentTime": 1}), "parentTime"),
        // the replacement is forced, so the match options do nothing
        ("media.replaceFootage", json!({"item": 1, "path": "a.mov", "match": {"fileName": true}}), "match"),
        ("project.editSearchBin", json!({"bin": 1, "opp": "matches"}), "opp"),
    ];
    for (id, params, key) in rows {
        assert_eq!(unknown_params(id, &params), [key], "{id} {params}");
    }
}

#[test]
fn the_warning_names_the_keys_and_what_the_command_takes() {
    assert_eq!(unknown_params_warning("file.newBin", &json!({"name": "x"})), None);
    assert_eq!(
        unknown_params_warning("file.newBin", &json!({"nme": "x"})).as_deref(),
        Some("`file.newBin` ignores unknown parameter `nme` (it takes name, parent)")
    );
    assert_eq!(
        unknown_params_warning("edit.cut", &json!({"clips": [1]})).as_deref(),
        Some("`edit.cut` ignores unknown parameter `clips` (it takes no parameters)")
    );
}

/// Every command is checked except the few whose doc is open on purpose, so a doc the parser
/// can't read fails here instead of silently turning the check off for that command.
#[test]
fn every_command_is_checked_but_the_open_ones() {
    // these take any flat export setting (`…settings params`) on top of their own keys
    let open = ["export.presets.save", "export.resolve", "export.queue.add", "export.queue.addBin", "export.quick"];
    let unchecked: Vec<&str> = command_specs().iter().filter(|s| doc_keys(s.params).is_none()).map(|s| s.id).collect();
    assert_eq!(unchecked, open);
}
