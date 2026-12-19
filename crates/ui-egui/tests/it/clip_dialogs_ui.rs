//! Headless UI tests of the Edit / Clip / File menu dialogs (M3.10): Paste Attributes, Make
//! Subclip, Frame Hold Options, Modify ▸ Audio Channels, the Close Project prompt, and nested
//! menus (Clip ▸ Video Options ▸ Time Interpolation).

use std::sync::{Arc, atomic::Ordering, mpsc::channel};

use craft::host::{Files, Picked, ScriptedFiles};

use crate::support::{Drive, Launch, driver};
use egui::accesskit::Role;
use egui_kittest::kittest::{NodeT, Queryable};
use filmcraft_engine::project::{ItemKind, Label};
use filmcraft_engine::{Job, JobKind};
use serde_json::{Value, json};

driver! {
    Driver;
    const CLICK_SETTLE: usize = 3;
}

impl Driver {
    fn with_files(files: Arc<ScriptedFiles>) -> Self {
        let (tx, rx) = channel();
        let app = filmcraft_ui_egui::FilmcraftApp::new(crate::support::demo_session(), &egui::Context::default()).with_control(rx);
        let harness = crate::support::builder().build_eframe(move |cc| {
            let mut services = filmcraft_ui_egui::framework::HostServices::headless();
            services.files = files;
            filmcraft_ui_egui::framework::install_headless_with(&cc.egui_ctx, Arc::new(craft::window::system::NoWindows), services);
            app
        });
        crate::support::start(Self { harness, tx })
    }

    fn answer(&mut self, choice: &str) {
        self.ok("ui.dialog.confirm", json!({"dialog": "top", "choice": choice}));
        self.frames(3);
    }

    fn dialog_fields(&mut self, key: &str) -> Value {
        let dialogs = self.ok("ui.inspect", json!({}));
        dialogs["dialogs"].as_array().unwrap().iter().find(|dialog| dialog["key"] == key).expect("open dialog")["fields"].clone()
    }

    fn dialog_open(&mut self, key: &str) -> bool {
        self.ok("ui.inspect", json!({}))["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == key)
    }

    fn v1(&mut self, i: usize) -> filmcraft_engine::project::TrackItem {
        self.app().session.active_sequence().unwrap().video_tracks[0].items[i].clone()
    }

    fn item_named(&mut self, name: &str) -> u64 {
        self.app().session.project.items.values().find(|i| i.name == name).unwrap().id.0
    }

    /// The window is asked to close (Quit, Cmd+Q, its close button) for one frame.
    fn request_close(&mut self) {
        self.harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        self.frames(1);
    }

    /// The app sent `cmd` to the window in the last frame.
    fn sent(&self, cmd: &egui::ViewportCommand) -> bool {
        self.harness.output().viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.commands.contains(cmd))
    }

    /// Keep a foreground export in progress independently of encoder speed.
    fn start_export(&mut self) -> Job {
        let job = Job::new(1, "Export demo.mp4".into(), JobKind::Export);
        self.app().session.jobs.push(job.clone());
        job
    }

    fn export_warning(&mut self) -> bool {
        self.ok("ui.accessTree", json!({}))["nodes"].as_array().unwrap().iter().any(|node| {
            ["name", "value", "description"].iter().any(|key| node[key].as_str().is_some_and(|s| s.contains("Quitting now will interrupt the export.")))
        })
    }

    fn assert_close_accepted(&mut self) {
        assert!(!self.sent(&egui::ViewportCommand::Minimized(false)), "the window was raised for confirmation");
        // On macOS the runtime keeps the window alive until AppKit terminates the process.
        assert_eq!(self.sent(&egui::ViewportCommand::CancelClose), cfg!(target_os = "macos"));
        assert!(!self.dialog_open("quit"));
    }

    /// Answer the quit prompt, then deliver the close that the answer requested.
    fn confirm_quit(&mut self, answer: &str) {
        self.harness.get_by_role_and_label(Role::Button, answer).click();
        // the close is requested once the answer is carried out (Save writes the project first)
        let mut close = false;
        for _ in 0..10 {
            self.frames(1);
            close = self.sent(&egui::ViewportCommand::Close);
            if close {
                break;
            }
        }
        assert!(close, "confirming Quit requests a window close");
        assert!(self.app().quit_confirmed && !self.app().session.is_dirty());
        self.request_close();
        self.assert_close_accepted();
    }

    /// Make an unsaved change.
    fn edit(&mut self) {
        let c = self.v1(0);
        self.exec("timeline.select", json!({"clips": [c.id.0]}));
        self.menu("edit.label.yellow");
        assert!(self.app().session.is_dirty());
    }
}

/// What the form rows of [`command_forms_open_from_their_menu_and_send_the_cleaned_command`] share.
struct Forms {
    source: filmcraft_engine::project::TrackItem,
    target: filmcraft_engine::project::TrackItem,
    ocean: u64,
    rate: filmcraft_time::FrameRate,
}

/// One form row: opens the form from `menu`, checks the dialog `key` is open, fills it and checks the command it sent.
type FormRow = fn(&mut Driver, &Forms, &str, &str);

#[test]
fn command_forms_open_from_their_menu_and_send_the_cleaned_command() {
    let mut d = Driver::demo();
    let (source, target) = (d.v1(0), d.v1(2));
    let ocean = d.item_named("Ocean_Sunset.mp4");
    let f = Forms { source, target, ocean, rate: filmcraft_time::FrameRate::FPS_23_976 };
    let rows: [(&str, &str, FormRow); 12] = [
        ("edit.pasteAttributes", "pasteAttributes", paste_attributes),
        ("file.newOfflineFile", "offlineFile", new_offline_file),
        ("clip.makeSubclip", "makeSubclip", make_subclip),
        ("clip.modifyTimecode", "timecode", modify_timecode),
        ("clip.frameHoldOptions", "frameHold", frame_hold),
        ("timeline.clipMenu.clip.speedDuration", "speedDuration", speed_duration),
        ("sequence.transcribe", "transcribe", transcribe),
        ("clip.sceneEditDetection", "sceneDetect", scene_detect),
        ("markers.addFlashCue", "flashCue", flash_cue),
        ("sequence.normalizeMixTrack", "normalizeMix", normalize_mix),
        ("sequence.simplify", "simplify", simplify),
        ("clip.automateToSequence", "automate", automate),
    ];
    for (menu, key, row) in rows {
        row(&mut d, &f, menu, key);
    }
}

fn paste_attributes(d: &mut Driver, f: &Forms, menu: &str, key: &str) {
    let (source, target) = (&f.source, &f.target);
    d.exec("effects.setParam", json!({"clip": source.id.0, "effect": "motion", "param": "rotation", "value": 45.0}));
    d.exec("effects.setParam", json!({"clip": source.id.0, "effect": "opacity", "param": "opacity", "value": 25.0}));
    d.exec("effects.apply", json!({"clips": [source.id.0], "effect": "gaussian_blur"}));
    d.exec("timeline.select", json!({"clips": [source.id.0]}));
    d.exec("edit.copy", json!({}));
    d.exec("timeline.select", json!({"clips": [target.id.0]}));
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "opacity", "value": false}, {"field": "effect.gaussian_blur", "value": false}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    let pasted = d.v1(2);
    assert_eq!(pasted.effect("motion").unwrap().param("rotation").unwrap().value.as_f64(), Some(45.0));
    assert_eq!(pasted.effect("opacity").unwrap().param("opacity").unwrap().value.as_f64(), Some(100.0));
    assert!(pasted.effect("gaussian_blur").is_none());
}

/// Copy V1's first clip, turned and at half scale, and select the third, with Paste Attributes open on it.
fn open_paste_attributes(d: &mut Driver) -> (u64, u64) {
    let (source, target) = (d.v1(0).id.0, d.v1(2).id.0);
    d.exec("effects.setParam", json!({"clip": source, "effect": "motion", "param": "rotation", "value": 45.0}));
    d.exec("effects.setParam", json!({"clip": source, "effect": "motion", "param": "scale", "value": 50.0}));
    copy_and_open(d, source, target);
    (source, target)
}

