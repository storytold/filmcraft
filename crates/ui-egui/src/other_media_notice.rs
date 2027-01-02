//! The card that says that the open project uses other files of the same names than the ones it was
//! saved with ([`filmcraft_engine::other_media`]). It stays until it is closed, no item uses such a
//! file any more, or another project opens: a status message is gone after seconds, and the next
//! save takes the files as the project's own.

use craft::i18n::Lang;
use craft::ui::notices::{NoticeCenter, NoticeEnd, PostedNotice};
use craft::ui::runtime::toast::ToastId;
use filmcraft_engine::other_media::file_name;

use crate::FilmcraftApp;
use crate::i18n::lang;

/// Most files the card names; the Events panel has them all.
const NAMES: usize = 3;

/// The card posted for a project.
pub(crate) struct Card {
    /// [`filmcraft_engine::Session::document_epoch`] of the project.
    document: u64,
    files: Vec<String>,
    lang: Lang,
    id: ToastId,
    /// The user closed it: not posted again for this project.
    closed: bool,
}

/// Every pass: posts the card while there are files to tell, and takes it away when there are none
/// or they are others.
pub(crate) fn show(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let (document, media) = (app.session.document_epoch, &app.session.other_media);
    if media.checking() {
        // nothing else wakes the window when the check is done
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    if let Some(card) = &app.other_media_card {
        if card.document == document && (card.closed || (card.files == media.files && card.lang == lang())) {
            return;
        }
        if !card.closed {
            NoticeCenter::new().remove(ctx, card.id);
        }
        app.other_media_card = None;
    }
    if media.files.is_empty() || !crate::notices::has_room(ctx) {
        return;
    }
    let mut names: Vec<&str> = media.files.iter().take(NAMES).map(|f| file_name(f)).collect();
    if media.files.len() > NAMES {
        names.push("…");
    }
    let message = tlf!(
        "{n} media file(s) beside this project are not the ones it was saved with: {names}. If they are the wrong files, select these clips in the Project panel, choose File > Make Offline…, then File > Link Media…",
        n = media.files.len(),
        names = names.join(", ")
    );
    let card = PostedNotice::new(tl!("Different media files").to_owned()).sticky().message(message).automation_key("otherMedia.notice");
    // a measuring run posts nothing, so the next real pass posts it
    if let Some(id) = NoticeCenter::new().post(ctx, &card, &[]) {
        app.other_media_card = Some(Card { document, files: media.files.clone(), lang: lang(), id, closed: false });
    }
}

/// Acts on the ends the one `NoticeCenter` reported this pass: a card the window's limit dropped is
/// posted again once there is room, a closed one is not. Runs right after the window showed its cards.
pub(crate) fn ends(app: &mut FilmcraftApp, ends: &[NoticeEnd]) {
    let Some(card) = app.other_media_card.as_mut().filter(|c| !c.closed) else { return };
    for end in ends {
        match end {
            NoticeEnd::Dropped(id) if *id == card.id => {
                app.other_media_card = None;
                return;
            }
            NoticeEnd::Closed(id) | NoticeEnd::Expired(id) | NoticeEnd::Action(id) | NoticeEnd::Silenced { id, .. } if *id == card.id => {
                card.closed = true;
                return;
            }
            _ => {}
        }
    }
}
