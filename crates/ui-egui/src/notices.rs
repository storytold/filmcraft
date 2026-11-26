//! A plain in-window notice: a title, a few lines and Close.
//!
//! The Nightly channel uses it for session health ("the previous session did not finish
//! normally"), which must not be a modal dialog: a launch from the Launcher or a test runner has
//! nobody to dismiss one. The notice is one sticky card of the shell's `NoticeCenter`, keyed
//! `notice`, with its close `notice.close`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use craft::ui::notices::{NoticeCenter, NoticeEnd, PostedNotice};
use craft::ui::runtime::toast::ToastId;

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
}

impl Notice {
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Self { title: title.into(), lines, closed: false, shown: None, posted: None }
    }

    /// Posts the card. A measuring run posts nothing, so the next real pass posts it.
    fn post(&mut self, ctx: &egui::Context) {
        let card = PostedNotice::new(self.title.clone()).sticky().message(self.lines.join("\n")).automation_key("notice");
        self.posted = NoticeCenter::new().post(ctx, &card, &[]);
    }
}

/// Posts the notice once, while it is neither posted nor closed; a kept pass after the post
/// acknowledges it (`Notice::shown`).
pub(crate) fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(notice) = app.notice.as_mut() else { return };
    if notice.closed {
        return;
    }
    if notice.posted.is_none() {
        notice.post(ctx);
        return;
    }
    // Only a pass the host keeps counts: a discarded pass must not consume the record the notice
    // reports.
    if let Some(shown) = &notice.shown
        && !ctx.will_discard()
    {
        shown.store(true, Ordering::Relaxed);
    }
}

/// Acts on the ends the one `NoticeCenter` reported this pass, for the notice's own card only:
/// however it ended, the notice is closed for this session.
pub(crate) fn ends(app: &mut FilmcraftApp, ends: &[NoticeEnd]) {
    let Some(notice) = app.notice.as_mut() else { return };
    let Some(id) = notice.posted else { return };
    for end in ends {
        match end {
            NoticeEnd::Closed(ended)
            | NoticeEnd::Expired(ended)
            | NoticeEnd::Dropped(ended)
            | NoticeEnd::Action(ended)
            | NoticeEnd::Silenced { id: ended, .. }
                if *ended == id =>
            {
                notice.posted = None;
                notice.closed = true;
                return;
            }
            _ => {}
        }
    }
}
