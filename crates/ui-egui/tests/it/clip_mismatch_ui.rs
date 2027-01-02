//! Headless UI tests of the Clip Mismatch Warning (Settings ▸ Timeline ▸ Show Clip Mismatch Warning
//! dialog, `panels::clip_mismatch`): the first clip dragged onto an empty sequence it doesn't match,
//! or put in with Overwrite, asks whether the sequence takes the clip's settings.
//!
//! Set `FILMCRAFT_UI_SNAPSHOT_DIR=<dir>` to also render offscreen with wgpu and write
//! `clip-mismatch.png`.

use crate::support::{Drive, builder, demo_session, driver, launch, save_snapshot, start, with_snapshots};
use egui::accesskit::{Role, Toggled};
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_project::BinEntry;
use filmcraft_time::FrameRate;
use serde_json::{Value, json};

/// The empty sequence the tests open, and the demo's movies, which don't match it.
const SEQUENCE: (u32, u32, FrameRate) = (1280, 720, FrameRate::FPS_25);
const CLIP: (u32, u32, FrameRate) = (1920, 1080, FrameRate::FPS_23_976);

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    /// The demo project with a new, empty 1280 x 720, 25 fps sequence open.
    fn new() -> Self {
        let mut s = demo_session();
        s.execute("file.newSequence", json!({"name": "Empty", "width": 1280, "height": 720, "fps": 25})).unwrap();
        let (harness, tx) = launch(s, with_snapshots(builder()));
        start(Driver { harness, tx })
    }

    fn wait_for(&mut self, id: &str) {
        for _ in 0..400 {
            if self.has(id) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.frames(1);
        }
        panic!("{id} never appeared");
    }

    fn dialog(&mut self) -> bool {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "clipMismatch")
    }

    fn settings(&mut self) -> (u32, u32, FrameRate) {
        let q = self.app().session.active_sequence().unwrap();
        (q.settings.width, q.settings.height, q.settings.frame_rate)
    }

    fn clips(&mut self) -> usize {
        self.app().session.active_sequence().unwrap().all_tracks().map(|t| t.items.len()).sum()
    }

    /// The first movie of the demo's Footage bin, shown in the Project panel (the bin opened in place).
    fn movie(&mut self) -> u64 {
        let p = &self.app().session.project;
        let bin = p
            .root
            .children
            .iter()
            .find_map(|e| match e {
                BinEntry::Bin(b) if b.name == "Footage" => Some(b.clone()),
                _ => None,
            })
            .expect("Footage bin");
        let movie = bin
            .children
            .iter()
            .find_map(|e| match e {
                BinEntry::Item(i) if p.item(*i).is_some_and(|it| it.has_video() && it.has_audio()) => Some(i.0),
                _ => None,
            })
            .expect("a movie in Footage");
        self.ok("ui.menu.invoke", json!({"id": "projectPanel.openBin", "params": {"bin": bin.id.0, "how": "inPlace"}}));
        self.wait_for(&format!("project.item.{movie}"));
        movie
    }

    fn drag_to_timeline(&mut self, item: u64) {
        self.ok("ui.drag", json!({"from": {"id": format!("project.item.{item}")}, "to": {"id": "timeline.tracks", "fx": 0.3, "fy": 0.1}, "steps": 16}));
        self.frames(4);
    }

    fn snapshot(&mut self, name: &str) {
        save_snapshot(self, 2, &format!("{name}.png"));
    }
}

#[test]
fn a_first_clip_that_does_not_match_asks_and_the_sequence_can_take_its_settings() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.drag_to_timeline(movie);
    let status = d.app().ui.status.clone();
    assert!(d.dialog(), "status: {status}");
    assert_eq!(d.clips(), 0, "nothing goes in before the answer");
    d.snapshot("clip-mismatch");
    d.ok("ui.click", json!({"label": "Change Sequence Settings"}));
    d.frames(3);
    assert!(!d.dialog());
    assert_eq!((d.settings(), d.clips()), (CLIP, 2), "picture and sound, in a sequence that took the clip's settings");
    // one undo takes the clip out and puts the sequence's settings back
    d.exec("edit.undo", json!({}));
    assert_eq!((d.settings(), d.clips()), (SEQUENCE, 0));
}