fn copy_and_open(d: &mut Driver, source: u64, target: u64) {
    d.exec("timeline.select", json!({"clips": [source]}));
    d.exec("edit.copy", json!({}));
    d.exec("timeline.select", json!({"clips": [target]}));
    d.menu("edit.pasteAttributes");
    assert!(d.dialog_open("pasteAttributes"));
}

fn motion(d: &mut Driver, param: &str) -> f64 {
    d.v1(2).effect("motion").unwrap().param(param).unwrap().value.as_f64().unwrap()
}

/// What the check box of the category `key` shows: `None` while only some of its attributes are ticked.
fn category(d: &mut Driver, label: &str) -> Option<bool> {
    use egui::accesskit::Toggled;
    match d.harness.get_by_role_and_label(Role::CheckBox, label).accesskit_node().toggled().expect("a check box") {
        Toggled::True => Some(true),
        Toggled::False => Some(false),
        Toggled::Mixed => None,
    }
}

#[test]
fn a_category_ticks_all_its_attributes_and_shows_when_only_some_are() {
    const VIDEO: [&str; 8] = ["position", "scale", "rotation", "anchor", "antiFlicker", "opacity", "blend", "timeRemapping"];
    let mut d = Driver::demo();
    open_paste_attributes(&mut d);
    let ticks = |d: &mut Driver| {
        let fields = d.dialog_fields("pasteAttributes");
        VIDEO.map(|key| fields[key].as_bool().unwrap_or_else(|| panic!("no {key} in {fields}")))
    };
    assert_eq!((ticks(&mut d), category(&mut d, "Video")), ([true; 8], Some(true)));
    d.click("pasteAttributes.category.video");
    assert_eq!((ticks(&mut d), category(&mut d, "Video")), ([false; 8], Some(false)));
    d.click("pasteAttributes.scale");
    assert_eq!(category(&mut d, "Video"), None, "some are ticked");
    d.click("pasteAttributes.category.video");
    assert_eq!((ticks(&mut d), category(&mut d, "Video")), ([true; 8], Some(true)), "a click on a mixed category ticks the rest");
    // an agent sets a category as it sets one attribute
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "category.video", "value": false}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "scale", "value": true}));
    d.frames(2);
    assert_eq!(category(&mut d, "Video"), None);
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!((motion(&mut d, "scale"), motion(&mut d, "rotation")), (50.0, 0.0), "only Scale was pasted");
}

#[test]
fn paste_attributes_lists_only_what_was_copied() {
    let mut d = Driver::demo();
    open_paste_attributes(&mut d);
    let fields = d.dialog_fields("pasteAttributes");
    assert!(fields.get("opacityMasks").is_none() && fields.get("markers").is_none(), "the clip has no masks and no markers: {fields}");
    assert_eq!(fields["label"], false, "the label is left alone unless asked for");
    d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
    d.frames(3);

    d.exec("sequence.linkedSelection", json!({"on": false}));
    let sounds = d.app().session.active_sequence().unwrap().audio_tracks[0].items.clone();
    copy_and_open(&mut d, sounds[0].id.0, sounds[1].id.0);
    let fields = d.dialog_fields("pasteAttributes");
    assert!(fields.get("volume").is_some() && fields.get("position").is_none(), "{fields}");
    assert!(d.harness.query_by_role_and_label(Role::CheckBox, "Video").is_none(), "no picture was copied");
}

/// A copied clip without masks offers none, so pasting all that is listed leaves the other clip's masks as they are.
/// One with masks offers them, and pasting them replaces the other clip's.
#[test]
fn paste_attributes_leaves_masks_alone_unless_some_were_copied() {
    let mut d = Driver::demo();
    let (source, target) = (d.v1(0).id.0, d.v1(2).id.0);
    d.exec("effects.setParam", json!({"clip": source, "effect": "opacity", "param": "opacity", "value": 25.0}));
    for _ in 0..2 {
        d.exec("masks.add", json!({"clip": target, "effect": "opacity", "shape": "ellipse"}));
    }
    let opacity = |d: &mut Driver| {
        let effect = d.v1(2).effect("opacity").unwrap().clone();
        (effect.param("opacity").unwrap().value.as_f64().unwrap(), effect.masks.len())
    };
    copy_and_open(&mut d, source, target);
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(opacity(&mut d), (25.0, 2), "the opacity is pasted and the masks stay");

    d.exec("masks.add", json!({"clip": source, "effect": "opacity", "shape": "ellipse"}));
    copy_and_open(&mut d, source, target);
    assert_eq!(d.dialog_fields("pasteAttributes")["opacityMasks"], true, "the copied clip has a mask now");
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(opacity(&mut d).1, 1, "the copied mask replaces them");
}

#[test]
fn paste_attributes_stays_away_until_the_next_copy() {
    let mut d = Driver::demo();
    let (source, target) = open_paste_attributes(&mut d);
    let skip = json!({"dialog": "top", "fields": [{"field": "scale", "value": false}, {"field": "skipUntilCopy", "value": true}]});
    d.ok("ui.dialog.set", skip.clone());
    d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
    d.frames(3);
    d.menu("edit.pasteAttributes");
    assert!(d.dialog_open("pasteAttributes"), "Cancel keeps nothing");

    d.ok("ui.dialog.set", skip);
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!((motion(&mut d, "scale"), motion(&mut d, "rotation")), (100.0, 45.0));
    d.exec("effects.setParam", json!({"clip": target, "effect": "motion", "param": "rotation", "value": 0.0}));
    d.menu("edit.pasteAttributes");
    assert!(!d.dialog_open("pasteAttributes"), "the window stays away");
    assert_eq!((motion(&mut d, "scale"), motion(&mut d, "rotation")), (100.0, 45.0), "pasted with the same ticks");

    copy_and_open(&mut d, source, target);
    assert_eq!(d.dialog_fields("pasteAttributes")["scale"], true, "a new copy starts afresh");

    // a copy made while the window is open, as an agent can, even of the same clip: the ticks were not chosen for it
    d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
    d.frames(3);
    for copied in [target, source] {
        copy_and_open(&mut d, source, target);
        d.ok("ui.dialog.set", json!({"dialog": "top", "field": "skipUntilCopy", "value": true}));
        d.exec("timeline.select", json!({"clips": [copied]}));
        d.exec("edit.copy", json!({}));
        d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
        d.frames(3);
        assert_eq!(d.app().session.state.attribute_choice, None, "copied {copied}");
    }

    // another project opened under the window, as an agent can, starts counting copies anew: the same count there is
    // not the same copy
    copy_and_open(&mut d, source, target);
    let copies = d.app().session.state.clipboard_copies;
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "skipUntilCopy", "value": true}));
    d.exec("file.openDemoProject", json!({"force": true}));
    d.exec("timeline.select", json!({"clips": [source]}));
    for _ in 0..copies {
        d.exec("edit.copy", json!({}));
    }
    d.exec("timeline.select", json!({"clips": [target]}));
    assert_eq!(d.app().session.state.clipboard_copies, copies);
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(d.app().session.state.attribute_choice, None, "copied in another project");
}

fn new_offline_file(d: &mut Driver, _: &Forms, menu: &str, key: &str) {
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "fileName", "value": "Missing.mov"}, {"field": "name", "value": ""}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert!(d.app().session.project.items.values().any(|item| item.name == "Missing.mov"));
}

fn make_subclip(d: &mut Driver, f: &Forms, menu: &str, key: &str) {
    let (ocean, rate) = (f.ocean, f.rate);
    d.exec("source.open", json!({"item": ocean}));
    d.exec("project.setMarks", json!({"item": ocean, "in": rate.tick_of(24).0}));
    d.menu(menu);
    assert!(d.dialog_open(key));
    assert_eq!(d.dialog_fields("makeSubclip")["startFrame"], 24);
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "name", "value": "Waves"}, {"field": "endFrame", "value": 48}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    let sub = d.app().session.project.items.values().find(|i| i.name == "Waves").cloned().expect("subclip made");
    let ItemKind::Subclip { range, .. } = sub.kind else { panic!("expected subclip") };
    assert_eq!(range.duration, rate.tick_of(24));
}

fn modify_timecode(d: &mut Driver, f: &Forms, menu: &str, key: &str) {
    let ocean = f.ocean;
    d.exec("project.select", json!({"items": [ocean]}));
    d.exec("clip.modifyTimecode", json!({"timecode": "01:00:00:00"}));
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "reset", "value": true}, {"field": "timecode", "value": "invalid"}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert!(d.app().session.project.item(filmcraft_engine::project::ItemId(ocean)).unwrap().as_media().unwrap().info.start_timecode.is_none());
}

