//! Transition drag feedback: snaps to Start / Center / End at Cut, actual span and alignment, no
//! edit until release, one undo step.
use egui::vec2;
use filmcraft_engine::commands::preview_transition;
use filmcraft_project::TrackKind;
use filmcraft_time::Tick;
use serde_json::json;

use super::timeline_transition_move_ui::{Driver, zoomed};
use crate::support::{Drive, demo_session};

fn harness(effect: &str) -> Driver {
    let mut s = demo_session();
    s.execute("file.newSequence", json!({"name":"Transition drops","fps":24})).unwrap();
    let rate = s.sequence_rate();
    // Two 2 s clips: the cut between them has room on both sides for every alignment.
    for (at, frames) in [(0, 48), (48, 48)] {
        s.execute("timeline.place", json!({"item":5,"time":rate.tick_of(at).0,"duration":rate.tick_of(frames).0})).unwrap();
    }
    let mut d = zoomed(s);
    d.app().set_workspace("Effects");
    d.app().ui.effects_search = effect.to_string();
    d.frames(2);
    d
}

#[test]
fn transition_drag_snaps_to_start_center_and_end_at_cut_and_commits_that_span() {
    for (kind, effect, name) in [(TrackKind::Video, "cross_dissolve", "Cross Dissolve"), (TrackKind::Audio, "constant_power", "Constant Power")] {
        let mut d = harness(name);
        let q = d.sequence();
        let rate = q.settings.frame_rate;
        let clip = q.tracks(kind)[0].items[1].id;
        let clip_rect = d.rect(&format!("timeline.clip.{}", clip.0));
        let from = d.rect(&format!("effects.item.{effect}")).center();
        let before = d.app().session.project.to_json();
        let dur = if kind == TrackKind::Video {
            d.app().session.prefs.timeline.video_transition_duration(rate)
        } else {
            d.app().session.prefs.timeline.audio_transition_duration(rate)
        };
        let half = dur.mul_ratio(1, 2);
        // The cut is the second clip's start; the pointer lands on the outgoing clip (End),
        // on the cut itself (Center) or on the incoming clip (Start).
        let cut = clip_rect.left();
        let px_per_tick = clip_rect.width() / rate.tick_of(48).0 as f32;
        let x_of = |t: Tick| cut + (t - rate.tick_of(48)).0 as f32 * px_per_tick;
        let content = d.rect("timeline.tracks");
        let mut expected = Vec::new();
        d.pointer(from, Some(true));
        d.pointer(from + vec2(0.0, 10.0), None);
        for (align, label, tick) in [
            ("end", "End at Cut", rate.tick_of(30)),
            ("center", "Center at Cut", rate.tick_of(50)),
            ("start", "Start at Cut", rate.tick_of(48) + half + rate.tick_of(2)),
        ] {
            let to = egui::pos2(x_of(tick), clip_rect.center().y);
            d.pointer(to, None);
            let preview = d.find_element("timeline.transitionDropPreview").expect("transition preview while dragging");
            assert_eq!(preview["label"], label);
            let preview_rect = crate::support::rect_of(&preview);
            assert_eq!(d.app().session.project.to_json(), before, "hover must not edit");
            let (_, planned) = preview_transition(&d.app().session, &json!({"effect":effect,"clip":clip.0,"edge":"in","align":align}), kind).unwrap();
            let expected_left = (cut + (planned.start - rate.tick_of(48)).0 as f32 * px_per_tick).max(content.left());
            let expected_right = (expected_left + planned.duration.0 as f32 * px_per_tick).min(content.right());
            assert!(
                (preview_rect[0] as f32 - expected_left).abs() < 1.0 && (preview_rect[2] as f32 - (expected_right - expected_left)).abs() < 1.0,
                "{kind:?} {align}: preview {preview_rect:?}, cut {clip_rect:?}, planned {planned:?}, pps {}",
                d.app().ui.timeline.time.points_per_second
            );
            assert_eq!(planned.duration, dur);
            // the plan honours the alignment: End at Cut ends on the cut, Start at Cut begins on it
            let expected_start = match align {
                "end" => rate.tick_of(48) - dur,
                "start" => rate.tick_of(48),
                _ => rate.snap(rate.tick_of(48) - half),
            };
            assert_eq!(planned.start, expected_start, "{align}");
            expected.push((align, planned, to));
            if let Some(dir) = std::env::var_os("FILMCRAFT_UI_SNAPSHOT_DIR") {
                let dir = std::path::PathBuf::from(dir);
                std::fs::create_dir_all(&dir).unwrap();
                d.harness.render().unwrap().save(dir.join(format!("transition-{effect}-{align}.png"))).unwrap();
            }
        }
        // Release on the Start at Cut position: the committed transition is exactly the plan.
        let (align, planned, to) = expected.pop().unwrap();
        d.pointer(to, Some(false));
        // The drop is delivered in the pass after the release.
        d.frames(1);
        let applied = d.sequence().tracks(kind)[0].transitions.last().unwrap().clone();
        assert_eq!((applied.start, applied.duration, applied.from, applied.to), (planned.start, planned.duration, planned.from, planned.to), "{align}");
        d.exec("edit.undo", json!({}));
        assert_eq!(d.app().session.project.to_json(), before);
        d.frames(1);
        assert!(!d.has("timeline.transitionDropPreview"));
    }
}

