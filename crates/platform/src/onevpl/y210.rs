//! Packed Y210 (10-bit 4:2:2: four 16-bit words per two pixels, `Y0 U Y1 V`) as a planar 4:2:2
//! 10-bit picture in the [`PixelData::Yuv16`] frame the rest of FilmCraft uses. Safe code, tested
//! on every target.
//!
//! Y210 keeps its 10-bit samples left-aligned in the 16-bit words; the planar frame keeps them in
//! the low bits, exactly as the software decoder and ffmpeg's `yuv422p10le` do, so the two are
//! bit-exact. Rows are independent, so the work is split across the available cores: the whole
//! cost is memory bandwidth, and one core does not saturate it at 26 megapixels a frame.
//!
//! The planes are allocated fresh rather than taken from [`filmcraft_frame::pool`]: a recycled
//! buffer arrives empty, so it has to be zero-filled before it can be written through a slice, and
//! at 26 megapixels that fill is a third of the frame's traffic (measured at 6K: 34-37 pictures/s
//! against 28-33). The allocator hands out untouched pages instead, which the first write faults
//! in anyway.

use std::sync::Arc;

use filmcraft_color::ColorInfo;
use filmcraft_frame::{Chroma, PixelData, VideoFrame};

/// Bits to drop: Y210's samples are left-aligned in 16 bits, the frame's are right-aligned.
const SHIFT: u32 = 16 - 10;

/// The finest reduction [`to_frame_at_level`] can take: 1/16 in each direction.
const MAX_LEVEL: u8 = 4;

/// The picture at `crop` (x, y, width, height in luma samples) of a packed Y210 plane (`rows` rows
/// of `pitch` bytes each) as a planar 4:2:2 10-bit frame. Both the crop's x and its width must be
/// even, which is what a 4:2:2 picture has.
pub fn to_frame(plane: &[u8], pitch: usize, rows: usize, crop: (usize, usize, usize, usize), color: ColorInfo, par: (u32, u32)) -> Result<VideoFrame, String> {
    to_frame_at_level(plane, pitch, rows, crop, 0, color, par)
}

/// [`to_frame`] at `level`: 0 is the whole picture, and each level above it takes every second row
/// and every second pair of samples, so level 1 is 1/2, level 4 is 1/16. A playback monitor asks
/// for a preview this way, and the saving is real only here: the decoder still decodes the whole
/// picture, and everything downstream of this call works on what it returns.
pub fn to_frame_at_level(plane: &[u8], pitch: usize, rows: usize, crop: (usize, usize, usize, usize), level: u8, color: ColorInfo, par: (u32, u32)) -> Result<VideoFrame, String> {
    let (x, y, w, h) = crop;
    if w == 0 || h == 0 || x % 2 != 0 || w % 2 != 0 {
        return Err(format!("cannot read a {w}x{h} picture at {x} (4:2:2 needs even offsets and widths)"));
    }
    let step = 1usize << level.min(MAX_LEVEL);
    let (ow, oh) = (w / step, h / step);
    if ow == 0 || oh == 0 || ow % 2 != 0 {
        return Err(format!("a {w}x{h} picture at level {level} is not a whole even 4:2:2 picture ({ow}x{oh})"));
    }
    let cw = ow / 2;
    if y.checked_add(h).is_none_or(|end| end > rows) {
        return Err(format!("the {h}-row picture at y={y} is larger than the {rows}-row surface"));
    }
    let row = x.checked_add(w).and_then(|end| end.checked_mul(4)).ok_or("picture size overflows")?;
    let len = pitch.checked_mul(rows).ok_or("surface size overflows")?;
    if pitch < row || plane.len() < len {
        return Err(format!("the surface's {pitch}-byte rows do not hold a {w}-sample picture at x={x}"));
    }
    let mut luma = vec![0u16; ow * oh];
    let mut blue = vec![0u16; cw * oh];
    let mut red = vec![0u16; cw * oh];
    let src = &plane[y * pitch..y * pitch + h * pitch];
    // The bands count output rows: a band of `rows_per` preview rows reads every `step`-th row of
    // the surface, so the source offset of its first row is `first * step * pitch`.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(oh / 32).max(1);
    let rows_per = oh.div_ceil(threads);
    if threads <= 1 {
        convert_rows(Band { src, pitch, crop_x: x, step, rows: oh }, &mut luma, &mut blue, &mut red);
    } else {
        std::thread::scope(|scope| {
            let chunks = luma.chunks_mut(rows_per * ow).zip(blue.chunks_mut(rows_per * cw).zip(red.chunks_mut(rows_per * cw)));
            for (chunk, (out_luma, (out_blue, out_red))) in chunks.enumerate() {
                let first = chunk * rows_per;
                let rows = (oh - first).min(rows_per);
                let rows_src = &src[first * step * pitch..];
                scope.spawn(move || convert_rows(Band { src: rows_src, pitch, crop_x: x, step, rows }, out_luma, out_blue, out_red));
            }
        });
    }
    let data = PixelData::Yuv16 { planes: [Arc::new(luma), Arc::new(blue), Arc::new(red)], chroma: Chroma::C422, bits: 10, alpha: None };
    Ok(VideoFrame { width: ow as u32, height: oh as u32, data, color, par, pts: filmcraft_time::Tick::ZERO })
}