#[test]
fn keep_existing_settings_puts_the_clip_in_as_it_is() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.drag_to_timeline(movie);
    assert!(d.dialog());
    d.ok("ui.click", json!({"label": "Keep Existing Settings"}));
    d.frames(3);
    assert!(!d.dialog());
    assert_eq!((d.settings(), d.clips()), (SEQUENCE, 2));
    // the sequence holds clips now: the next one goes in without asking
    d.drag_to_timeline(movie);
    assert!(!d.dialog());
}

#[test]
fn escape_puts_nothing_in() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.drag_to_timeline(movie);
    assert!(d.dialog());
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(!d.dialog());
    assert_eq!((d.settings(), d.clips()), (SEQUENCE, 0));
}

#[test]
fn skipping_future_mismatches_takes_effect_only_after_a_successful_edit() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.drag_to_timeline(movie);
    let label = "Don't show again";
    d.harness.get_by_role_and_label(Role::CheckBox, label).focus();
    d.frames(2);
    d.ok("ui.key", json!({"key": "Space"}));
    d.frames(2);
    assert_eq!(d.harness.get_by_role_and_label(Role::CheckBox, label).accesskit_node().toggled(), Some(Toggled::True));
    d.snapshot("clip-mismatch-skip");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(d.app().session.prefs.timeline.clip_mismatch_warning);
    assert_eq!(d.clips(), 0);

    d.drag_to_timeline(movie);
    assert_eq!(d.harness.get_by_role_and_label(Role::CheckBox, label).accesskit_node().toggled(), Some(Toggled::False));
    d.ok("ui.click", json!({"label": label}));
    d.frames(2);
    d.ok("ui.click", json!({"label": "Change Sequence Settings"}));
    d.frames(3);
    assert_eq!((d.settings(), d.clips()), (CLIP, 2));
    assert!(!d.app().session.prefs.timeline.clip_mismatch_warning);

    d.exec("edit.undo", json!({}));
    d.frames(3);
    d.drag_to_timeline(movie);
    assert!(!d.dialog());
    assert_eq!((d.settings(), d.clips()), (SEQUENCE, 2), "future edits keep the sequence settings");
}

#[test]
fn with_the_warning_turned_off_the_clip_goes_in_as_it_is() {
    let mut d = Driver::new();
    d.exec("prefs.set", json!({"key": "timeline.clipMismatchWarning", "value": false}));
    let movie = d.movie();
    d.drag_to_timeline(movie);
    assert!(!d.dialog());
    assert_eq!((d.settings(), d.clips()), (SEQUENCE, 2));
}

/// The question open over the empty sequence settles: a few frames after it opens, no frame ends still asking egui to
/// run its pass again (the Program monitor's time strip, fitted to a sequence with no length, once corrected and wrote
/// back its view in every pass, and egui drew its discard warning over the menu bar).
#[test]
fn the_open_question_over_an_empty_sequence_settles() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.exec("source.open", json!({"item": movie}));
    d.ok("ui.menu.invoke", json!({"id": "source.overwrite", "params": {}}));
    d.frames(6);
    assert!(d.dialog());
    let mut asked = Vec::new();
    for _ in 0..6 {
        crate::support::step_repaint(&mut d.harness);
        asked.push(d.harness.output().platform_output.request_discard_reasons.iter().map(|c| c.reason.to_string()).collect::<Vec<_>>());
        // the question is still open over the still empty sequence in every sampled frame
        assert!(d.dialog(), "the question closed while sampling");
        assert_eq!(d.clips(), 0);
    }
    assert!(asked.iter().all(Vec::is_empty), "frames still asking for a rerun: {asked:?}");
}

