//! The notice shown while the window runs in a fallback graphics mode (#820): the desktop app
//! moved on to DirectX 12 only or a software adapter after earlier starts died in the graphics
//! driver. It says so and offers a one-click way back to the default mode for the next start.
//!
//! The notice is one sticky decision card (`PostedNotice::card`) of the shell's `NoticeCenter`, keyed `graphics.notice`, with its
//! action `graphics.notice.reset` (Use Default Graphics) and its close `graphics.notice.close`.

use craft::ui::notices::{NoticeCenter, NoticeEnd, PostedNotice};
use craft::ui::runtime::toast::ToastId;

use crate::FilmcraftApp;
use crate::i18n::{I18N, lang};

/// Puts the default graphics mode back for the next start; the error says what could not be saved.
pub type ResetFn = std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// A fallback graphics mode, as the host reports it.
pub struct GraphicsNotice {
    /// The mode's English name ("DirectX 12 only", "software rendering"), translated when shown.
    pub mode: String,
    reset: ResetFn,
    /// The default mode is saved for the next start.
    pub reset_done: bool,
    /// Closed for this session.
    pub closed: bool,
    /// The card the notice center shows, while one is posted.
    posted: Option<ToastId>,
    /// The window's card limit dropped the card: it is posted again once there is room, so Use
    /// Default Graphics stays reachable.
    dropped: bool,
}

impl GraphicsNotice {
    /// The notice for the fallback mode named `label`, whose Use Default Graphics runs `reset`.
    pub fn new(label: String, reset: ResetFn) -> Self {
        Self { mode: label, reset, reset_done: false, closed: false, posted: None, dropped: false }
    }

    /// Use Default Graphics: save the default mode for the next start.
    pub fn reset(&mut self) -> Result<(), String> {
        (self.reset)()?;
        self.reset_done = true;
        Ok(())
    }

    /// Posts the card for the notice's current state. A measuring run posts nothing, so the next
    /// real pass posts it.
    fn post(&mut self, ctx: &egui::Context) {
        let title = tlf!("Safe graphics mode: {mode}", mode = I18N.t(lang(), &self.mode));
        let message = if self.reset_done {
            tl!("The default graphics are used from the next start.")
        } else {
            tl!("An earlier start failed with the default graphics. Updating the graphics driver usually fixes this.")
        };
        let mut notice = PostedNotice::new(title).card().sticky().message(message.to_owned()).automation_key("graphics.notice").action_key("reset");
        if !self.reset_done {
            notice = notice.action(tl!("Use Default Graphics").to_owned());
        }
        self.posted = NoticeCenter::new().post(ctx, &notice, &[]);
    }
}

/// Acts on the ends the one `NoticeCenter` reported this pass, for the notice's own `ToastId`
/// only: `Action` resets and posts again, `Closed` and `Expired` close it, and a card the window's
/// limit `Dropped` (no choice of the user's) is posted again once there is room. A failed
/// reset shows its reason in the status line and keeps the action. `NoticeCenter::show` hands each
/// end over once (`toast::end` removes it), so a second pass of the frame acts on nothing again.
pub(crate) fn ends(app: &mut FilmcraftApp, ctx: &egui::Context, ends: &[NoticeEnd]) {
    let Some(notice) = app.graphics_notice.as_mut() else { return };
    let Some(id) = notice.posted else { return };
    for end in ends {
        match end {
            NoticeEnd::Action(ended) if *ended == id => {
                // The action ended the card; the reposted card has the action again after a
                // failure and none after a success.
                if let Err(e) = notice.reset() {
                    app.ui.status = e;
                }
                notice.post(ctx);
                return;
            }
            NoticeEnd::Dropped(ended) if *ended == id => {
                notice.posted = None;
                notice.dropped = true;
                return;
            }
            NoticeEnd::Closed(ended) | NoticeEnd::Expired(ended) | NoticeEnd::Silenced { id: ended, .. } if *ended == id => {
                notice.posted = None;
                notice.closed = true;
                return;
            }
            _ => {}
        }
    }
}

/// Puts `next` in place of the notice; the card of the notice it replaces goes with it, so the
/// window never shows two.
pub(crate) fn replace(app: &mut FilmcraftApp, ctx: &egui::Context, next: Option<GraphicsNotice>) {
    if let Some(id) = app.graphics_notice.as_ref().and_then(|notice| notice.posted) {
        craft::ui::runtime::toast::dismiss(ctx, id);
    }
    app.graphics_notice = next;
}

/// Posts the notice's card again in the interface language after it changed: a posted card holds
/// the words it was posted with. The old card's end is not the notice's any more, so [`ends`]
/// ignores it.
pub(crate) fn retranslate(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(notice) = app.graphics_notice.as_mut() else { return };
    let Some(id) = notice.posted.take() else { return };
    craft::ui::runtime::toast::dismiss(ctx, id);
    notice.post(ctx);
}

/// Posts the notice while it is neither posted nor closed: once, and after the window's card limit
/// dropped it, again once a card left (a repost never drops another card). The card stays until it
/// is closed; [`ends`] acts on how it ended.
pub(crate) fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let Some(notice) = app.graphics_notice.as_mut() else { return };
    if notice.closed || notice.posted.is_some() || (notice.dropped && !crate::notices::has_room(ctx)) {
        return;
    }
    notice.dropped = false;
    notice.post(ctx);
}
