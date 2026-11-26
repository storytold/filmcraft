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