/// An answer applies only to the clip and sequence the question showed: when the active sequence
/// changes while it is open, the answer makes no edit and says why.
#[test]
fn an_answer_after_the_sequence_changed_makes_no_edit() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.exec("source.open", json!({"item": movie}));
    d.ok("ui.menu.invoke", json!({"id": "source.overwrite", "params": {}}));
    d.frames(2);
    assert!(d.dialog());
    d.ok("ui.click", json!({"label": "Don't show again"}));
    d.frames(2);
    let asked = d.app().session.state.active_sequence;
    d.exec("file.newSequence", json!({"name": "Other", "width": 1280, "height": 720, "fps": 25}));
    d.frames(2);
    assert_ne!(d.app().session.state.active_sequence, asked, "another sequence is active");
    d.ok("ui.click", json!({"label": "Change Sequence Settings"}));
    d.frames(3);
    assert!(!d.dialog());
    assert_eq!((d.settings(), d.clips()), (SEQUENCE, 0), "the new sequence neither took the clip nor its settings");
    let session = &d.app().session;
    assert!(session.prefs.timeline.clip_mismatch_warning, "a stale answer cannot suppress the next warning");
    let first = asked.and_then(|id| session.project.sequence(id)).unwrap();
    assert_eq!(first.all_tracks().map(|t| t.items.len()).sum::<usize>(), 0, "nor did the sequence the question was about");
    assert!(d.app().ui.status.contains("Clip Mismatch"), "status: {}", d.app().ui.status);

    // the source clip changed: no edit either
    let mut d = Driver::new();
    let movie = d.movie();
    d.exec("source.open", json!({"item": movie}));
    d.ok("ui.menu.invoke", json!({"id": "source.overwrite", "params": {}}));
    d.frames(2);
    assert!(d.dialog());
    let session = &d.app().session;
    let other = session.project.items.keys().find(|id| id.0 != movie && filmcraft_engine::commands::clip_mismatch(session, **id).is_some());
    let other = other.expect("another clip that does not match the sequence").0;
    d.exec("source.open", json!({"item": other}));
    d.ok("ui.click", json!({"label": "Change Sequence Settings"}));
    d.frames(3);
    assert_eq!((d.settings(), d.clips()), (SEQUENCE, 0));
}

#[test]
fn overwrite_from_the_source_monitor_asks_too() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.exec("source.open", json!({"item": movie}));
    // the menu path, as the Overwrite button and the . key take
    let r = d.ok("ui.menu.invoke", json!({"id": "source.overwrite", "params": {}}));
    assert_eq!(r, json!({"dialog": "clipMismatch"}));
    d.frames(2);
    assert!(d.dialog());
    assert_eq!(d.clips(), 0);
    d.ok("ui.click", json!({"label": "Change Sequence Settings"}));
    d.frames(3);
    assert_eq!((d.settings(), d.clips()), (CLIP, 2));
}

/// Delete Redoable Actions asked while the Clip Mismatch Warning is open (a prompt of the same kind) still opens its
/// own question, so its `{"dialog": "deleteRedoable"}` reply names a prompt there is to answer.
#[test]
fn delete_redoable_opens_its_question_over_the_mismatch_warning() {
    let mut d = Driver::new();
    let movie = d.movie();
    d.exec("markers.markIn", json!({"seconds": 1.0}));
    d.exec("edit.undo", json!({}));
    d.exec("source.open", json!({"item": movie}));
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "source.overwrite", "params": {}})), json!({"dialog": "clipMismatch"}));
    d.frames(2);
    assert_eq!(d.ok("ui.menu.invoke", json!({"id": "history.deleteRedoable", "params": {}})), json!({"dialog": "deleteRedoable"}));
    d.frames(3);
    let keys: Vec<Value> = d.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().map(|dialog| dialog["key"].clone()).collect();
    assert!(keys.contains(&json!("history.deleteRedoable")) && keys.contains(&json!("clipMismatch")), "both questions are open: {keys:?}");
}