fn frame_hold(d: &mut Driver, f: &Forms, menu: &str, key: &str) {
    let rate = f.rate;
    let clip = d.v1(1);
    d.exec("timeline.select", json!({"clips": [clip.id.0]}));
    d.exec("playhead.set", json!({"time": (clip.start + rate.tick_of(5)).0}));
    d.menu(menu);
    assert!(d.dialog_open(key));
    // a timecode typed under Source Timecode is left out once the hold is on the playhead
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "enabled", "value": true}, {"field": "holdOn", "value": "sourceTimecode"}]}));
    d.frames(2);
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "timecode", "value": "invalid"}));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "holdOn", "value": "playhead"}, {"field": "holdFilters", "value": true}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    let held = d.v1(1);
    assert_eq!(held.frame_hold, Some(clip.source_in + rate.tick_of(5)));
    assert!(held.hold_filters);
}

fn speed_duration(d: &mut Driver, f: &Forms, menu: &str, key: &str) {
    let source = &f.source;
    d.exec("timeline.select", json!({"clips": [source.id.0]}));
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", source.id.0), "button": "right"}));
    d.frames(3);
    d.click(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
    // the frames after Cancel draw the timeline without the dialog over it, as a click on
    // the dialog's Cancel button settles
    d.frames(3);
    assert!(!d.dialog_open(key));
    assert_eq!(d.v1(0).speed, source.speed);
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", source.id.0), "button": "right"}));
    d.frames(3);
    d.click(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "speed", "value": 200.0}, {"field": "interpolation", "value": "frameBlending"}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(d.v1(0).speed, 2.0);
    assert_eq!(d.v1(0).time_interpolation, filmcraft_project::TimeInterpolation::FrameBlending);
}

fn transcribe(d: &mut Driver, _: &Forms, menu: &str, key: &str) {
    // Auto is omitted by the form, leaving the engine to use the user's language preference.
    struct RecordingTranscriber(Arc<std::sync::Mutex<Vec<Option<String>>>>);
    impl craft_asr::transcribe::Transcriber for RecordingTranscriber {
        fn id(&self) -> String {
            "test".into()
        }
        fn transcribe(
            &self,
            _: &[f32],
            options: &craft_asr::transcribe::Options,
            _: craft_asr::transcribe::ProgressFn<'_>,
        ) -> Result<craft_asr::transcribe::Transcript, craft_asr::transcribe::SpeechError> {
            self.0.lock().unwrap().push(options.language.clone());
            Ok(craft_asr::transcribe::Transcript::default())
        }
    }
    let languages = Arc::new(std::sync::Mutex::new(Vec::new()));
    d.app().session.transcriber = Some(Arc::new(RecordingTranscriber(languages.clone())));
    d.app().session.prefs.media_analysis.language_auto_detect = false;
    d.app().session.prefs.media_analysis.default_language = "fr".into();
    let before_transcripts = d.app().session.project.transcripts.len();
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "language", "value": "auto"}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    // the app transcribes in the background (#2517): its result is stored when the job finishes
    for _ in 0..400 {
        d.frames(1);
        if filmcraft_engine::transcript::running_job(&d.app().session).is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    d.frames(1);
    assert!(d.app().session.project.transcripts.len() > before_transcripts);
    let observed = languages.lock().unwrap();
    assert!(!observed.is_empty() && observed.iter().all(|language| language.as_deref() == Some("fr")));
    drop(observed);
}

fn scene_detect(d: &mut Driver, f: &Forms, menu: &str, key: &str) {
    let target = &f.target;
    let before_jobs = d.app().session.jobs.len();
    d.exec("timeline.select", json!({"clips": [target.id.0]}));
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "applyCuts", "value": false}, {"field": "generateMarkers", "value": true}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert!(d.app().session.jobs.len() > before_jobs, "Scene Edit starts a job");
}

fn flash_cue(d: &mut Driver, _: &Forms, menu: &str, key: &str) {
    let markers = d.app().session.active_sequence().unwrap().markers.len();
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "name", "value": ""}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    let sequence = d.app().session.active_sequence().unwrap();
    assert_eq!(sequence.markers.len(), markers + 1);
    assert!(!sequence.markers.last().unwrap().name.is_empty(), "blank names use the engine default");
}

fn normalize_mix(d: &mut Driver, _: &Forms, menu: &str, key: &str) {
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "db", "value": -6.0}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    // measured again, the mix already peaks at the −6 dB asked for (the fader is not the peak)
    let again = d.exec("sequence.normalizeMixTrack", json!({"db": -6.0}));
    let peak = again["peakBeforeDb"].as_f64().unwrap();
    assert!((peak + 6.0).abs() < 0.1, "the mix peaks at −6 dB: {again}");
}

fn simplify(d: &mut Driver, _: &Forms, menu: &str, key: &str) {
    let count = d.app().session.project.items.len();
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "closeGaps", "value": true}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(d.app().session.project.items.len(), count + 1);
}

fn automate(d: &mut Driver, _: &Forms, menu: &str, key: &str) {
    d.exec("file.newSequence", json!({"name": "Auto"}));
    let ids: Vec<u64> = ["Ocean_Sunset.mp4", "Misty_Forest.mp4"].iter().map(|name| d.item_named(name)).collect();
    d.exec("project.select", json!({"items": ids}));
    d.menu(menu);
    assert!(d.dialog_open(key));
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "method", "value": "overwrite"}, {"field": "ordering", "value": "selection"}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    assert_eq!(d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().map(|i| i.item.0).collect::<Vec<_>>(), ids);
}

#[test]
fn audio_channel_format_and_count_rebuild_the_matrix() {
    let mut d = Driver::demo();
    let item = d.item_named("Ocean_Sunset.mp4");
    d.exec("project.select", json!({"items": [item]}));
    d.menu("clip.audioChannels");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "format", "value": "mono"}));
    assert_eq!(d.dialog_fields("audioChannels")["clips"], json!([[0], [1]]));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "count", "value": 1}));
    assert_eq!(d.dialog_fields("audioChannels")["clips"], json!([[0]]));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "count", "value": 2}));
    assert_eq!(d.dialog_fields("audioChannels")["clips"], json!([[0], [1]]));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    let map = d.app().session.project.item(filmcraft_engine::project::ItemId(item)).unwrap().as_media().unwrap().interpret.audio_channels.clone().unwrap();
    assert_eq!(map.clips, vec![vec![0], vec![1]]);
}

/// #3789: the dialog says that ticked attributes are removed; an effect on the selected clip is
/// offered ticked, unticking it keeps it, and OK with the defaults removes it.
#[test]
fn remove_attributes_dialog_removes_the_clips_effect() {
    let mut d = Driver::demo();
    let a = d.v1(0);
    d.exec("effects.apply", json!({"clips": [a.id.0], "effect": "focus_blur"}));
    d.exec("timeline.select", json!({"clips": [a.id.0]}));
    // unticked: the effect stays
    d.menu("edit.removeAttributes");
    d.click("removeAttributes.effect.focus_blur");
    d.click("removeAttributes.ok");
    assert!(d.v1(0).effect("focus_blur").is_some(), "an unticked effect is kept");
    // the defaults: removed
    assert_eq!(d.menu("edit.removeAttributes")["dialog"], "removeAttributes");
    let hint = d.ok("ui.elements", json!({"prefix": "removeAttributes.hint"}));
    assert!(!hint.as_array().unwrap().is_empty());
    assert!(d.has("removeAttributes.effect.focus_blur"));
    let fields = d.dialog_fields("removeAttributes");
    assert_eq!(fields["effect.focus_blur"], true, "the effect is offered ticked: {fields}");
    d.click("removeAttributes.ok");
    assert!(d.v1(0).effect("focus_blur").is_none(), "the effect is removed");
}

