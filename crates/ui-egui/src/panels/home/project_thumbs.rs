//! The recent projects' pictures: the Program Monitor frame each project was last saved with.
//!
//! The open project's comes from the session, so a save shows its new frame at once. Any other project's is read from
//! the start of its file (`filmcraft_format::read_thumbnail`), again when the file's date or size changes. Reading
//! and decoding run on the thumbnail queue: a slow share holds nothing up, and a picture that makes the decoder panic
//! costs only that picture.

use craft::ui::primitives::textures::{LoadFailure, LoadedPicture, Revision, ThumbRender, ThumbRequest, ThumbSource, fit_image};
use filmcraft_engine::recent_projects::RecentProject;
use filmcraft_format::{Thumbnail, ThumbnailImage};

/// The picture the open project's last save stored, and its version.
pub(super) struct OpenThumb<'a> {
    thumbnail: &'a Thumbnail,
    version: Revision,
}

impl<'a> OpenThumb<'a> {
    pub(super) fn new(thumbnail: &'a Thumbnail) -> Self {
        Self { thumbnail, version: Revision::of(&thumbnail.data) }
    }
}

/// Where the pictures of `rows` come from, by project path; `open` is the open project's path and picture.
pub(super) struct ProjectThumbs<'a> {
    pub(super) rows: &'a [RecentProject],
    pub(super) open: Option<(&'a str, &'a OpenThumb<'a>)>,
}

impl ProjectThumbs<'_> {
    fn open(&self, path: &str) -> Option<&OpenThumb<'_>> {
        self.open.filter(|(open, _)| *open == path).map(|(_, thumb)| thumb)
    }

    /// The project at `path`, once the host has found its file.
    fn file(&self, path: &str) -> Option<&RecentProject> {
        self.rows.iter().find(|row| row.path == path && row.exists == Some(true))
    }
}

impl ThumbSource<String> for ProjectThumbs<'_> {
    fn revision(&self, path: &String, _: &ThumbRequest) -> Revision {
        match self.open(path) {
            Some(open) => open.version,
            None => Revision::of(&self.file(path).map(|row| (row.modified, row.size))),
        }
    }

    fn render(&self, path: &String, request: &ThumbRequest) -> ThumbRender {
        let side = request.side;
        if let Some(open) = self.open(path) {
            let thumbnail = open.thumbnail.clone();
            return ThumbRender::Later(Box::new(move |_| Ok(picture(thumbnail.decode_rgba().ok(), side))));
        }
        if self.file(path).is_none() {
            return ThumbRender::Blank;
        }
        let path = std::path::PathBuf::from(path);
        ThumbRender::Later(Box::new(move |_| {
            let read = filmcraft_format::read_thumbnail(&path);
            Ok::<_, LoadFailure>(picture(read.ok().flatten(), side))
        }))
    }
}

/// `image` for the screen, at most `side` on its longest side. A project without a picture, or with one that cannot
/// be read, has none: its row shows the sequence icon.
fn picture(image: Option<ThumbnailImage>, side: u32) -> LoadedPicture {
    let Some(image) = image else { return LoadedPicture::Blank };
    let size = [image.width as usize, image.height as usize];
    // egui asserts the pixel count
    if size[0].checked_mul(size[1]).and_then(|n| n.checked_mul(4)) != Some(image.rgba.len()) {
        return LoadedPicture::Blank;
    }
    fit_image(egui::ColorImage::from_rgba_unmultiplied(size, &image.rgba), side).into()
}
