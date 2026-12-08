//! The Demo project card's picture: a frame of the demo sequence, rendered once off the UI thread.
//!
//! The frame comes from the app's own path: a private headless session runs `file.openDemoProject` and renders its
//! program at the playhead the command leaves, so the card shows what the project opens on. The session has its own
//! media pool: the demo's generator sources never enter the open project's pool, whose sources are keyed by item id.

use craft::ui::primitives::textures::{LoadFailure, LoadedPicture, Revision, ThumbRender, ThumbRequest, ThumbSource};
use serde_json::json;

/// The key of the one demo picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct DemoPoster;

/// Where the demo picture comes from.
pub(super) struct PosterSource;

impl ThumbSource<DemoPoster> for PosterSource {
    /// The demo is built from code, so its frame changes only with the build.
    fn revision(&self, _: &DemoPoster, _: &ThumbRequest) -> Revision {
        Revision::of(&env!("CARGO_PKG_VERSION"))
    }

    fn render(&self, _: &DemoPoster, request: &ThumbRequest) -> ThumbRender {
        let side = request.side;
        ThumbRender::Later(Box::new(move |_| render(side).map(LoadedPicture::from).ok_or(LoadFailure::Unreadable)))
    }
}

/// The demo sequence's opening frame, its longer side at most `side` pixels.
pub(super) fn render(side: u32) -> Option<egui::ColorImage> {
    let mut session = filmcraft_engine::Session::default();
    session.execute("file.openDemoProject", json!({})).ok()?;
    let width = session.active_sequence()?.settings.width.max(session.active_sequence()?.settings.height).max(1);
    let scale = (side.max(1) as f32 / width as f32).min(1.0);
    let image = session.render_program(scale)?;
    let pixels = image.over_black_rgba8();
    (image.w > 0 && image.h > 0).then(|| egui::ColorImage::from_rgba_unmultiplied([image.w, image.h], &pixels))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_demo_poster_is_a_picture_of_the_sequence_within_the_size_asked() {
        let image = super::render(256).expect("the demo renders");
        let [w, h] = image.size;
        assert!(w <= 256 && h <= 256 && w > h, "a landscape frame within the side: {w}x{h}");
        let first = image.pixels[0];
        assert!(image.pixels.iter().any(|p| *p != first), "the frame has a picture, not one flat colour");
    }
}