/// The effects Essential Sound adds are not offered: Remove Attributes keeps them, so a ticked box
/// for one would promise a removal that does not happen. The same effect added by hand is offered.
#[test]
fn remove_attributes_dialog_leaves_out_essential_sound_effects() {
    let mut d = Driver::demo();
    let a1 = |d: &mut Driver| d.app().session.active_sequence().unwrap().audio_tracks[0].items[0].clone();
    let clip = a1(&mut d).id;
    d.exec("essentialSound.setType", json!({"clips": [clip.0], "type": "dialogue"}));
    d.exec("essentialSound.set", json!({"clips": [clip.0], "values": {"repair.noise.on": true, "clarity.eq.on": true}}));
    let essential: Vec<String> = a1(&mut d).effects.iter().filter(|e| e.essential).map(|e| e.effect.clone()).collect();
    assert!(!essential.is_empty(), "Dialogue adds its effects");
    d.exec("timeline.select", json!({"clips": [clip.0]}));
    d.menu("edit.removeAttributes");
    let offered = d.dialog_fields("removeAttributes");
    for id in &essential {
        assert!(offered.get(format!("effect.{id}")).is_none(), "{id}");
        assert!(!d.has(&format!("removeAttributes.effect.{id}")), "{id}");
    }
    d.click("removeAttributes.ok");
    assert_eq!(a1(&mut d).effects.iter().filter(|e| e.essential).count(), essential.len(), "OK keeps them");
    // the same effect added from the Effects panel is offered and removed
    let manual = essential[0].clone();
    d.exec("effects.apply", json!({"clips": [clip.0], "effect": manual}));
    d.exec("timeline.select", json!({"clips": [clip.0]}));
    d.menu("edit.removeAttributes");
    assert_eq!(d.dialog_fields("removeAttributes")[format!("effect.{manual}")], true);
    d.click("removeAttributes.ok");
    let left = a1(&mut d);
    assert_eq!(left.effects.iter().filter(|e| e.effect == manual).count(), 1, "the Essential Sound one stays");
    assert!(left.effects.iter().filter(|e| e.effect == manual).all(|e| e.essential));
}

#[test]
fn make_subclip_uses_the_focused_timeline_cut_over_the_loaded_source() {
    let mut d = Driver::demo();
    let original = d.v1(0);
    let other = d.app().session.project.items.values().find(|item| item.id != original.item && item.as_media().is_some()).unwrap().id;
    d.exec("source.open", json!({"item": other.0}));
    let split = original.start + d.app().session.sequence_rate().tick_of(5);
    d.exec("timeline.razor", json!({"clip": original.id.0, "time": split.0}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    for (index, name) in ["First split", "Second split"].into_iter().enumerate() {
        let clip = d.v1(index);
        d.exec("timeline.select", json!({"clips": [clip.id.0]}));
        d.menu("clip.makeSubclip");
        d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "name", "value": name}]}));
        d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
        d.frames(3);
        let id = filmcraft_engine::project::ItemId(d.item_named(name));
        let item = d.app().session.project.item(id).unwrap();
        let ItemKind::Subclip { parent, range, .. } = &item.kind else { panic!("expected a subclip") };
        assert_eq!((*parent, range.start, range.end()), (original.item, clip.source_in, clip.source_out()));
    }
    // a selected clip that cannot be subclipped leaves Make Subclip on the Source monitor's clip
    let first = d.v1(0).id.0;
    d.exec("timeline.select", json!({"clips": [first]}));
    d.exec("clip.nest", json!({"name": "Nest"}));
    let nest = d.v1(0).id.0;
    d.exec("timeline.select", json!({"clips": [nest]}));
    d.menu("clip.makeSubclip");
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "name", "value": "From the source"}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    let id = filmcraft_engine::project::ItemId(d.item_named("From the source"));
    let item = d.app().session.project.item(id).unwrap();
    let ItemKind::Subclip { parent, .. } = &item.kind else { panic!("expected a subclip") };
    assert_eq!(*parent, other);
}

/// The subclip is the range the dialog showed, even when the Timeline clip was trimmed while the
/// dialog was open (the control channel and the Timeline keep working with it up).
#[test]
fn make_subclip_confirms_the_bounds_the_dialog_shows_after_the_clip_was_trimmed() {
    let mut d = Driver::demo();
    let clip = d.v1(0);
    d.ok("ui.set", json!({"focused": "Timeline"}));
    d.exec("timeline.select", json!({"clips": [clip.id.0]}));
    d.menu("clip.makeSubclip");
    let shown = d.dialog_fields("makeSubclip");
    let rate = d.app().session.sequence_rate();
    assert_eq!((shown["startFrame"].as_i64(), shown["endFrame"].as_i64()), (Some(rate.frame_at(clip.source_in)), Some(rate.frame_at(clip.source_out()))));
    d.exec("timeline.trim", json!({"clip": clip.id.0, "edge": "out", "deltaFrames": -3}));
    assert!(d.v1(0).source_out() < clip.source_out(), "the clip is shorter than the dialog shows");
    d.ok("ui.dialog.set", json!({"dialog": "top", "fields": [{"field": "name", "value": "As shown"}]}));
    d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
    d.frames(3);
    let id = filmcraft_engine::project::ItemId(d.item_named("As shown"));
    let item = d.app().session.project.item(id).unwrap();
    let ItemKind::Subclip { range, .. } = &item.kind else { panic!("expected a subclip") };
    assert_eq!((range.start, range.end()), (clip.source_in, clip.source_out()));
}

#[test]
fn close_project_prompt_and_nested_menus() {
    let mut d = Driver::demo();
    // nested menu paths reach the menu list
    let menus = d.ok("ui.menu.list", json!({}));
    let item = menus.as_array().unwrap().iter().find(|m| m["id"] == "clip.timeInterpolation.frameBlending").unwrap().clone();
    assert_eq!(item["path"], json!(["Clip", "Video Options", "Time Interpolation"]));
    let labels: Vec<&str> = menus.as_array().unwrap().iter().filter(|m| m["path"] == json!(["Edit", "Label"])).filter_map(|m| m["label"].as_str()).collect();
    assert_eq!(labels.len(), 17);
    // label from the menu
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.menu("edit.label.yellow");
    assert_eq!(d.v1(0).label, Label::Yellow);
    // the project is dirty: Close Project asks
    assert!(d.app().session.is_dirty());
    assert_eq!(d.menu("file.closeProject")["dialog"], "closeProject");
    assert!(d.dialog_open("closeProject"));
    d.answer("cancel");
    assert!(!d.app().session.project.items.is_empty());
    d.menu("file.closeProject");
    d.answer("dontSave");
    assert!(d.app().session.project.items.is_empty(), "closed without saving");
    assert!(!d.dialog_open("closeProject"));
}

