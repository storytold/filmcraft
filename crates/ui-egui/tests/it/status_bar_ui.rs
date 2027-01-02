//! The status bar: a click on the empty part of the bar dismisses a message, a click on the
//! message's own text does not.

use crate::support::{Drive, Launch, driver};
use egui::{Event, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::kittest::Queryable;

const MESSAGE: &str = "Could not open /media/day 2/A012C003.mov: unsupported codec";

driver! {
    Driver
}

impl Driver {
    fn click(&mut self, at: Pos2) {
        let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        self.harness.hover_at(at);
        self.frames(1);
        self.harness.event(button(true));
        self.frames(1);
        self.harness.event(button(false));
        self.frames(3);
    }
}

#[test]
fn a_click_beside_the_text_dismisses_the_message() {
    let mut d = Driver::demo();
    d.app().ui.status = MESSAGE.into();
    d.frames(2);
    let text = d.harness.query_by_label(MESSAGE).expect("the message is shown in the status bar").rect();
    // on the text, a click places the selection and leaves the message
    d.click(text.center());
    assert_eq!(d.app().ui.status, MESSAGE);
    // beside it, on the bar's own surface, it dismisses the message
    d.click(pos2(text.max.x + 200.0, text.center().y));
    assert!(d.app().ui.status.is_empty(), "{}", d.app().ui.status);
}

/// A stream the hardware decoder turned down plays from the CPU: the bar says so with the decoder's reason, once per
/// reason and one at a time, after the message already there (#2751).
#[test]
fn a_declined_hardware_decoder_is_told_once_with_its_reason() {
    use filmcraft_isobmff::{CodecConfig, FourCc, SampleEntry};
    const FIRST: &str = "no decoder MFT (the video extension is not installed)";
    const SECOND: &str = "the decoder refused the profile";
    let decline = |width, reason| {
        let entry = SampleEntry::video(FourCc(*b"avc1"), CodecConfig::Avc(Default::default()), width, 2160);
        filmcraft_codecs::hw::note_hw_declined_because("Media Foundation", &entry, reason);
    };
    let mut d = Driver::demo();
    d.app().ui.status = MESSAGE.into();
    d.frames(1);
    decline(3840, FIRST);
    decline(3840, SECOND);
    decline(4096, FIRST);
    d.frames(1);
    assert_eq!(d.app().ui.status, MESSAGE, "the notice waits for the message already shown");
    d.app().ui.status.clear();
    d.frames(1);
    let status = d.app().ui.status.clone();
    assert!(status.contains(FIRST) && status.contains("CPU") && !status.contains(SECOND), "{status}");
    d.app().ui.status.clear();
    d.frames(1);
    let status = d.app().ui.status.clone();
    assert!(status.contains(SECOND) && !status.contains(FIRST), "{status}");
    // the first reason again, for another picture size: already told
    d.app().ui.status.clear();
    d.frames(3);
    assert!(d.app().ui.status.is_empty(), "{}", d.app().ui.status);
}

/// Automation reaches the status bar's message as `status.text`, where the message is drawn, with the full message
/// as its label.
#[test]
fn the_message_is_keyed_status_text() {
    let mut d = Driver::demo();
    d.app().ui.status = MESSAGE.into();
    d.frames(2);
    let text = d.harness.query_by_label(MESSAGE).expect("the message is shown in the status bar").rect();
    let entry = d.find_element("status.text").expect("the message is keyed status.text");
    assert_eq!(entry["label"], MESSAGE, "the key carries the whole message");
    let keyed = d.element("status.text").expect("the message is keyed status.text");
    let keyed = egui::Rect::from_min_size(pos2(keyed[0], keyed[1]), egui::vec2(keyed[2], keyed[3]));
    assert!(text.contains(keyed.center()), "the key's click point {:?} is on the message {text:?}", keyed.center());
    // a click at the key's point lands on the text, which keeps the message, not on the bar, which dismisses it
    d.click(keyed.center());
    assert_eq!(d.app().ui.status, MESSAGE, "a click on status.text keeps the message");
}

/// The error prompt after a caught UI panic keys its answers `error.save` and `error.dismiss`; Continue closes it.
#[test]
fn the_error_prompt_keys_its_answers() {
    let mut d = Driver::demo();
    d.app().ui_error = Some("a panel failed".into());
    d.frames(3);
    assert!(d.has("error.save"), "Save Project is keyed: {:?}", d.ids("error"));
    Drive::click(&mut d, "error.dismiss");
    assert!(d.app().ui_error.is_none(), "Continue clears the error");
}
