//! A plain in-window notice: a title, a few lines and Close.
//!
//! The Nightly channel uses it for session health ("the previous session did not finish
//! normally"), which must not be a modal dialog: a launch from the Launcher or a test runner has
//! nobody to dismiss one. The notice is one sticky card of the shell's `NoticeCenter`, keyed
//! `notice`, with its close `notice.close`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use craft::ui::notices::{NoticeCenter, NoticeEnd, PostedNotice};
use craft::ui::runtime::env::WindowKey;
use craft::ui::runtime::toast::{self, ToastId};

use crate::FilmcraftApp;

/// What to show. The lines are messages the host composed (Nightly-only, so not translated).
#[derive(Clone, Debug)]
pub struct Notice {
    pub title: String,
    pub lines: Vec<String>,
    /// Closed for this session.
    pub closed: bool,
    /// Set once the posted card reached a pass the host keeps, so a host-owned record is cleared
    /// only after the window really displayed it (a close before then keeps it).
    pub shown: Option<Arc<AtomicBool>>,
    /// The card the notice center shows, while one is posted.
    posted: Option<ToastId>,
    /// The window's card limit dropped the card: it is posted again once there is room.
    dropped: bool,
    /// The pass whose frame showed the window's cards (`ends` ran in it).
    drawn_in: Option<u64>,
}

impl Notice {
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Self { title: title.into(), lines, closed: false, shown: None, posted: None, dropped: false, drawn_in: None }
    }

    /// Posts the card. A measuring run posts nothing, so the next real pass posts it.
    fn post(&mut self, ctx: &egui::Context) {
        let card = PostedNotice::new(self.title.clone()).sticky().message(self.lines.join("\n")).automation_key("notice");
        self.posted = NoticeCenter::new().post(ctx, &card, &[]);
    }
}

/// Posts the notice while it is neither posted nor closed (after the window's card limit dropped
/// it, once a card left); a kept pass whose frame showed the posted card acknowledges it
/// (`Notice::shown`).
pub(crate) fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(notice) = app.notice.as_mut() else { return };
    if notice.closed {
        return;
    }
    if notice.posted.is_none() {
        if !notice.dropped || has_room(ctx) {
            notice.dropped = false;
            notice.post(ctx);
        }
        return;
    }
    // Only a pass the host keeps, and whose frame showed the cards, counts: a discarded pass, or one
    // whose frame failed before the cards, must not consume the record the notice reports.
    if let Some(shown) = &notice.shown
        && notice.drawn_in == Some(ctx.cumulative_pass_nr())
        && !ctx.will_discard()
    {
        shown.store(true, Ordering::Relaxed);
    }
}

/// Whether the main window's cards leave room for one more without dropping another.
pub(crate) fn has_room(ctx: &egui::Context) -> bool {
    toast::cards(ctx, &WindowKey::main()).len() < toast::MAX_CARDS
}

/// Acts on the ends the one `NoticeCenter` reported this pass, for the notice's own card only: a
/// close, an expiry, an action or Don't Show Again closes the notice for this session; a card the
/// window's limit dropped is posted again once there is room. Runs in the frame, right after the
/// window showed its cards.
pub(crate) fn ends(app: &mut FilmcraftApp, ctx: &egui::Context, ends: &[NoticeEnd]) {
    let Some(notice) = app.notice.as_mut() else { return };
    notice.drawn_in = Some(ctx.cumulative_pass_nr());
    let Some(id) = notice.posted else { return };
    for end in ends {
        match end {
            NoticeEnd::Dropped(ended) if *ended == id => {
                notice.posted = None;
                notice.dropped = true;
                return;
            }
            NoticeEnd::Closed(ended) | NoticeEnd::Expired(ended) | NoticeEnd::Action(ended) | NoticeEnd::Silenced { id: ended, .. } if *ended == id => {
                notice.posted = None;
                notice.closed = true;
                return;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The notice is acknowledged only in a pass whose frame showed the cards (`ends` ran in it): a pass whose frame
    /// failed before the cards (the UI pass caught a panic) acknowledges nothing, though the card was posted before.
    #[test]
    fn only_a_pass_that_showed_the_cards_acknowledges_the_notice() {
        let ctx = egui::Context::default();
        let drawn = Arc::new(AtomicBool::new(false));
        let mut notice = Notice::new("FilmCraft Nightly", vec!["The previous session did not finish normally.".into()]);
        notice.shown = Some(drawn.clone());
        let mut app = FilmcraftApp::new(filmcraft_engine::Session::default(), &ctx);
        app.notice = Some(notice);
        show(&mut app, &ctx);
        assert!(app.notice.as_ref().is_some_and(|n| n.posted.is_some()), "the first pass posts the card");
        // a pass whose frame failed: `ends` never ran in it
        show(&mut app, &ctx);
        assert!(!drawn.load(Ordering::Relaxed), "a frame that failed before the cards acknowledges nothing");
        ends(&mut app, &ctx, &[]);
        show(&mut app, &ctx);
        assert!(drawn.load(Ordering::Relaxed), "a frame that showed the card acknowledges it");
    }
}
