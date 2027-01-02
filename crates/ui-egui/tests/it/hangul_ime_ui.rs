//! Korean typing through the Windows input method, in the order winit reports it: each key press
//! the method takes arrives as a pre-edit only, a finished syllable as an emptied pre-edit and a
//! commit, and the key that finished it (Space, Enter) as a press of its own after the commit.

use crate::support::{Drive, Launch, builder, demo_session, driver, step};
use egui::{Event, ImeEvent, Key, Modifiers};
use filmcraft_ui_egui::state::Tool;
use serde_json::{Value, json};

driver! {
    Driver;
    /// Answers the frame's input-method reset, as egui-winit does before the next frame.
    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            step(&mut self.harness, |_| {});
            let ime = self.harness.output().platform_output.ime.as_ref();
            if let Some(request_id) = ime.and_then(|ime| ime.reset_request) {
                self.harness.input_mut().events.push(Event::ImeResetCompleted { request_id });
            }
        }
    }
}

fn preedit(text: &str) -> Event {
    Event::Ime(ImeEvent::Preedit { text: text.to_owned(), active_range_chars: None })
}

fn commit(text: &str) -> [Event; 2] {
    [preedit(""), Event::Ime(ImeEvent::Commit(text.to_owned()))]
}

fn key(key: Key, pressed: bool) -> Event {
    Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE }
}

impl Driver {
    fn new() -> Self {
        Self::open(demo_session(), builder().allow_missing_glyphs().with_step_dt(1.0 / 60.0))
    }

    /// One frame whose input is `events`, then one with none.
    fn send(&mut self, events: impl IntoIterator<Item = Event>) {
        self.harness.input_mut().events.extend(events);
        self.frames(2);
    }

    /// Types 한글, a frame per key press, and leaves 글 marked.
    fn compose_hangul(&mut self) {
        for marked in ["ㅎ", "하", "한"] {
            self.send([preedit(marked)]);
        }
        self.send(commit("한").into_iter().chain([preedit("ㄱ")]));
        for marked in ["그", "글"] {
            self.send([preedit(marked)]);
        }
    }

    /// Finishes the marked syllable `done` by starting the next one.
    fn compose_after(&mut self, done: &str, next: &str) {
        self.send(commit(done).into_iter().chain([preedit(next)]));
    }

    /// Clicks the middle of the element `id` with the pointer; `click` runs its access action instead, with no press.
    fn press_on(&mut self, id: &str) {
        let [x, y, w, h] = self.expect_rect(id);
        self.ok("ui.click", json!({"x": x + w / 2.0, "y": y + h / 2.0}));
        self.frames(4);
    }

    /// The caret rectangle the input method gets, while it is on.
    fn ime_caret(&self) -> Option<egui::Rect> {
        self.harness.output().platform_output.ime.as_ref().map(|ime| ime.cursor_rect)
    }

    fn type_tool_click(&mut self, x: f64, y: f64) {
        self.ok("ui.set", json!({"tool": "Type"}));
        self.frames(3);
        let pic = self.expect_rect("program.picture");
        self.ok("ui.click", json!({"x": pic[0] + pic[2] * x, "y": pic[1] + pic[3] * y}));
        self.frames(3);
    }

    /// A graphic with one text layer; returns its clip.
    fn new_title(&mut self, text: &str, x: u32) -> u64 {
        self.exec("graphics.newText", json!({"text": text, "position": [x, 400], "size": 100}))["clip"].as_u64().expect("clip")
    }

    fn edit(&mut self, clip: u64, layer: usize, caret: usize) {
        self.ok("ui.set", json!({"gfxEdit": {"clip": clip, "layer": layer, "caret": caret, "anchor": caret}}));
        self.frames(3);
    }

    fn title(&mut self) -> Value {
        self.exec("graphics.list", json!({}))["layers"][0]["text"].clone()
    }

    /// Opens the in-place rename of the demo's Footage bin in the Project panel; returns the bin.
    fn start_bin_rename(&mut self) -> u64 {
        let (bin, _) = crate::support::demo_footage(self.app());
        self.ok("ui.panel.show", json!({"panel": "Project"}));
        self.exec("project.view.set", json!({"view": "list"}));
        self.frames(3);
        self.ok("ui.menu.invoke", json!({"id": "projectPanel.rename", "params": {"bin": bin}}));
        self.frames(3);
        bin
    }

    fn bin_name(&mut self, bin: u64) -> String {
        self.app()
            .session
            .project
            .root
            .children
            .iter()
            .find_map(|entry| match entry {
                filmcraft_project::BinEntry::Bin(b) if b.id.0 == bin => Some(b.name.clone()),
                _ => None,
            })
            .expect("bin")
    }