#[test]
fn subclip_in_the_source_monitor_and_project_menu() {
    let mut d = Driver::demo();
    let r24 = filmcraft_time::FrameRate::FPS_23_976;
    let ocean = d.item_named("Ocean_Sunset.mp4");
    d.exec("project.setMarks", json!({"item": ocean, "in": r24.tick_of(24).0, "out": r24.tick_of(71).0}));
    d.exec("project.select", json!({"items": [ocean]}));
    let sub = d.exec("clip.makeSubclip", json!({"name": "Waves Sub"}))["item"].as_u64().unwrap();
    d.exec("source.open", json!({"item": sub}));
    d.frames(4);
    assert_eq!(d.app().session.state.source_playhead, r24.tick_of(24), "opens at the subclip's In");
    // the scrub bar spans the subclip: its left end is the In, its right end the last frame
    let bars = d.ok("ui.elements", json!({"prefix": "source.scrubBar"}));
    let bar = bars[0]["rect"].clone();
    let (x, y, w, h) = (bar[0].as_f64().unwrap(), bar[1].as_f64().unwrap(), bar[2].as_f64().unwrap(), bar[3].as_f64().unwrap());
    // the dock's gutter beside the Source panel takes the presses over the panel's last points: the bar's right end
    // is the last point left of any gutter that crosses it
    let gutters = d.ok("ui.elements", json!({"prefix": "dock.gutter"}));
    let right = gutters
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| {
            let r: Vec<f64> = g["rect"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
            match r[..] {
                [left, top, _, height] if left > x && left < x + w && top < y + h && top + height > y => Some(left),
                _ => None,
            }
        })
        .fold(x + w, f64::min);
    d.ok("ui.click", json!({"x": right - 1.0, "y": y + h / 2.0}));
    d.frames(3);
    assert_eq!(d.app().session.state.source_playhead, r24.tick_of(71));
    d.ok("ui.click", json!({"x": x + 1.0, "y": y + h / 2.0}));
    d.frames(3);
    assert_eq!(d.app().session.state.source_playhead, r24.tick_of(24));
    // Project panel ▸ right-click ▸ Edit Subclip… opens the dialog; Convert to Master Clip converts
    d.ok("ui.panel.show", json!({"panel": "Project"}));
    d.exec("project.view.set", json!({"view": "list"}));
    d.exec("project.select", json!({"items": [sub]}));
    d.frames(4);
    // the subclip is made in its master clip's bin: expand it by the disclosure button in the bin's row
    let bin = d.app().session.project.root.parent_of(filmcraft_engine::project::ItemId(sub));
    if let Some(b) = bin.filter(|b| *b != d.app().session.project.root.id) {
        let key = format!("project.bin.{}", b.0);
        let at = crate::support::disclosure_click(&d.harness, &key).unwrap_or_else(|| panic!("{key} shows a disclosure"));
        d.ok("ui.click", at);
        d.frames(3);
    }
    let row = format!("project.item.{sub}");
    if d.has(&row) {
        // next's dock gives the Project panel a shorter body than the old dock did: the row sits
        // at the bottom of the list, under its horizontal scroll bar, so scroll it into view
        let panel = d.ok("ui.elements", json!({"prefix": "panel.Project"}));
        let p: Vec<f64> = panel
            .as_array()
            .and_then(|a| a.iter().find(|e| e["id"] == "panel.Project"))
            .map_or_else(Vec::new, |e| e["rect"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect());
        assert_eq!(p.len(), 4, "the Project panel: {panel}");
        let mut last = None;
        for _ in 0..20 {
            let item = d.ok("ui.elements", json!({"prefix": row.clone()}));
            let y = item.as_array().and_then(|a| a.iter().find(|e| e["id"] == row.as_str())).and_then(|e| e["rect"][1].as_f64());
            if y.is_none_or(|y| y <= p[1] + p[3] * 0.6) || last == y {
                break;
            }
            last = y;
            d.ok("ui.scroll", json!({"x": p[0] + p[2] / 2.0, "y": p[1] + p[3] / 2.0, "dy": -40.0}));
            d.frames(2);
        }
        d.ok("ui.click", json!({"id": row, "button": "right"}));
        d.frames(3);
        assert!(d.has("project.itemMenu.editSubclip") && d.has("project.itemMenu.convertToMaster"));
        d.click("project.itemMenu.editSubclip");
        let dialogs = d.ok("ui.inspect", json!({}));
        assert!(dialogs["dialogs"].as_array().unwrap().iter().any(|dialog| dialog["key"] == "editSubclip"));
        d.ok("ui.dialog.cancel", json!({"dialog": "top"}));
        // the frames after Cancel draw the panel without the dialog over it, as a click on Cancel settles
        d.frames(3);
        d.ok("ui.click", json!({"id": row, "button": "right"}));
        d.frames(3);
        d.click("project.itemMenu.convertToMaster");
        assert!(d.app().session.project.item(filmcraft_engine::project::ItemId(sub)).unwrap().as_media().is_some(), "converted");
    } else {
        panic!("subclip row not shown: {:?}", d.ok("ui.elements", json!({"prefix": "project.item."})));
    }
}

#[test]
fn speed_duration_reopens_with_the_clips_reverse_state() {
    let mut d = Driver::demo();
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.exec("clip.speedDuration", json!({"speed": 200, "reverse": true}));
    assert!(d.v1(0).reverse);

    d.menu("clip.speedDuration");
    let fields = d.dialog_fields("speedDuration");
    assert_eq!(fields["reverse"], true, "uses the stored direction, not the positive speed magnitude");
    assert_eq!(fields["speed"], 200.0);
    d.click("speedDuration.cancel");
    assert!(d.v1(0).reverse, "Cancel retains reverse playback");

    d.menu("clip.speedDuration");
    d.click("speedDuration.ok");
    assert!(d.v1(0).reverse, "accepting unchanged settings retains reverse playback");
    assert_eq!(d.v1(0).speed, 2.0);
    d.menu("clip.speedDuration");
    d.click("speedDuration.reverse");
    d.click("speedDuration.ok");
    assert!(!d.v1(0).reverse, "the checkbox can explicitly restore forward playback");
}

/// #786: the clip's right-click Label menu lists the labels by the user's names (with their
/// colours, as Edit ▸ Label does) and each choice labels the clip.
#[test]
fn the_clip_menu_label_choices_use_the_user_names() {
    let mut d = Driver::demo();
    let key = filmcraft_engine::settings::label_id(Label::Iris);
    d.app().session.prefs.labels.colors.get_mut(&key).unwrap().name = "Interviews".into();
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", c.id.0), "button": "right"}));
    d.frames(3);
    d.click("timeline.clipMenu.edit.label");
    let choice = d.ok("ui.elements", json!({"prefix": "timeline.clipMenu.label.Iris"}));
    assert_eq!(choice[0]["label"], json!("Interviews"), "{choice}");
    d.click("timeline.clipMenu.label.Iris");
    assert_eq!(d.v1(0).label, Label::Iris);
}

/// #5569: in a translated interface, a label name the user set is shown as typed even when it is
/// a word the catalog translates, while a built-in name, or a built-in preset's, is still translated.
#[test]
fn the_clip_menu_shows_user_label_names_untranslated() {
    use filmcraft_ui_egui::i18n::{I18N, code_lang};
    let mut d = Driver::demo();
    let german = code_lang("de").unwrap_or_else(|| panic!("de is offered"));
    let (music, blue) = (I18N.t(german, "Music").to_owned(), I18N.t(german, "Blue").to_owned());
    assert!(music != "Music" && blue != "Blue", "the test needs names the German catalog translates");
    d.exec("prefs.set", json!({"key": "general.interfaceLanguage", "value": "de"}));
    let key = filmcraft_engine::settings::label_id(Label::Iris);
    d.app().session.prefs.labels.colors.get_mut(&key).unwrap().name = "Music".into();
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.ok("ui.click", json!({"id": format!("timeline.clip.{}", c.id.0), "button": "right"}));
    d.frames(3);
    d.click("timeline.clipMenu.edit.label");
    let renamed = d.ok("ui.elements", json!({"prefix": "timeline.clipMenu.label.Iris"}));
    assert_eq!(renamed[0]["label"], json!("Music"), "the user's name, as typed: {renamed}");
    let built_in = d.ok("ui.elements", json!({"prefix": "timeline.clipMenu.label.Blue"}));
    assert_eq!(built_in[0]["label"], json!(blue), "a built-in name is translated: {built_in}");
    // "Music" typed on Blue under the default preset is the user's name, though the "Roles" preset
    // gives Blue that name
    let blue_key = filmcraft_engine::settings::label_id(Label::Blue);
    d.app().session.prefs.labels.colors.get_mut(&blue_key).unwrap().name = "Music".into();
    d.frames(3);
    let typed = d.ok("ui.elements", json!({"prefix": "timeline.clipMenu.label.Blue"}));
    assert_eq!(typed[0]["label"], json!("Music"), "typed under another preset, as typed: {typed}");
    // with the "Roles" preset selected, its name for Blue is one FilmCraft ships, so it is translated
    let roles = filmcraft_engine::settings::LabelPreset::builtins().into_iter().find(|p| p.name == "Roles").expect("the Roles preset ships");
    roles.apply(&mut d.app().session.prefs.labels);
    d.frames(3);
    let preset = d.ok("ui.elements", json!({"prefix": "timeline.clipMenu.label.Blue"}));
    assert_eq!(preset[0]["label"], json!(music), "a preset's name is translated: {preset}");
}

#[test]
fn quitting_with_unsaved_changes_asks_to_save() {
    let mut d = Driver::demo();
    d.edit();
    // the close is cancelled and the prompt asks instead
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "the window must stay open");
    d.frames(2);
    assert!(d.dialog_open("quit"));
    assert!(!d.export_warning());
    // Cancel keeps the app and the changes
    d.answer("cancel");
    assert!(!d.dialog_open("quit"));
    assert!(d.app().session.is_dirty() && !d.app().quit_confirmed);
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "asks again");
    d.frames(2);
    // Don't Save discards the changes (and their recovery snapshot) and closes the window
    d.confirm_quit("Don't Save");
}