#[test]
fn dropping_on_a_transition_keeps_its_span_and_undo_restores_its_settings() {
    let mut d = harness("Glitch");
    let clip = d.sequence().video_tracks[0].items[0].id;
    d.exec("sequence.applyVideoTransition", json!({"clip":clip.0,"edge":"out","effect":"glass","frames":36,"reverse":true,"params":{"seed":19}}));
    let id = d.sequence().video_tracks[0].transitions[0].id;
    let rate = d.sequence().settings.frame_rate;
    for placement in [json!({"align":"center"}), json!({"align":"start"}), json!({"align":"end"}), json!({"start":rate.tick_of(38).0})] {
        let mut params = placement;
        params["transition"] = json!(id.0);
        d.exec("sequence.setTransition", params);
        d.frames(2);
        let old = d.sequence().video_tracks[0].transitions[0].clone();
        let before = d.app().session.project.to_json();
        let strip = d.rect(&format!("timeline.transition.{}", id.0));
        let from = d.rect("effects.item.glitch").center();
        d.pointer(from, Some(true));
        d.pointer(from + vec2(0.0, 10.0), None);
        d.pointer(strip.center(), None);
        let preview = d.find_element("timeline.transitionDropPreview").unwrap();
        let [left, _, width, _] = crate::support::rect_of(&preview);
        assert!((left as f32 - strip.left()).abs() < 1.0 && (width as f32 - strip.width()).abs() < 1.0);
        assert_eq!(d.app().session.project.to_json(), before);
        d.pointer(strip.center(), Some(false));
        d.frames(1);
        let q = d.sequence();
        let [new] = q.video_tracks[0].transitions.as_slice() else { panic!("expected one replacement") };
        assert_eq!((new.start, new.duration, new.from, new.to), (old.start, old.duration, old.from, old.to));
        assert_eq!(new.effect, filmcraft_project::find_effect("glitch").unwrap().instance());
        assert!(!new.reverse);
        d.exec("edit.undo", json!({}));
        assert_eq!(d.app().session.project.to_json(), before);
    }
}

#[test]
fn transition_replacement_respects_track_kind_and_lock() {
    let mut d = harness("Glitch");
    let clip = d.sequence().audio_tracks[0].items[0].id;
    d.exec("sequence.applyAudioTransition", json!({"clip":clip.0,"edge":"in","effect":"constant_power","frames":16}));
    let old = d.sequence().audio_tracks[0].transitions[0].clone();
    let params = |name| json!({"transition":old.id.0,"effect":name});
    assert!(d.app().session.execute("sequence.setTransition", params("glitch")).is_err());
    d.exec("timeline.setTrack", json!({"track":"A1","locked":true}));
    assert!(d.app().session.execute("sequence.setTransition", params("constant_gain")).is_err());
    assert_eq!(d.sequence().audio_tracks[0].transitions[0], old);
    d.exec("timeline.setTrack", json!({"track":"A1","locked":false}));
    d.exec("sequence.setTransition", params("constant_gain"));
    let new = d.sequence().audio_tracks[0].transitions[0].clone();
    assert_eq!(new.effect.effect, "constant_gain");
    assert_eq!(new.range(), old.range());
}

#[test]
fn exponential_fade_on_an_isolated_audio_out_point_matches_the_plan_and_undoes() {
    for (start, frames, at_edge) in [(0, 180, true), (180, 30, false)] {
        let mut s = demo_session();
        s.execute("file.newSequence", json!({"name":"Isolated fade","fps":30})).unwrap();
        s.execute("sequence.snap", json!({"on":true})).unwrap();
        let rate = s.sequence_rate();
        s.execute("timeline.place", json!({"item":5,"track":"A1","time":rate.tick_of(start).0,"duration":rate.tick_of(frames).0})).unwrap();
        let clip = s.active_sequence().unwrap().audio_tracks[0].items[0].id;
        let params = json!({"effect":"exponential_fade","clip":clip.0,"edge":"out"});
        let before = s.project.to_json();
        let (_, plan) = preview_transition(&s, &params, TrackKind::Audio).unwrap();
        assert_eq!((plan.from, plan.to, plan.end()), (Some(clip), None, rate.tick_of(start + frames)));
        assert_eq!(s.project.to_json(), before);
        s.execute("effects.apply", params).unwrap();
        let applied = &s.active_sequence().unwrap().audio_tracks[0].transitions[0];
        assert_eq!((applied.range(), &applied.effect), (plan.range(), &plan.effect));
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(s.project.to_json(), before);

        let mut d = zoomed(s);
        d.app().set_workspace("Effects");
        d.app().ui.effects_search = "Exponential Fade".to_string();
        d.frames(2);
        let rect = d.rect(&format!("timeline.clip.{}", clip.0));
        let from = d.rect("effects.item.exponential_fade").center();
        let edge = rect.right_center();
        let inside = edge - vec2(rect.width() / frames as f32, 0.0);
        d.pointer(from, Some(true));
        d.pointer(from + vec2(0.0, 10.0), None);
        let release = if at_edge { edge } else { inside };
        for to in [edge, inside, release] {
            d.pointer(to, None);
            let preview = d.find_element("timeline.transitionDropPreview").expect("fade preview");
            assert_eq!(preview["label"], "End at Cut");
            assert_eq!(d.app().session.project.to_json(), before);
        }
        d.pointer(release, Some(false));
        d.frames(1);
        let q = d.sequence();
        let [fade] = q.audio_tracks[0].transitions.as_slice() else { panic!("expected one fade") };
        assert_eq!((fade.from, fade.to, fade.range(), &fade.effect), (plan.from, plan.to, plan.range(), &plan.effect));
        d.exec("edit.undo", json!({}));
        assert_eq!(d.app().session.project.to_json(), before);
    }
}
