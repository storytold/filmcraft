//! A picture made of equal cells: the preset thumbnails and the contact sheet.

use crate::Image;
use filmcraft_color::srgb_to_linear;

/// Pixels between the cells and around them.
pub const GAP: usize = 4;

/// `cols` columns of equal cells with [`GAP`] between them over a dark background.
pub struct Sheet {
    pub image: Image,
    cols: usize,
    cell: (usize, usize),
}

impl Sheet {
    /// An empty sheet with room for `count` cells of `cell` (width, height).
    pub fn new(count: usize, cols: usize, cell: (usize, usize)) -> Sheet {
        let cols = cols.max(1);
        let (w, h) = Sheet::size(count, cols, cell);
        Sheet { image: Image::filled(w, h, Sheet::background()), cols, cell }
    }

    /// The pixels a sheet of `count` cells takes (width, height).
    pub fn size(count: usize, cols: usize, (w, h): (usize, usize)) -> (usize, usize) {
        let cols = cols.max(1);
        let rows = count.div_ceil(cols).max(1);
        let along = |cells: usize, size: usize| size.saturating_add(GAP).saturating_mul(cells).saturating_add(GAP);
        (along(cols, w), along(rows, h))
    }

    /// The colour around the cells (premultiplied linear).
    pub fn background() -> [f32; 4] {
        let v = srgb_to_linear(0.11);
        [v, v, v, 1.0]
    }

    /// The top-left pixel of cell `k`, counted along the rows.
    pub fn origin(&self, k: usize) -> (usize, usize) {
        let (w, h) = self.cell;
        (GAP + (k % self.cols) * (w + GAP), GAP + (k / self.cols) * (h + GAP))
    }

    /// Copy `picture`, which has the size of a cell, into cell `k`.
    pub fn put(&mut self, k: usize, picture: &Image) {
        let (x0, y0) = self.origin(k);
        let (w, h) = self.cell;
        for y in 0..h {
            // a buffer that could not be allocated comes back empty: skip it rather than panic
            let d = ((y0 + y) * self.image.w + x0) * 4;
            if let (Some(src), Some(dst)) = (picture.px.get(y * w * 4..(y + 1) * w * 4), self.image.px.get_mut(d..d + w * 4)) {
                dst.copy_from_slice(src);
            }
        }
    }
}