#[test]
fn quitting_during_export_with_unsaved_changes_warns_in_the_save_prompt() {
    let mut d = Driver::demo();
    d.edit();
    d.request_close();
    d.frames(2);
    assert!(!d.export_warning());
    let job = d.start_export();
    d.frames(3);
    assert!(d.export_warning());
    d.answer("cancel");
    assert!(d.app().session.is_dirty() && !d.app().quit_confirmed);
    assert!(!job.progress.cancel.load(Ordering::Relaxed));
    d.request_close();
    d.frames(2);
    assert!(d.export_warning());
    d.confirm_quit("Don't Save");
}

#[test]
fn an_edit_during_quit_confirmation_requires_a_save_decision() {
    let mut d = Driver::demo();
    let job = d.start_export();
    d.request_close();
    d.frames(2);
    assert!(d.has("quit.confirm"));
    d.exec("file.newBin", json!({"name": "Unsaved"}));
    d.frames(3);
    assert!(d.export_warning() && !d.has("quit.confirm"));
    assert!(d.harness.query_by_role_and_label(Role::Button, "Save").is_some());
    d.answer("cancel");
    assert!(d.app().session.is_dirty() && !d.app().quit_confirmed);
    assert!(!job.progress.cancel.load(Ordering::Relaxed));
}

#[test]
fn quit_during_export_of_a_saved_project_requires_confirmation() {
    let mut d = Driver::demo();
    assert!(!d.app().session.is_dirty());
    let job = d.start_export();
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose));
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "another close request cannot bypass confirmation");
    d.frames(2);
    assert!(d.export_warning());
    assert_eq!(d.dialog_fields("quit")["choice"], "cancel", "the default keeps the export running");
    assert!(d.has("quit.confirm") && d.has("quit.cancel"));
    assert!(d.harness.query_by_role_and_label(Role::Button, "Save").is_none());
    assert!(d.harness.query_by_role_and_label(Role::Button, "Don't Save").is_none());
    d.click("quit.cancel");
    assert!(!d.dialog_open("quit") && !d.app().quit_confirmed);
    assert!(!job.progress.cancel.load(Ordering::Relaxed));

    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose), "the export is still running");
    d.frames(2);
    d.confirm_quit("Quit FilmCraft");
}

#[test]
fn quit_with_no_running_export_and_no_unsaved_changes_goes_through() {
    let mut d = Driver::demo();
    d.request_close();
    d.assert_close_accepted();
    let job = d.start_export();
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose));
    job.progress.finished.store(true, Ordering::Relaxed);
    *job.result.lock().unwrap() = Some(Ok(filmcraft_export::Report { path: "demo.mp4".into(), ..Default::default() }));
    d.frames(3);
    assert!(!d.dialog_open("quit") && !d.app().quit_confirmed, "the finished export leaves the project open");
    d.request_close();
    d.assert_close_accepted();
}

#[test]
fn quit_warns_when_the_export_queue_is_encoding() {
    let mut d = Driver::demo();
    d.exec("export.queue.add", json!({"path": "queue.wav", "preset": "Waveform Audio 48 kHz 16-bit"}));
    d.request_close();
    d.assert_close_accepted();
    let job = Job::new(1, "Queue: Demo → queue.wav".into(), JobKind::Queue);
    let session = &mut d.app().session;
    session.export_queue.items[0].status = filmcraft_engine::export_tools::QueueStatus::Encoding;
    session.export_queue.items[0].job = Some(job.id);
    session.jobs.push(job);
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose));
    d.frames(2);
    assert!(d.export_warning());
    d.confirm_quit("Quit FilmCraft");
}

/// #1943: the native Quit command takes the same guarded window-close path.
#[test]
fn native_menu_quit_with_unsaved_changes_asks_to_save() {
    use craft::keymap::Mods;
    use craft::menu::{Backend, CommandRef, Dispatch, Event, MenuBar, NativeMenu};
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct Fake {
        dispatch: Rc<RefCell<Option<Dispatch>>>,
        events: Rc<RefCell<Vec<Event>>>,
    }
    impl Backend for Fake {
        fn sync(&mut self, _: &MenuBar) {}
        fn drain(&mut self) -> Vec<Event> {
            std::mem::take(&mut *self.events.borrow_mut())
        }
        fn attach(&mut self, dispatch: Dispatch) {
            *self.dispatch.borrow_mut() = Some(dispatch);
        }
    }
    let mut d = Driver::demo();
    d.edit();
    let fake = Fake::default();
    let dispatch = fake.dispatch.clone();
    let events = fake.events.clone();
    d.app().native_menu = Some(NativeMenu::new(Box::new(fake)));
    d.frames(2);
    let event = dispatch.borrow().as_ref().unwrap().chosen(&CommandRef::new("app.quit"), None, false, false, Mods::default(), None);
    events.borrow_mut().push(event);
    d.frames(1);
    assert!(d.sent(&egui::ViewportCommand::Close));
    assert!(!d.app().quit_confirmed);
    d.request_close();
    assert!(d.sent(&egui::ViewportCommand::CancelClose));
    assert!(d.dialog_open("quit"));
    d.answer("cancel");
    assert!(d.app().session.is_dirty() && !d.app().quit_confirmed);
    d.request_close();
    d.answer("dontSave");
    assert!(d.app().quit_confirmed);
}

#[test]
fn quit_save_on_a_new_project_uses_the_save_dialog_and_scripted_quit_does_not_ask() {
    let path = std::env::temp_dir().join(format!("fc-quit-save-{}.fcproj", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let files = Arc::new(ScriptedFiles::answering([Picked::Cancelled, Picked::Saved { path: path.clone(), file_type: None }]));
    let mut d = Driver::with_files(files);
    d.app().session.path = None;
    d.edit();
    let job = d.start_export();
    d.request_close();
    d.frames(2);
    assert!(d.dialog_open("quit"));
    // the Save dialog is cancelled: back to the prompt, nothing quits
    d.answer("save");
    assert!(d.dialog_open("quit") && !d.app().quit_confirmed);
    assert!(d.export_warning() && !job.progress.cancel.load(Ordering::Relaxed), "cancelling Save As keeps the export running");
    // saved: the project is written and the window closes
    d.confirm_quit("Save");
    assert!(path.exists(), "saved to the chosen file");
    let _ = std::fs::remove_file(&path);
    // the control channel's app.quit quits without the prompt
    let mut d = Driver::demo();
    d.edit();
    d.ok("app.quit", json!({}));
    assert!(d.app().quit_confirmed);
}

#[test]
fn clip_context_menu_adds_a_marker_at_the_playhead_with_one_undo() {
    for audio in [false, true] {
        let mut d = Driver::demo();
        d.exec("markers.clearAll", json!({}));
        d.exec("playhead.set", json!({"frame": 35}));
        let seq = d.app().session.active_sequence().unwrap();
        let clip = if audio { seq.audio_tracks[0].items[0].id } else { seq.video_tracks[0].items[0].id };
        let playhead = d.app().session.playhead();
        let before = d.app().session.project.clone();
        let history = d.app().session.history.undo.len();
        d.ok("ui.click", json!({"id": format!("timeline.clip.{}", clip.0), "button": "right", "fy": 0.3}));
        d.frames(3);
        assert!(d.has("timeline.clipMenu.markers.add"), "Add Marker is available on video and audio clips");
        d.click("timeline.clipMenu.markers.add");
        let markers = &d.app().session.active_sequence().unwrap().markers;
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].start, playhead);
        assert_eq!(d.app().session.history.undo.len(), history + 1);
        let after = d.app().session.project.clone();
        d.exec("edit.undo", json!({}));
        assert_eq!(serde_json::to_value(&*d.app().session.project).unwrap(), serde_json::to_value(&*before).unwrap());
        d.exec("edit.redo", json!({}));
        assert_eq!(serde_json::to_value(&*d.app().session.project).unwrap(), serde_json::to_value(&*after).unwrap());
    }
}

