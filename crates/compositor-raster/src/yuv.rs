//! 8-bit BT.709 limited-range 4:2:0, the H.264 export's input. Shared by the export and by the
//! GPU compositor's tests, which hold its kernel to this function.

use rayon::prelude::*;

/// `v / 255` for every 8-bit `v` (the same values as dividing).
pub const UNIT8: [f32; 256] = {
    let mut t = [0.0; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = i as f32 / 255.0;
        i += 1;
    }
    t
};

/// `v.round()` for `0 <= v < 2^23`, the range the colour conversions round in: truncation and
/// the fraction are exact there, so this is `f32::round` without its libm call.
#[inline(always)]
pub fn round_pos(v: f32) -> f32 {
    let t = v as u32 as f32;
    if v - t >= 0.5 { t + 1.0 } else { t }
}

/// Convert two full, even-width RGBA8 rows to limited-range BT.709.
/// Supply two rows of Y and one half-width row each of U and V.
/// `quantize` takes a code in 8-bit units before rounding and scaling.
/// Accumulate each chroma cell in raster order. Regrouping the sums
/// can change which way a half-step rounds.
pub fn yuv420_row_pair<T>(rgba: &[u8], y: &mut [T], u: &mut [T], v: &mut [T], quantize: impl Fn(f32) -> T) {
    let (top, bottom) = rgba.split_at(rgba.len() / 2);
    let (yt, yb) = y.split_at_mut(y.len() / 2);
    let src = top.as_chunks::<8>().0.iter().zip(bottom.as_chunks::<8>().0);
    let dst = yt.as_chunks_mut::<2>().0.iter_mut().zip(yb.as_chunks_mut::<2>().0);
    for (((a, b), (ya, yb)), (u, v)) in src.zip(dst).zip(u.iter_mut().zip(v)) {
        let (mut cb, mut cr) = (0.0, 0.0);
        for (row, luma) in [(a, ya), (b, yb)] {
            for (pixel, out) in row.as_chunks::<4>().0.iter().zip(luma) {
                let (r, g, b) = (UNIT8[pixel[0] as usize], UNIT8[pixel[1] as usize], UNIT8[pixel[2] as usize]);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                *out = quantize(16.0 + 219.0 * l);
                cb += (b - l) / 1.8556;
                cr += (r - l) / 1.5748;
            }
        }
        *u = quantize(128.0 + 224.0 * cb / 4.0);
        *v = quantize(128.0 + 224.0 * cr / 4.0);
    }
}

/// BT.709 limited-range 8-bit 4:2:0 from RGBA8 (2×2 chroma average; alpha ignored).
pub fn rgba_to_yuv420(rgba: &[u8], w: usize, h: usize, y: &mut Vec<u8>, u: &mut Vec<u8>, v: &mut Vec<u8>) {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    // Limited-range codes are in 16..=240. Here adding half then truncating
    // is exact for rounding, unlike for arbitrary inputs below 1.
    let code = |v: f32| (v + 0.5).clamp(1.0, 254.0) as u8;
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        if w.is_multiple_of(2) && h.is_multiple_of(2) {
            // Limited-range codes are in [16, 240], so adding half and truncating
            // rounds exactly as round_pos without needing the safety clamp.
            yuv420_row_pair(&rgba[cy * 8 * w..][..8 * w], yr, ur, vr, |x| (x + 0.5) as u8);
            return;
        }
        let mut acc = vec![(0f32, 0f32, 0f32); cw];
        for (dy, yrow) in yr.chunks_exact_mut(w).enumerate() {
            let src = &rgba[(cy * 2 + dy) * w * 4..][..w * 4];
            for (x, (s, yo)) in src.as_chunks::<4>().0.iter().zip(yrow.iter_mut()).enumerate() {
                let (r, g, b) = (UNIT8[s[0] as usize], UNIT8[s[1] as usize], UNIT8[s[2] as usize]);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                *yo = code(16.0 + 219.0 * l);
                let a = &mut acc[x / 2];
                a.0 += (b - l) / 1.8556;
                a.1 += (r - l) / 1.5748;
                a.2 += 1.0;
            }
        }
        for (cx, a) in acc.iter().enumerate() {
            ur[cx] = code(128.0 + 224.0 * a.0 / a.2);
            vr[cx] = code(128.0 + 224.0 * a.1 / a.2);
        }
    });
}

/// The H.264 export's planes of `img` over `bg` (opaque): Y, then U and V, as
/// [`crate::Image::to_rgba8_over`] + [`rgba_to_yuv420`] produce them.
pub fn yuv420_over(img: &crate::Image, bg: [f32; 3]) -> Vec<u8> {
    let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
    rgba_to_yuv420(&img.to_rgba8_over(bg), img.width as usize, img.height as usize, &mut y, &mut u, &mut v);
    y.extend_from_slice(&u);
    y.extend_from_slice(&v);
    y
}

#[test]
fn yuv_rounds_half_codes_up_on_single_pixel_edges() {
    // Each RGB triple puts one channel exactly on a half-code boundary.
    let (mut y, mut u, mut v) = (vec![], vec![], vec![]);
    for (rgb, channel, half) in [([166, 168, 0], 0, 149.5f32), ([127, 60, 56], 1, 119.5), ([77, 76, 0], 2, 131.5)] {
        let [r, g, b] = rgb;
        rgba_to_yuv420(&[r, g, b, 255], 1, 1, &mut y, &mut u, &mut v);
        assert_eq!([y[0], u[0], v[0]][channel], half.round() as u8);
    }
}