    /// Opens a new marker's dialog and types 한글 in its name and comments, leaving the last syllable marked.
    fn compose_marker(&mut self) -> u64 {
        self.ok("ui.set", json!({"focused": "Timeline"}));
        self.exec("playhead.set", json!({"seconds": 2.0}));
        let id = self.exec("markers.add", json!({"seconds": 2.0}))["marker"].as_u64().expect("marker");
        self.ok("ui.menu.invoke", json!({"command": "markers.add"}));
        self.frames(4);
        for part in ["markerProperties.name", "markerProperties.comment"] {
            self.press_on(part);
            self.compose_hangul();
        }
        id
    }

    fn marker(&mut self, id: u64) -> (String, String) {
        let markers = &self.app().session.active_sequence().expect("sequence").markers;
        markers.iter().find(|m| m.id.0 == id).map(|m| (m.name.clone(), m.comment.clone())).expect("marker")
    }

    fn caption(&mut self, text: &str) -> u64 {
        self.exec("captions.add", json!({"text": text}));
        self.exec("captions.list", json!({}))["tracks"][0]["captions"][0]["id"].as_u64().expect("caption")
    }

    fn caption_text(&mut self) -> Value {
        self.exec("captions.list", json!({}))["tracks"][0]["captions"][0]["text"].clone()
    }

    /// Focuses the field `id`, which may be scrolled out of view, and puts the caret at its end.
    fn enter(&mut self, id: &str) {
        self.click(id);
        self.ok("ui.key", json!({"key": "End"}));
        self.frames(2);
    }
}

/// The reported case: a title typed on the picture shows each jamo as it is typed, with the candidate window at the
/// caret, and keeps the last syllable, which the input method never commits, when a click elsewhere ends the edit.
#[test]
fn a_title_typed_in_hangul_on_the_picture_shows_and_stays() {
    let mut d = Driver::new();
    d.type_tool_click(0.3, 0.3);
    let start = d.ime_caret().expect("the title's editor turns the input method on");
    let picture = crate::support::egui_rect(d.expect_rect("program.picture"));
    d.send([preedit("ㅎ")]);
    assert_eq!(d.title(), "ㅎ", "the first jamo shows before any commit");
    d.send([preedit("하")]);
    d.send([preedit("한")]);
    d.send(commit("한").into_iter().chain([preedit("ㄱ")]));
    assert_eq!(d.title(), "한ㄱ");
    d.send([preedit("그")]);
    d.send([preedit("글")]);
    let caret = d.ime_caret().expect("on while composing");
    assert!(caret.min.x > start.min.x && picture.contains(caret.center()), "the candidate window follows the caret: {start:?} {caret:?}");
    d.press_on("project.search");
    d.frames(3);
    assert!(d.app().ui.gfx_edit.is_none(), "the click ended the edit");
    assert_eq!(d.title(), "한글");
}

/// Backspace inside a composition reaches the app only as a shorter pre-edit: it takes the syllable apart and leaves the
/// text before it.
#[test]
fn backspace_takes_a_marked_syllable_apart() {
    let mut d = Driver::new();
    d.type_tool_click(0.3, 0.3);
    d.compose_hangul();
    for (marked, shown) in [("그", "한그"), ("ㄱ", "한ㄱ"), ("", "한")] {
        d.send([preedit(marked)]);
        assert_eq!(d.title(), shown);
    }
    d.send([key(Key::Backspace, true), key(Key::Backspace, false)]);
    assert_eq!(d.title(), "", "with nothing marked Backspace deletes the syllable before the caret");
}

/// The Space that finishes a syllable types one space after it.
#[test]
fn space_finishes_a_syllable_and_types_one_space() {
    let mut d = Driver::new();
    d.type_tool_click(0.3, 0.3);
    d.compose_hangul();
    d.send(commit("글").into_iter().chain([key(Key::Space, true), Event::Text(" ".into()), key(Key::Space, false)]));
    d.send([preedit("ㄷ")]);
    assert_eq!(d.title(), "한글 ㄷ");
}

/// A syllable finished, the next one started and Escape in one frame lose neither: Escape goes to the composition, and
/// the click that then ends the edit keeps both.
#[test]
fn escape_in_the_frame_of_a_commit_and_a_new_syllable_keeps_both() {
    let mut d = Driver::new();
    let clip = d.new_title("A", 500);
    d.edit(clip, 0, 1);
    d.send([preedit("한")]);
    d.send(commit("한").into_iter().chain([preedit("구"), key(Key::Escape, true), key(Key::Escape, false)]));
    assert_eq!(d.title(), "A한구");
    d.press_on("project.search");
    d.frames(3);
    assert!(d.app().ui.gfx_edit.is_none());
    assert_eq!(d.title(), "A한구");
}

/// Moving the edit to another layer while a syllable is marked keeps it in the layer it was typed in, and the next
/// layer takes a composition of its own.
#[test]
fn editing_another_layer_keeps_the_marked_syllable() {
    let mut d = Driver::new();
    let clip = d.new_title("A", 300);
    d.exec("graphics.newText", json!({"text": "B", "position": [900, 400], "size": 100, "clip": clip}));
    d.edit(clip, 1, 1);
    d.send([preedit("한")]);
    d.edit(clip, 0, 1);
    d.send([preedit("글")]);
    d.send(commit("글"));
    let layers = d.exec("graphics.list", json!({"clip": clip}))["layers"].clone();
    assert_eq!((&layers[0]["text"], &layers[1]["text"]), (&json!("A글"), &json!("B한")));
}