/// #1885: Project panel ▸ right-click one of several selected clips ▸ Proxy ▸ Create Proxies…
/// makes proxies for all of them, as in Premiere; a clip right-clicked outside the selection gets
/// one for itself only.
#[test]
fn create_proxies_from_the_item_menu_takes_the_whole_selection() {
    for clicked_selected in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = ["a.mov", "b.mov", "c.mov"].iter().map(|name| dir.path().join(name)).collect();
        for path in &paths {
            super::media_ui::make_movie(path, filmcraft_media::DemoScene::OceanSunset, 160, 96, 4);
        }
        let mut d = Driver::demo();
        let items: Vec<u64> = d.exec("file.import", json!({"paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>() }))["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_u64().unwrap())
            .collect();
        d.ok("ui.panel.show", json!({"panel": "Project"}));
        d.exec("project.view.set", json!({"view": "list"}));
        d.exec("project.select", json!({"items": [items[0], items[1]]}));
        d.frames(4);
        let clicked = items[if clicked_selected { 1 } else { 2 }];
        d.ok("ui.click", json!({"id": format!("project.item.{clicked}"), "button": "right"}));
        d.frames(3);
        d.click("project.itemMenu.proxy");
        d.click("project.itemMenu.proxy.create");
        d.ok("ui.dialog.confirm", json!({"dialog": "top"}));
        let expected = if clicked_selected { &items[..2] } else { &items[2..] };
        let absent = if clicked_selected { &items[2..] } else { &items[..2] };
        // One job covers the targets together; it is listed as soon as OK is pressed, so no
        // waiting for the transcode. A job's label names how many clips it covers.
        let jobs: Vec<String> = d.app().session.jobs.iter().map(|job| job.label.clone()).collect();
        let targets = expected.len();
        let others = absent.len();
        assert_eq!(jobs.len(), 1, "one proxy job for the whole target: {jobs:?}");
        assert!(jobs[0].contains(&format!("({targets} clip")), "the job covers {targets} clip(s), not {others}: {jobs:?}");
        if clicked_selected {
            assert_eq!(d.app().session.state.project_selection.iter().map(|i| i.0).collect::<Vec<_>>(), vec![items[0], items[1]], "the selection stays");
        }
        // The job runs on its own thread: wait for its result, so it neither works on the fixture after the folder
        // goes nor runs into later tests, and so the items that got proxies can be checked.
        let job = d.app().session.jobs.last().cloned().expect("the proxy job");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while job.result.lock().unwrap_or_else(|e| e.into_inner()).is_none() && std::time::Instant::now() < deadline {
            d.frames(1);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(job.result.lock().unwrap_or_else(|e| e.into_inner()).is_some(), "the proxy job finished");
        d.frames(2);
        let proxied =
            |d: &mut Driver, id: u64| d.app().session.project.item(filmcraft_project::ItemId(id)).and_then(|i| i.as_media()).is_some_and(|m| m.proxy.is_some());
        for id in expected {
            assert!(proxied(&mut d, *id), "item {id} got its proxy");
        }
        for id in absent {
            assert!(!proxied(&mut d, *id), "item {id} got none");
        }
        drop(d);
    }
}

/// File ▸ Close All Projects with unsaved changes refused ("save it first, or pass force"); like
/// Close Project, it asks Save / Don't Save / Cancel, and closes right away when nothing is unsaved.
#[test]
fn close_all_projects_asks_to_save() {
    let mut d = Driver::demo();
    d.edit();
    assert_eq!(d.menu("file.closeAllProjects")["dialog"], "closeProject");
    assert!(d.dialog_open("closeProject"));
    d.answer("cancel");
    assert!(!d.app().session.project.items.is_empty() && d.app().session.is_dirty(), "Cancel keeps the project");
    d.menu("file.closeAllProjects");
    d.answer("dontSave");
    assert!(d.app().session.project.items.is_empty(), "closed without saving");
    assert!(!d.dialog_open("closeProject"));
    // nothing unsaved: no question
    d.exec("file.openDemoProject", json!({}));
    let path = std::env::temp_dir().join(format!("fc-close-all-{}.fcproj", std::process::id()));
    d.exec("file.saveAs", json!({"path": path.to_string_lossy()}));
    assert!(!d.app().session.is_dirty());
    d.menu("file.closeAllProjects");
    let _ = std::fs::remove_file(&path);
    assert!(!d.dialog_open("closeProject"));
    assert!(d.app().session.project.items.is_empty(), "closed at once");
}
/// Clip ▸ Rename… asked for nothing and failed with "need `name`": it opens a Rename dialog with
/// the selected clip's name (its linked partner is renamed with it), or the selected Project item's
/// when the Project panel has focus, and says what to select when nothing is.
#[test]
fn clip_rename_menu_opens_a_rename_dialog() {
    let mut d = Driver::demo();
    let (picture, sound) = {
        let q = d.app().session.active_sequence().unwrap();
        let v = q.video_tracks[0].items[0].clone();
        let a = q.audio_tracks.iter().flat_map(|t| &t.items).find(|a| a.link.is_some() && a.link == v.link).unwrap().clone();
        (v, a)
    };
    let name = |d: &mut Driver, c: filmcraft_engine::project::ClipId| d.app().session.active_sequence().unwrap().find_item(c).unwrap().1.name.clone();
    // nothing selected: an explanation, no dialog
    d.exec("edit.deselectAll", json!({}));
    d.ok("ui.set", json!({"focused": "Timeline"}));
    assert!(d.call("ui.menu.invoke", json!({"id": "clip.rename"}))["ok"] != json!(true));
    assert!(!d.dialog_open("rename"));
    // a linked clip: both halves, with the current name filled in
    d.exec("timeline.select", json!({"clips": [picture.id.0]}));
    let undo = d.app().session.history.undo.len();
    d.menu("clip.rename");
    assert!(d.has("rename.name") && d.has("rename.ok"));
    assert_eq!(d.dialog_fields("rename")["name"], json!(picture.name));
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "name", "value": "Opening shot"}));
    d.click("rename.ok");
    assert!(!d.dialog_open("rename"));
    assert_eq!(name(&mut d, picture.id), "Opening shot");
    assert_eq!(name(&mut d, sound.id), "Opening shot", "the linked sound is renamed with its picture");
    assert_eq!(d.app().session.history.undo.len(), undo + 1, "one undo step");
    // the Project panel: its selected item
    let item = d.app().session.project.items.values().find(|i| i.as_media().is_some()).map(|i| i.id).unwrap();
    d.exec("project.select", json!({"items": [item.0]}));
    d.ok("ui.set", json!({"focused": "Project"}));
    d.menu("clip.rename");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "name", "value": "Renamed media"}));
    d.click("rename.ok");
    assert_eq!(d.app().session.project.item(item).unwrap().name, "Renamed media");
}

/// #2191: Duration is editable, updates Speed, and applies through the undoable command.
#[test]
fn duration_text_edits_speed_and_rejects_invalid_input() {
    let mut d = Driver::demo();
    let original = d.v1(0);
    let rate = d.app().session.active_sequence().unwrap().settings.frame_rate;
    let target = rate.tick_of(rate.frame_at(original.duration) / 2);
    d.exec("timeline.select", json!({"clips": [original.id.0]}));
    d.menu("clip.speedDuration");
    assert!(d.has("speedDuration.duration"), "Duration must be an editable automation field");
    /// Replace the duration through keyboard input and settle the dialog's draft state.
    fn type_duration(d: &mut Driver, text: &str) {
        d.click("speedDuration.duration");
        d.ok("ui.key", json!({"key": "Cmd+A"}));
        d.ok("ui.type", json!({"text": text}));
        d.frames(3);
    }
    for invalid in ["abc", "00:00:00:00", "-100"] {
        type_duration(&mut d, invalid);
        let reply = d.call("ui.dialog.confirm", json!({"dialog": "top"}));
        assert_eq!(reply["ok"], false, "invalid duration must be refused: {reply}");
        assert!(d.dialog_open("speedDuration"), "invalid duration must not apply");
        assert_eq!(d.v1(0).duration, original.duration);
    }
    type_duration(&mut d, &filmcraft_time::format_timecode_frames(rate.frame_at(target), rate, false));
    let speed = d.dialog_fields("speedDuration")["speed"].as_f64().unwrap();
    assert!((speed - original.duration.0 as f64 * 100.0 / target.0 as f64).abs() < 1e-8);
    assert_eq!(d.v1(0).duration, original.duration, "typing only edits the draft");

    d.click("speedDuration.ok");
    assert!(!d.dialog_open("speedDuration"));
    assert!((d.v1(0).duration.0 - target.0).abs() <= 1);
    d.exec("edit.undo", json!({}));
    assert_eq!(d.v1(0).duration, original.duration);
    d.exec("edit.redo", json!({}));
    assert!((d.v1(0).duration.0 - target.0).abs() <= 1);

    d.menu("clip.speedDuration");
    type_duration(&mut d, "00:00:01:00");
    d.click("speedDuration.cancel");
    assert!((d.v1(0).duration.0 - target.0).abs() <= 1, "Cancel leaves the clip unchanged");
    d.menu("clip.speedDuration");
    d.ok("ui.dialog.set", json!({"dialog": "top", "field": "duration", "value": "00:00:01:00"}));
    d.frames(3);
    d.click("speedDuration.ok");
    assert!((d.v1(0).duration.0 - rate.tick_of(filmcraft_time::parse_timecode("00:00:01:00", rate, false, 0).unwrap()).0).abs() <= 1);
}

