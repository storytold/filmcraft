//! The mouse's Back and Forward buttons in the panels that show folders.

use egui::PointerButton;

/// The most folders a panel remembers in each direction.
const REMEMBERED: usize = 64;

/// The way one of the two buttons walks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Walk {
    Back,
    Forward,
}

/// Which of the two buttons was pressed this pass with the pointer over `ui`'s room, if either.
pub(crate) fn pressed(ui: &egui::Ui) -> Option<Walk> {
    // A measuring run shows the panel ahead of the real one, which would walk a second time.
    if craft::ui::runtime::measure::active(ui.ctx()) || !ui.rect_contains_pointer(ui.max_rect()) {
        return None;
    }
    ui.input(|i| {
        if i.pointer.button_pressed(PointerButton::Extra1) {
            Some(Walk::Back)
        } else if i.pointer.button_pressed(PointerButton::Extra2) {
            Some(Walk::Forward)
        } else {
            None
        }
    })
}

/// The folders one panel showed before and after the one it shows now. It learns of a change by being told what is shown,
/// so every way of opening a folder counts.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct History {
    shown: Option<u64>,
    back: Vec<u64>,
    forward: Vec<u64>,
}

impl History {
    /// Notes that the panel shows `folder`.
    pub(crate) fn see(&mut self, folder: u64) {
        if let Some(before) = self.shown.replace(folder).filter(|before| *before != folder) {
            push(&mut self.back, before);
            self.forward.clear();
        }
    }

    /// The folder to show for `walk`, leaving out those `exists` no longer knows; `None` with nowhere to go.
    pub(crate) fn walk(&mut self, walk: Walk, exists: impl Fn(u64) -> bool) -> Option<u64> {
        let (from, to) = match walk {
            Walk::Back => (&mut self.back, &mut self.forward),
            Walk::Forward => (&mut self.forward, &mut self.back),
        };
        while let Some(folder) = from.pop() {
            if exists(folder) && Some(folder) != self.shown {
                if let Some(here) = self.shown.replace(folder) {
                    push(to, here);
                }
                return Some(folder);
            }
        }
        None
    }
}

fn push(stack: &mut Vec<u64>, folder: u64) {
    if stack.len() >= REMEMBERED {
        stack.remove(0);
    }
    stack.push(folder);
}
