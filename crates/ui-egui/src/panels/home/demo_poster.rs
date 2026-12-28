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

/// The demo sequence's opening frame as a 16:9 picture, its width at most `side` pixels: a sequence of another shape
/// is cropped about its centre, never letterboxed or stretched.
pub(super) fn render(side: u32) -> Option<egui::ColorImage> {
    let mut session = filmcraft_engine::Session::default();
    session.execute("file.openDemoProject", json!({})).ok()?;
    let settings = &session.active_sequence()?.settings;
    let (crop_w, _) = crop_16_9(settings.width as usize, settings.height as usize);
    let scale = (side.max(1) as f32 / crop_w.max(1) as f32).min(1.0);
    let image = session.render_program(scale)?;
    let pixels = image.over_black_rgba8();
    let (w, h, pixels) = crop_rgba_16_9(image.w, image.h, &pixels)?;
    Some(egui::ColorImage::from_rgba_unmultiplied([w, h], &pixels))
}

/// The largest 16:9 size inside `w` by `h`.
fn crop_16_9(w: usize, h: usize) -> (usize, usize) {
    if w * 9 > h * 16 { ((h * 16 / 9).max(1), h) } else { (w, (w * 9 / 16).max(1)) }
}

/// The centre 16:9 part of an RGBA picture `w` by `h`; `None` for an empty or short buffer.
fn crop_rgba_16_9(w: usize, h: usize, pixels: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    if w == 0 || h == 0 || pixels.len() < w * h * 4 {
        return None;
    }
    let (cw, ch) = crop_16_9(w, h);
    let (x0, y0) = ((w - cw) / 2, (h - ch) / 2);
    let mut out = Vec::with_capacity(cw * ch * 4);
    for row in pixels.chunks_exact(w * 4).skip(y0).take(ch) {
        out.extend_from_slice(&row[x0 * 4..(x0 + cw) * 4]);
    }
    Some((cw, ch, out))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_demo_poster_is_a_picture_of_the_sequence_within_the_size_asked() {
        let image = super::render(256).expect("the demo renders");
        let [w, h] = image.size;
        assert!(w <= 256 && (w * 9).abs_diff(h * 16) < 16, "a 16:9 frame within the side: {w}x{h}");
        let first = image.pixels[0];
        assert!(image.pixels.iter().any(|p| *p != first), "the frame has a picture, not one flat colour");
    }

    #[test]
    fn other_shapes_are_cropped_about_the_centre_to_16_9() {
        // a 4:3 picture whose middle rows are white and edges black: the crop keeps the middle
        let (w, h) = (8, 6);
        let px: Vec<u8> = (0..h).flat_map(|y| (0..w).flat_map(move |_| if (1..5).contains(&y) { [255; 4] } else { [0, 0, 0, 255] })).collect();
        let (cw, ch, out) = super::crop_rgba_16_9(w, h, &px).unwrap();
        assert_eq!((cw, ch), (8, 4), "full width, rows cut");
        assert!(out.chunks(4).all(|p| p == [255; 4]), "the centre rows are kept");
        // a wide picture keeps its full height and loses columns on both sides
        let (cw, ch) = super::crop_16_9(240, 100);
        assert!(cw < 240 && ch == 100 && (cw * 9).abs_diff(ch * 16) < 16);
    }
}