/// Where the output rows of a band come from: `rows` output rows starting at `src[0]`, whose row
/// `row` is row `row * step` of the surface and whose pixel pair `j` is pair `j * step` of that
/// row, beginning `crop_x` samples in.
struct Band<'a> {
    src: &'a [u8],
    pitch: usize,
    crop_x: usize,
    step: usize,
    rows: usize,
}

/// A band's rows as luma (two samples per pixel pair) and the two chroma planes (one each).
fn convert_rows(band: Band<'_>, luma: &mut [u16], blue: &mut [u16], red: &mut [u16]) {
    let Band { src, pitch, crop_x, step, rows } = band;
    let w = luma.len() / rows;
    let cw = blue.len() / rows;
    for row in 0..rows {
        let line = &src[row * step * pitch + crop_x * 4..];
        let out_luma = &mut luma[row * w..(row + 1) * w];
        let out_blue = &mut blue[row * cw..(row + 1) * cw];
        let out_red = &mut red[row * cw..(row + 1) * cw];
        // one group per two pixels: Y0 | U << 16, Y1 | V << 16
        for (j, group) in line.as_chunks::<8>().0.iter().step_by(step).take(cw).enumerate() {
            let word = |at: usize| u16::from_le_bytes([group[at], group[at + 1]]) >> SHIFT;
            out_luma[j * 2] = word(0);
            out_luma[j * 2 + 1] = word(4);
            out_blue[j] = word(2);
            out_red[j] = word(6);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4x2 picture: per row, two groups of two pixels.
    fn plane() -> Vec<u8> {
        let mut plane = Vec::new();
        for row in 0..2u16 {
            for group in 0..2u16 {
                let base = 100 * row + 10 * group;
                for value in [base + 1, 500 + base, base + 2, 600 + base] {
                    plane.extend_from_slice(&(value << SHIFT).to_le_bytes());
                }
            }
            // padding: the pitch is wider than the picture
            plane.extend_from_slice(&[0xaa; 8]);
        }
        plane
    }

    #[test]
    fn y210_is_split_into_planes_and_cropped() {
        let plane = plane();
        let f = to_frame(&plane, 24, 2, (0, 0, 4, 2), ColorInfo::REC709, (1, 1)).unwrap();
        assert_eq!((f.width, f.height), (4, 2));
        let PixelData::Yuv16 { planes, chroma, bits, .. } = &f.data else { panic!("16-bit planes") };
        assert_eq!((*chroma, *bits), (Chroma::C422, 10));
        assert_eq!(&planes[0][..], &[1, 2, 11, 12, 101, 102, 111, 112]);
        assert_eq!(&planes[1][..], &[500, 510, 600, 610]);
        assert_eq!(&planes[2][..], &[600, 610, 700, 710]);
    }

    #[test]
    fn a_crop_reads_the_picture_it_names() {
        // the same surface, the 2x2 picture at (2, 1)
        let f = to_frame(&plane(), 24, 2, (2, 1, 2, 1), ColorInfo::REC709, (1, 1)).unwrap();
        let PixelData::Yuv16 { planes, .. } = &f.data else { panic!("16-bit planes") };
        assert_eq!(&planes[0][..], &[111, 112]);
        assert_eq!((&planes[1][..], &planes[2][..]), (&[610][..], &[710][..]));
    }

    #[test]
    fn surfaces_too_small_or_odd_are_errors() {
        let plane = plane();
        for crop in [(0, 0, 5, 2), (1, 0, 2, 2), (0, 1, 4, 2), (0, 0, 4, 3), (0, 0, 0, 2)] {
            assert!(to_frame(&plane, 24, 2, crop, ColorInfo::REC709, (1, 1)).is_err(), "{crop:?}");
        }
        // rows narrower than the picture
        assert!(to_frame(&plane, 12, 2, (0, 0, 4, 2), ColorInfo::REC709, (1, 1)).is_err());
        assert!(to_frame(&plane[..24], 24, 2, (0, 0, 4, 2), ColorInfo::REC709, (1, 1)).is_err());
    }

    #[test]
    fn a_level_takes_every_second_row_and_pair() {
        // 4x2 at level 1 is the 2x1 picture of row 0's first pair (the second pair, 11/12/510/610,
        // is skipped, and so is the whole second row)
        let f = to_frame_at_level(&plane(), 24, 2, (0, 0, 4, 2), 1, ColorInfo::REC709, (1, 1)).unwrap();
        assert_eq!((f.width, f.height), (2, 1));
        let PixelData::Yuv16 { planes, chroma, bits, .. } = &f.data else { panic!("16-bit planes") };
        assert_eq!((*chroma, *bits), (Chroma::C422, 10));
        assert_eq!(&planes[0][..], &[1, 2]);
        assert_eq!(&planes[1][..], &[500]);
        assert_eq!(&planes[2][..], &[600]);
    }

    #[test]
    fn a_level_wider_than_the_picture_is_an_error() {
        // 4 pixels allow level 1 (2 pixels); level 2 halves it to 1, which is not a 4:2:2 picture
        for level in [2, 3, 4, 9] {
            assert!(to_frame_at_level(&plane(), 24, 2, (0, 0, 4, 2), level, ColorInfo::REC709, (1, 1)).is_err(), "level {level}");
        }
        // level 0 is the whole picture, as `to_frame` reads it
        let f = to_frame_at_level(&plane(), 24, 2, (0, 0, 4, 2), 0, ColorInfo::REC709, (1, 1)).unwrap();
        assert_eq!((f.width, f.height), (4, 2));
    }

    #[test]
    fn a_level_skips_pairs_across_the_row() {
        // 8x2: four pairs per row; at level 1 the picture is 4x1 and keeps pairs 0 and 2
        let mut plane = Vec::new();
        for row in 0..2u16 {
            for group in 0..4u16 {
                let base = 100 * row + 10 * group;
                for value in [base + 1, 500 + base, base + 2, 600 + base] {
                    plane.extend_from_slice(&(value << SHIFT).to_le_bytes());
                }
            }
        }
        let f = to_frame_at_level(&plane, 32, 2, (0, 0, 8, 2), 1, ColorInfo::REC709, (1, 1)).unwrap();
        let PixelData::Yuv16 { planes, .. } = &f.data else { panic!("16-bit planes") };
        assert_eq!((f.width, f.height), (4, 1));
        assert_eq!(&planes[0][..], &[1, 2, 21, 22]);
        assert_eq!(&planes[1][..], &[500, 520]);
        assert_eq!(&planes[2][..], &[600, 620]);
    }
}
