//! Tells the user in a notice which of their own files (preferences, export and effect presets) could not be read whole
//! ([`filmcraft_engine::user_files`]): once where the copy of a file is, and at every start that a file is left as it
//! is, as changes to it are not saved then either.

use craft::ui::notices::{NoticeCenter, NoticeEnd, PostedNotice};
use filmcraft_engine::user_files::UnreadFile;

use crate::FilmcraftApp;

fn line(file: &UnreadFile) -> String {
    let name = |path: &std::path::Path| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let file_name = name(&file.path);
    match &file.copy {
        Some(copy) => tlf!("{file}: what could be read is in use. The file as it was is kept as {copy}.", file = file_name, copy = copy.display()),
        None => tlf!("{file}: it is left as it is, and changes to it are not saved until FilmCraft starts again and can read it.", file = file_name),
    }
}

/// Posts the card for the files not told of yet, once the window has room for it. A measuring run posts nothing, so
/// the next real pass posts it.
pub(crate) fn tell(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let files = &app.session.unread_files;
    let Some(news) = files.get(app.unread_files_told..).filter(|news| !news.is_empty()) else { return };
    if app.unread_files_notice.is_some() || !crate::notices::has_room(ctx) {
        return;
    }
    let lines: Vec<String> = news.iter().map(line).collect();
    let card =
        PostedNotice::new(tl!("Some of your settings could not be read").to_owned()).sticky().message(lines.join("\n")).automation_key("unreadFiles.notice");
    let count = files.len();
    app.unread_files_notice = NoticeCenter::new().post(ctx, &card, &[]).map(|id| (id, count));
}

/// Acts on the ends the one `NoticeCenter` reported this pass, for this card only: one the window's limit dropped is
/// posted again, any other end means its files are told.
pub(crate) fn ends(app: &mut FilmcraftApp, ends: &[NoticeEnd]) {
    let Some((id, count)) = app.unread_files_notice else { return };
    for end in ends {
        match end {
            NoticeEnd::Dropped(ended) if *ended == id => app.unread_files_notice = None,
            NoticeEnd::Closed(ended) | NoticeEnd::Expired(ended) | NoticeEnd::Action(ended) | NoticeEnd::Silenced { id: ended, .. } if *ended == id => {
                app.unread_files_notice = None;
                app.unread_files_told = count;
            }
            _ => {}
        }
    }
}