/// Every other text field: the marked syllable is in the value once a click elsewhere takes the focus.
#[test]
fn fields_keep_the_marked_syllable_when_they_lose_the_focus() {
    let mut d = Driver::new();
    let caption = d.caption("A");

    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.exec("captions.select", json!({"captions": [caption]}));
    d.frames(3);
    d.enter("properties.caption.text");
    d.compose_hangul();
    d.press_on("project.search");
    d.frames(3);
    assert_eq!(d.caption_text(), "A한글", "caption in Properties");

    d.compose_hangul();
    d.send(commit("글"));
    assert_eq!(d.app().ui.project_panel.main.search, "한글", "Project search");
}

/// A caption's row in the Text panel takes Hangul as its Properties field does.
#[test]
fn a_caption_row_keeps_the_marked_syllable() {
    let mut d = Driver::new();
    let caption = d.caption("A");
    d.ok("ui.panel.show", json!({"panel": "Text"}));
    d.frames(3);
    let field = format!("text.captions.{caption}.text");
    d.enter(&field);
    d.compose_hangul();
    d.press_on("project.search");
    d.frames(3);
    assert_eq!(d.caption_text(), "A한글");
}

/// The title's Source Text in Properties, which writes as it is typed.
#[test]
fn source_text_takes_hangul() {
    let mut d = Driver::new();
    let clip = d.new_title("A", 500);
    d.ok("ui.panel.show", json!({"panel": "Properties"}));
    d.exec("graphics.selectLayer", json!({"clip": clip, "layers": [0]}));
    d.frames(4);
    d.enter("graphics.sourceText");
    d.compose_hangul();
    d.press_on("project.search");
    d.frames(3);
    assert_eq!(d.title(), "A한글");
}

/// Marker name and comments: the name keeps its marked syllable when the comments take the focus.
#[test]
fn marker_name_and_comments_take_hangul() {
    let mut d = Driver::new();
    let id = d.compose_marker();
    d.send(commit("글"));
    d.press_on("markerProperties.apply");
    d.frames(3);
    assert_eq!(d.marker(id), ("한글".to_owned(), "한글".to_owned()));
}

/// The input method is on only while text is edited. While it is off Windows sends the keys themselves in Hangul mode
/// too, so the single-key shortcuts keep working; one left on after an edit would swallow them.
#[test]
fn single_key_shortcuts_work_in_hangul_mode() {
    let mut d = Driver::new();
    d.type_tool_click(0.3, 0.3);
    d.compose_hangul();
    d.send(commit("글"));
    d.ok("ui.key", json!({"key": "Escape"}));
    d.frames(3);
    assert!(d.app().ui.gfx_edit.is_none(), "Escape ended the edit");
    assert_eq!(d.ime_caret(), None, "ending the title turns the input method off");
    for panel in ["Timeline", "Program", "Project", "EffectControls", "Tools"] {
        d.ok("ui.set", json!({"focused": panel}));
        d.frames(2);
        // The second letter is what a system that keeps its input method on types for the key (macOS, Linux).
        for (press, hangul, tool) in [(Key::C, "ㅊ", Tool::Razor), (Key::V, "ㅍ", Tool::Selection), (Key::B, "ㅠ", Tool::Ripple), (Key::T, "ㅅ", Tool::Type)]
        {
            for text in [press.name().to_lowercase(), hangul.to_owned()] {
                d.ok("ui.set", json!({"tool": "Hand"}));
                d.send([key(press, true), Event::Text(text.clone()), key(press, false)]);
                assert_eq!(d.app().ui.tool, tool, "{press:?} typing {text} with {panel} focused");
                assert_eq!(d.ime_caret(), None, "{press:?} in {panel}");
            }
        }
    }
}

/// A final consonant the next vowel takes along (각 and ㅏ make 가가), on the picture and in a field that opens with its
/// text selected: only the first syllable replaces the selection.
#[test]
fn a_final_consonant_moves_to_the_next_syllable() {
    let mut d = Driver::new();
    let moves = [vec![preedit("ㄱ")], vec![preedit("가")], vec![preedit("각")], [commit("가").to_vec(), vec![preedit("가")]].concat()];
    d.type_tool_click(0.3, 0.3);
    for events in moves.clone() {
        d.send(events);
    }
    assert_eq!(d.title(), "가가");
    d.compose_after("가", "나");
    d.press_on("project.search");
    d.frames(3);
    assert_eq!(d.title(), "가가나");

    let bin = d.start_bin_rename();
    for events in moves {
        d.send(events);
    }
    d.compose_after("가", "나");
    d.send(commit("나"));
    d.ok("ui.key", json!({"key": "Enter"}));
    d.frames(3);
    assert_eq!(d.bin_name(bin), "가가나");
}
