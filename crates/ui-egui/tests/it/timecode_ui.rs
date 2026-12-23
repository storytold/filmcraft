//! The Timeline's and monitors' current-time timecodes, driven headless through the control
//! channel: dragging scrubs the playhead (1 frame per point, never before the start), a click
//! turns the timecode into a field where Enter goes to the typed time and Escape cancels. The
//! Timecode panel's marked-span rows read the span the marks give everywhere else.

use crate::support::{Drive, bars_and_subclip, builder, demo_session, driver, launch, start};
use egui_kittest::kittest::Queryable as _;
use filmcraft_project::{ClipId, ItemId};
use filmcraft_time::{FrameRate, Tick, TimeDisplay, format_time, parse_timecode};
use filmcraft_ui_egui::FilmcraftApp;
use filmcraft_ui_egui::panels::panel_state::{TcMode, TcSource, TimecodeRow};
use filmcraft_ui_egui::panels::timecode::row_text;
use serde_json::json;

driver!(Driver);

impl Driver {
    /// The demo project with item 5 open in the Source Monitor.
    fn with_source() -> Self {
        let mut session = demo_session();
        session.execute("source.open", json!({"item": 5})).expect("source clip");
        let (harness, tx) = launch(session, builder());
        start(Driver { harness, tx })
    }
    /// Centre of an element, from `ui.elements`.
    fn centre(&mut self, id: &str) -> (f64, f64) {
        let v = self.ok("ui.elements", json!({"prefix": id}));
        let e = v.as_array().unwrap().iter().find(|e| e["id"] == id).unwrap_or_else(|| panic!("no element {id}")).clone();
        let r: Vec<f64> = e["rect"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    }
    fn drag_by(&mut self, id: &str, dx: f64) {
        let (x, y) = self.centre(id);
        self.ok("ui.drag", json!({"from": {"x": x, "y": y}, "to": {"x": x + dx, "y": y}}));
    }
    fn type_into(&mut self, id: &str, text: &str, key: &str) {
        self.ok("ui.click", json!({"id": id}));
        self.ok("ui.type", json!({"text": text}));
        self.ok("ui.key", json!({"key": key}));
    }
    fn frame(&self) -> i64 {
        let s = &self.harness.state().session;
        s.sequence_rate().frame_at(s.playhead())
    }
    fn source_rate(&self) -> FrameRate {
        filmcraft_engine::clip_ops::source_view(&self.harness.state().session, filmcraft_project::ItemId(5)).unwrap().rate
    }
    fn source_frame(&self) -> i64 {
        self.source_rate().frame_at(self.harness.state().session.state.source_playhead)
    }
    fn set_frame(&mut self, f: i64) {
        self.harness.state_mut().session.execute("playhead.set", json!({"frame": f})).unwrap();
        self.frames(2);
    }
    /// What the Timecode panel's `mode` row on `source` reads, in frames.
    fn panel_frames(&self, source: TcSource, mode: TcMode) -> i64 {
        let shown = row_text(self.harness.state(), &TimecodeRow { source, mode, display: Some(TimeDisplay::Frames) }).value;
        shown.parse().unwrap_or_else(|_| panic!("{shown:?} is not a frame count"))
    }
}

#[test]
fn the_source_in_out_and_remaining_rows_read_the_length_insert_places() {
    let mut d = Driver::with_source();
    d.exec("markers.markIn", json!({"target": "source", "frame": 10}));
    d.exec("markers.markOut", json!({"target": "source", "frame": 19}));
    d.exec("source.setPlayhead", json!({"frame": 10}));
    let in_out = d.panel_frames(TcSource::Source, TcMode::InOut);
    let remaining = d.panel_frames(TcSource::Source, TcMode::Remaining);
    let placed = d.exec("source.insert", json!({}));
    let s = &d.harness.state().session;
    let q = s.active_sequence().unwrap();
    // the rows count the clip's frames and the clip counts the sequence's: alike only at one rate
    assert_eq!(d.source_rate(), q.settings.frame_rate);
    let (_, clip) = q.find_item(ClipId(placed["clips"][0].as_u64().unwrap())).unwrap();
    let length = q.settings.frame_rate.frame_at(clip.duration);
    assert_eq!(in_out, length, "In/Out reads the length Insert places, Out frame included");
    assert_eq!(remaining, length, "from the In mark, Remaining reads the same length");
}

#[test]
fn the_program_in_out_row_reads_the_range_export_takes() {
    let mut d = Driver::with_source();
    d.exec("markers.markIn", json!({"target": "program", "frame": 10}));
    d.exec("markers.markOut", json!({"target": "program", "frame": 19}));
    let in_out = d.panel_frames(TcSource::Program, TcMode::InOut);
    let s = &d.harness.state().session;
    let range = filmcraft_export::export_range(&s.project, s.state.active_sequence.unwrap(), &Default::default()).unwrap();
    assert_eq!(in_out, s.sequence_rate().frame_at(range.duration), "In/Out reads the range Export takes, Out frame included");
}

#[test]
fn dragging_the_timeline_timecode_scrubs_and_stops_at_the_start() {
    let mut d = Driver::with_source();
    let before = d.harness.state().session.project.to_json();
    d.set_frame(30);
    d.drag_by("timeline.timecode", 20.0);
    assert_eq!(d.frame(), 50, "1 frame per point");
    d.drag_by("timeline.timecode", -12.0);
    assert_eq!(d.frame(), 38);
    d.drag_by("timeline.timecode", -300.0);
    assert_eq!(d.frame(), 0, "never before the start");
    assert_eq!(d.harness.state().session.project.to_json(), before, "scrubbing does not edit the project");
}

#[test]
fn typing_in_the_timeline_timecode_goes_to_that_time() {
    let mut d = Driver::with_source();
    d.set_frame(30);
    d.type_into("timeline.timecode", "1000", "Enter");
    let (rate, df) = {
        let s = &d.harness.state().session;
        (s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame)
    };
    assert_eq!(d.frame(), parse_timecode("1000", rate, df, 0).unwrap(), "the whole value was selected and replaced");
    d.type_into("timeline.timecode", "+15", "Enter");
    assert_eq!(d.frame(), parse_timecode("1000", rate, df, 0).unwrap() + 15, "relative to the current time");
}

#[test]
fn escape_cancels_and_a_bad_time_is_reported_without_moving() {
    let mut d = Driver::with_source();
    d.set_frame(30);
    let status = d.harness.state().ui.status.clone();
    d.type_into("timeline.timecode", "abc", "Enter");
    assert_eq!(d.frame(), 30);
    assert_ne!(d.harness.state().ui.status, status);
    // the field keeps the text that does not parse until Escape gives the time back and ends the
    // edit; then the readout scrubs again
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(2);
    assert_eq!(d.frame(), 30, "Escape commits nothing");
    d.drag_by("timeline.timecode", 10.0);
    assert_eq!(d.frame(), 40);
}

#[test]
fn the_program_and_source_timecodes_move_their_own_playheads() {
    let mut d = Driver::with_source();
    d.set_frame(30);
    d.drag_by("program.timecode", 20.0);
    assert_eq!(d.frame(), 50);
    let program = d.harness.state().session.playhead();
    let source = d.source_frame();
    d.drag_by("source.timecode", 20.0);
    assert_eq!(d.source_frame(), source + 20);
    assert_eq!(d.harness.state().session.playhead(), program, "the Source timecode leaves the sequence alone");
    d.type_into("source.timecode", "100", "Enter");
    assert_eq!(d.source_frame(), parse_timecode("100", d.source_rate(), false, 0).unwrap(), "1 s at the clip's own rate");
    assert_eq!(d.harness.state().session.playhead(), program);
}

#[test]
fn compact_floating_monitor_timecodes_keep_drag_typing_escape_and_caret_routing() {
    let mut d = Driver::with_source();
    d.harness.ctx.set_pixels_per_point(2.0);
    d.frames(4);
    for (panel, x) in [("Source", 70), ("Program", 360)] {
        d.ok("engine.execute", json!({"command": "window.floatPanel", "params": {"panel": panel, "rect": [x, 100, 250, 360]}}));
    }
    let project = d.harness.state().session.project.clone();
    d.set_frame(30);
    let source = d.source_frame();
    d.drag_by("program.timecode", 20.0);
    assert_eq!(d.frame(), 50);
    assert_eq!(d.source_frame(), source);
    let program = d.harness.state().session.playhead();
    let source = d.source_frame();
    d.drag_by("source.timecode", 20.0);
    assert_eq!(d.source_frame(), source + 20);
    assert_eq!(d.harness.state().session.playhead(), program);
    d.type_into("source.timecode", "100", "Enter");
    assert_eq!(d.source_frame(), parse_timecode("100", d.source_rate(), false, 0).unwrap());
    assert_eq!(d.harness.state().session.playhead(), program);
    let source = d.source_frame();
    d.type_into("program.timecode", "200", "Enter");
    let s = &d.harness.state().session;
    assert_eq!(d.frame(), parse_timecode("200", s.sequence_rate(), s.active_sequence().unwrap().settings.drop_frame, 0).unwrap());
    assert_eq!(d.source_frame(), source);
    assert!(std::sync::Arc::ptr_eq(&project, &s.project));
}

/// What the Timecode panel's row of `source` in `mode` reads, as timecode.
fn reads(app: &FilmcraftApp, source: TcSource, mode: TcMode) -> String {
    row_text(app, &TimecodeRow { source, mode, display: Some(TimeDisplay::Timecode) }).value
}

/// The bars of [`bars_and_subclip`] with a start timecode, so a row that leaves it out reads another time, in an app.
fn bars_with_timecode(restrict_trims: bool) -> (FilmcraftApp, ItemId, ItemId, FrameRate) {
    // to the movie's last frame: see `a_subclip_source_rows_read_as_its_movie_marked_at_its_range`
    let (mut session, bars, subclip) = bars_and_subclip((1920, 1080), (10, 100), restrict_trims);
    session.execute("clip.modifyTimecode", json!({"item": bars.0, "timecode": "01:00:00:00"})).unwrap();
    let rate = session.project.item_rate(bars);
    assert_ne!(rate, FrameRate::default(), "the movie carries a rate of its own");
    (FilmcraftApp::new(session, &egui::Context::default()), bars, subclip, rate)
}

/// A subclip has no rate, timecode or marks of its own. Its Source rows read what the movie's read at the same media
/// time, with the movie given the marks the subclip shows on the Source monitor: its range as In and Out when it doesn't
/// restrict trims. When it does, it shows no marks and its ruler is its range, so the movie's In goes where that ruler
/// starts and its Out stays unset. The subclip runs to the movie's end, so both spans run to the end of their rulers,
/// and the rows don't depend on how the panel counts an Out mark's own frame. Its Duration is its range at the movie's
/// rate.
#[test]
fn a_subclip_source_rows_read_as_its_movie_marked_at_its_range() {
    for restrict_trims in [true, false] {
        let (mut app, bars, subclip, rate) = bars_with_timecode(restrict_trims);
        let rows = |app: &FilmcraftApp| [TcMode::Current, TcMode::Media, TcMode::InOut, TcMode::Remaining].map(|mode| reads(app, TcSource::Source, mode));
        let open_at = |app: &mut FilmcraftApp, item: ItemId| {
            app.session.execute("source.open", json!({"item": item.0})).unwrap();
            // inside the range, off its ends
            app.session.execute("source.setPlayhead", json!({"time": rate.tick_of(37).0})).unwrap();
        };
        open_at(&mut app, subclip);
        let shown = rows(&app);
        let range = app.session.project.item(subclip).unwrap().duration();
        assert_eq!(reads(&app, TcSource::Source, TcMode::Duration), format_time(range, rate, false, TimeDisplay::Timecode, 48000));
        let view = filmcraft_engine::clip_ops::source_view(&app.session, subclip).unwrap();
        assert_eq!(Some(view.end), filmcraft_engine::clip_ops::source_view(&app.session, bars).map(|v| v.end), "the subclip ends where the movie does");
        let marks = json!({"item": bars.0, "in": view.mark_in.unwrap_or(view.start).0, "out": view.mark_out.map(|t| t.0)});
        app.session.execute("project.setMarks", marks).unwrap();
        open_at(&mut app, bars);
        assert_eq!(shown, rows(&app), "restrict trims: {restrict_trims}");
    }
}

/// The Program row of Media reads the media under the playhead: on a clip of a subclip, the timecode its movie's clip
/// reads at the same media time.
#[test]
fn the_program_media_row_reads_a_subclip_clip_as_its_movie() {
    let (mut app, bars, subclip, rate) = bars_with_timecode(true);
    // the same 20 media frames from frame 30, the movie's at sequence frame 0 and the subclip's at frame 50
    for (item, at) in [(bars, 0), (subclip, 50)] {
        let p =
            json!({"item": item.0, "track": "V1", "audio": false, "time": rate.tick_of(at).0, "sourceIn": rate.tick_of(30).0, "duration": rate.tick_of(20).0});
        app.session.execute("timeline.place", p).unwrap();
    }
    let at = |app: &mut FilmcraftApp, t: Tick| {
        app.session.execute("playhead.set", json!({"time": t.0})).unwrap();
        reads(app, TcSource::Program, TcMode::Media)
    };
    let movie = at(&mut app, rate.tick_of(7));
    assert_ne!(movie, "--:--:--:--", "the movie's clip is under the playhead");
    assert_eq!(at(&mut app, rate.tick_of(57)), movie);
}

/// The display format of the active sequence.
fn display(d: &Driver) -> TimeDisplay {
    d.harness.state().session.active_sequence().unwrap().settings.display
}

/// The time the element `id` reads, as a screen reader hears it.
fn shown(d: &Driver, id: &str) -> String {
    d.harness.query_by(|n| n.author_id() == Some(id)).and_then(|n| n.value()).unwrap_or_else(|| panic!("{id} has a value"))
}

// #5163: the display format is chosen on the time itself, without opening Sequence Settings.
#[test]
fn right_clicking_the_time_picks_the_display_format() {
    let mut d = Driver::with_source();
    d.set_frame(48);
    let times = ["timeline.timecode", "program.timecode"];
    let timecode = shown(&d, times[0]);
    for id in ["timeline.timecode", "program.timecode", "source.timecode"] {
        for (pick, format) in [("frames", TimeDisplay::Frames), ("timecode", TimeDisplay::Timecode)] {
            d.ok("ui.click", json!({"id": id, "button": "right"}));
            d.frames(2);
            d.ok("ui.click", json!({"id": format!("{id}.display.{pick}")}));
            d.frames(2);
            assert_eq!(display(&d), format, "{id}");
            let want = if format == TimeDisplay::Frames { "48" } else { timecode.as_str() };
            for time in times {
                assert_eq!(shown(&d, time), want, "{time} after the menu of {id}");
            }
        }
    }
    assert_eq!(d.frame(), 48, "the playhead stays");
    // picking the format it is in already is no edit
    let revision = d.harness.state().session.revision;
    d.ok("ui.click", json!({"id": "program.timecode", "button": "right"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "program.timecode.display.timecode"}));
    d.frames(2);
    assert_eq!(d.harness.state().session.revision, revision);
    // one undo step each, as in the dialog
    d.exec("edit.undo", json!({}));
    assert_eq!(display(&d), TimeDisplay::Frames);
}

// #5163: the Timeline alone counts in audio samples, a view option that leaves the sequence's
// display format, the monitors and the undo history alone.
#[test]
fn the_timeline_time_counts_in_audio_samples() {
    let mut d = Driver::with_source();
    d.set_frame(48);
    let program = shown(&d, "program.timecode");
    let revision = d.harness.state().session.revision;
    d.ok("ui.click", json!({"id": "program.timecode", "button": "right"}));
    d.frames(2);
    assert!(!d.has("program.timecode.display.samples"), "a monitor shows the sequence's format");
    d.ok("ui.key", json!({"key": "Escape"}));
    d.ok("ui.click", json!({"id": "timeline.timecode", "button": "right"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "timeline.timecode.display.samples"}));
    d.frames(2);
    let (rate, df, hz) = {
        let s = &d.harness.state().session;
        let q = &s.active_sequence().unwrap().settings;
        (q.frame_rate, q.drop_frame, i64::from(q.sample_rate))
    };
    let samples = |t: Tick| format_time(t, rate, df, TimeDisplay::AudioSamples, hz);
    assert_eq!(shown(&d, "timeline.timecode"), samples(rate.tick_of(48)), "the playhead in samples of the sequence's audio rate");
    assert_eq!(shown(&d, "program.timecode"), program, "the Program monitor keeps the sequence's format");
    assert_eq!(display(&d), TimeDisplay::Timecode, "not the sequence setting");
    assert_eq!(d.harness.state().session.revision, revision, "no undo step");
    // a typed sample position goes there, on the frame it falls in
    let between = Tick::from_seconds_f64(1.5) + Tick::from_units(7, hz);
    d.type_into("timeline.timecode", &samples(between), "Enter");
    assert_eq!(d.frame(), rate.frame_at(between));
    // a video format turns it off again
    d.ok("ui.click", json!({"id": "timeline.timecode", "button": "right"}));
    d.frames(2);
    d.ok("ui.click", json!({"id": "timeline.timecode.display.timecode"}));
    d.frames(2);
    assert_eq!(shown(&d, "timeline.timecode"), shown(&d, "program.timecode"));
}

// #3524: a time outside the Timeline and the Source and Program monitors is shown in the
// sequence's display format too.
#[test]
fn the_reference_monitor_time_follows_the_display_format() {
    let mut d = Driver::with_source();
    d.ok("ui.panel.show", json!({"panel": "ReferenceMonitor"}));
    d.set_frame(0);
    let timecode = shown(&d, "reference.timecode");
    assert_eq!(timecode, shown(&d, "timeline.timecode"), "parked at the start, where the playhead is");
    for format in ["feet35", "frames"] {
        d.exec("sequence.settings", json!({"videoDisplay": format}));
        d.frames(3);
        assert_eq!(shown(&d, "reference.timecode"), shown(&d, "timeline.timecode"), "{format}");
        assert_ne!(shown(&d, "reference.timecode"), timecode, "{format}");
    }
}

/// Closing the menu leaves the time untyped, so Space still plays; a field reached by the keyboard
/// keeps the focus its menu took.
#[test]
fn the_display_format_menu_leaves_the_keyboard_as_it_was() {
    let mut d = Driver::with_source();
    // Keep Space in control of playback even when a slow UI pass would reach the end.
    d.harness.state_mut().audio = Some(super::playback_clock_ui::stepped_audio(800));
    d.set_frame(48);
    for id in ["timeline.timecode", "program.timecode"] {
        for pick in [true, false] {
            d.ok("ui.click", json!({"id": id, "button": "right"}));
            d.frames(2);
            if pick {
                d.ok("ui.click", json!({"id": format!("{id}.display.frames")}));
            } else {
                d.ok("ui.key", json!({"key": "Escape"}));
            }
            d.frames(4);
            for playing in [true, false] {
                d.ok("ui.key", json!({"key": "Space"}));
                d.frames(2);
                assert_eq!(d.harness.state().playback.playing, playing, "{id}, picked: {pick}");
            }
        }
        d.ok("ui.focus", json!({"id": id}));
        d.frames(2);
        d.ok("ui.key", json!({"key": "F10", "modifiers": {"shift": true}}));
        d.frames(2);
        assert!(d.has(&format!("{id}.display.frames")), "Shift+F10 opens the menu of {id}");
        d.ok("ui.key", json!({"key": "Escape"}));
        d.frames(4);
        assert!(d.harness.ctx.egui_wants_keyboard_input(), "{id} keeps the focus");
        d.ok("ui.key", json!({"key": "Escape"}));
        d.frames(2);
    }
}

/// The Media rows count a drop-frame source's timecode drop-frame, as the Slip Monitor does (#6419): frame 2 of a
/// 29.97 source that starts at `00:00:59;28` is `00;01;00;02`, which reads `00:01:00:00` counted non-drop.
#[test]
fn the_media_rows_count_a_drop_frame_source_drop_frame() {
    let mut session = demo_session();
    session.execute("file.newSequence", json!({"fps": 29.97, "video": 1, "audio": 0})).unwrap();
    let r = session.execute("file.newOfflineFile", json!({"fps": 29.97, "timecode": "00:00:59;28", "seconds": 10, "video": true, "audio": false})).unwrap();
    let item = r["item"].as_u64().unwrap();
    let mut app = FilmcraftApp::new(session, &egui::Context::default());
    let rate = app.session.project.item_rate(ItemId(item));
    app.session.execute("source.open", json!({"item": item})).unwrap();
    app.session.execute("source.setPlayhead", json!({"time": rate.tick_of(2).0})).unwrap();
    assert_eq!(reads(&app, TcSource::Source, TcMode::Media), "00;01;00;02");
    let p = json!({"item": item, "track": "V1", "audio": false, "time": 0, "sourceIn": 0, "duration": rate.tick_of(30).0});
    app.session.execute("timeline.place", p).unwrap();
    app.session.execute("playhead.set", json!({"time": rate.tick_of(2).0})).unwrap();
    assert_eq!(reads(&app, TcSource::Program, TcMode::Media), "00;01;00;02");
}