/// Speed edits retain the command's one-frame minimum without changing the requested speed.
#[test]
fn speed_edits_preserve_one_frame_minimum() {
    let mut d = Driver::demo();
    let original = d.v1(0);
    let rate = d.app().session.active_sequence().unwrap().settings.frame_rate;
    d.exec("timeline.trim", json!({"clip": original.id.0, "edge": "out", "deltaFrames": 1 - rate.frame_at(original.duration)}));
    assert_eq!(d.v1(0).duration, rate.tick_of(1));
    d.exec("timeline.select", json!({"clips": [original.id.0]}));
    for percent in [200.0, 100_000.0] {
        d.menu("clip.speedDuration");
        d.ok("ui.dialog.set", json!({"dialog": "top", "field": "speed", "value": percent}));
        d.frames(3);
        assert_eq!(d.dialog_fields("speedDuration")["duration"], json!("00:00:00:01"));
        d.click("speedDuration.ok");
        assert!(!d.dialog_open("speedDuration"), "a valid speed edit must apply");
        assert_eq!(d.v1(0).speed, percent / 100.0);
        assert_eq!(d.v1(0).duration, rate.tick_of(1));
        d.exec("edit.undo", json!({}));
        assert_eq!(d.v1(0).speed, 1.0);
    }
}

/// A file the OS dropped on the window, as the native integration hands it to egui.
#[derive(Debug)]
struct OsFile(std::path::PathBuf);

impl egui::DroppedFile for OsFile {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

impl Driver {
    /// Drop `paths` on the window: one frame carries them, as egui reports a drop once.
    /// Drops `paths` on the window as the OS does: the pointer hovers first (the window's drop veil waits for it,
    /// so a panel's own target under it could take the files), here over the Program picture, which takes no files.
    fn drop_files(&mut self, paths: &[&std::path::Path]) {
        let [x, y, w, h] = self.element("program.picture").expect("the Program picture");
        self.harness.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(x + w / 2.0, y + h / 2.0)));
        self.frames(1);
        for p in paths {
            self.harness.input_mut().dropped_files.push(std::sync::Arc::new(OsFile(p.to_path_buf())));
        }
        self.frames(1);
        self.harness.input_mut().dropped_files.clear();
        self.frames(3);
    }

    fn path(&mut self) -> Option<String> {
        self.app().session.path.clone()
    }
}

/// #3843: a project file dropped on the window opens, as File ▸ Open does, instead of being
/// imported (which did nothing). With unsaved changes Save / Don't Save / Cancel is asked first,
/// as it now is for File ▸ Open and Open Recent too.
#[test]
fn a_dropped_project_file_opens_and_asks_about_unsaved_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (a, b) = (dir.join("A.fcproj"), dir.join("B.FCPROJ"));
    let files = Arc::new(ScriptedFiles::new());
    let mut d = Driver::with_files(files.clone());
    d.exec("file.saveCopy", json!({"path": b.to_string_lossy()}));
    d.exec("file.saveAs", json!({"path": a.to_string_lossy()}));
    let a_path = d.path().expect("saved as A");
    let items = d.app().session.project.items.len();

    // Save on a never-saved project: Save As first, then the dropped project opens
    let saved = dir.join("saved-from-prompt.fcproj");
    let fresh_files = Arc::new(ScriptedFiles::new());
    fresh_files.answer_next(Picked::Saved { path: saved.clone(), file_type: None }).unwrap();
    let mut fresh = Driver::with_files(fresh_files);
    fresh.app().session.path = None;
    fresh.edit();
    fresh.drop_files(&[&b]);
    fresh.answer("save");
    assert!(saved.exists(), "saved to the chosen file");
    assert!(fresh.path().is_some_and(|p| p.ends_with("B.FCPROJ")), "opened {:?}", fresh.path());
    assert!(!fresh.app().session.is_dirty());

    // unsaved changes: the prompt, and Cancel keeps the project and its changes
    d.edit();
    d.drop_files(&[&b]);
    assert!(d.dialog_open("openProject"));
    d.answer("cancel");
    assert_eq!(d.path().as_deref(), Some(a_path.as_str()), "still the first project");
    assert!(d.app().session.is_dirty(), "its changes are kept");
    assert!(!d.dialog_open("openProject"));
    // Don't Save: the dropped project opens; nothing was imported into either project
    d.drop_files(&[&b]);
    d.answer("dontSave");
    assert!(d.path().is_some_and(|p| p.ends_with("B.FCPROJ")), "opened {:?}", d.path());
    assert!(!d.app().session.is_dirty());
    assert_eq!(d.app().session.project.items.len(), items, "the project file was not imported as media");

    // nothing unsaved: the dropped project opens at once; media dropped with it is not imported
    let media = dir.join("note.txt");
    std::fs::write(&media, "not a project").unwrap();
    d.drop_files(&[&media, &a]);
    assert!(!d.dialog_open("openProject"), "no prompt without unsaved changes");
    assert_eq!(d.path().as_deref(), Some(a_path.as_str()));
    assert_eq!(d.app().session.project.items.len(), items);

    // a project file that fails to open: Don't Save keeps the open project and its changes
    let broken = dir.join("broken.fcproj");
    std::fs::write(&broken, "not a project").unwrap();
    d.edit();
    d.drop_files(&[&broken]);
    d.answer("dontSave");
    assert_eq!(d.path().as_deref(), Some(a_path.as_str()), "still the open project");
    assert!(d.app().session.is_dirty(), "its changes are kept");
    assert!(d.app().ui.status.contains("broken.fcproj"), "the reason is shown: {}", d.app().ui.status);

    // Open Recent and File ▸ Open ask the same question
    assert_eq!(d.menu("file.openRecent.1")["dialog"], "openProject");
    d.answer("cancel");
    assert_eq!(d.path().as_deref(), Some(a_path.as_str()));
    files.answer_next(Picked::Paths(vec![b.clone()])).unwrap();
    d.menu("file.open");
    assert!(d.dialog_open("openProject"), "File ▸ Open asks too");
    d.answer("dontSave");
    assert!(d.path().is_some_and(|p| p.ends_with("B.FCPROJ")));
}

/// Delete pressed while a clip dialog is open does not clear the timeline clip under it.
#[test]
fn delete_key_under_a_clip_dialog_keeps_the_clip() {
    let mut d = Driver::demo();
    let c = d.v1(0);
    d.exec("timeline.select", json!({"clips": [c.id.0]}));
    d.ok("ui.panel.show", json!({"panel": "timeline"}));
    d.menu("clip.speedDuration");
    assert!(d.dialog_open("speedDuration"));
    let count = d.app().session.active_sequence().unwrap().video_tracks[0].items.len();
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(3);
    assert_eq!(d.app().session.active_sequence().unwrap().video_tracks[0].items.len(), count, "the dialog keeps Delete from the timeline");
    assert_eq!(d.v1(0).id, c.id);
    d.click("speedDuration.cancel");
    d.ok("ui.key", json!({"key": "Delete"}));
    d.frames(3);
    assert!(d.app().session.active_sequence().unwrap().video_tracks[0].items.iter().all(|i| i.id != c.id), "without the dialog Delete clears the clip");
}
