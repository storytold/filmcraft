use super::{ExportError, IndexedParallelIterator, ParallelIterator, ParallelSliceMut, Result};

/// A YUV matrix's luma coefficients: `kr` for red and `kb` for blue (green is the remainder).
#[derive(Clone, Copy, Debug)]
pub struct Matrix {
    pub kr: f32,
    pub kb: f32,
}

impl Matrix {
    pub const fn new(kr: f32, kb: f32) -> Self {
        Self { kr, kb }
    }
}

/// The 10-bit 4:4:4 output planes of [`to_yuv444_10`]; `alpha` is filled when present.
pub struct Planes444<'a> {
    pub y: &'a mut [u16],
    pub cb: &'a mut [u16],
    pub cr: &'a mut [u16],
    pub alpha: Option<&'a mut [u16]>,
}

/// Limited-range 10-bit 4:4:4 with matrix (Kr, Kb) from straight RGBA8, or from encoded R'G'B'
/// floats (3 per pixel) when `hdr` is given. `alpha` (full range, 0 = transparent) takes the
/// RGBA8 alpha; it is opaque where `rgba` holds none (HDR frames, which carry no RGBA8).
pub fn to_yuv444_10(rgba: &[u8], hdr: Option<&[f32]>, w: usize, h: usize, m: Matrix, planes: Planes444<'_>) {
    let Matrix { kr, kb } = m;
    let Planes444 { y, cb, cr, alpha } = planes;
    let (w, n) = (w.max(1), w.saturating_mul(h));
    let kg = 1.0 - kr - kb;
    let (sb, sr) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
    let rgb_at = |i: usize| -> [f32; 3] {
        match hdr {
            Some(f) => f.get(i * 3..i * 3 + 3).map_or([0.0; 3], |p| [p[0], p[1], p[2]]),
            None => rgba.get(i * 4..i * 4 + 3).map_or([0.0; 3], |p| [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]),
        }
    };
    y.par_chunks_mut(w).zip(cb.par_chunks_mut(w).zip(cr.par_chunks_mut(w))).enumerate().for_each(|(row, (yr, (cbr, crr)))| {
        for (x, (yv, (cbv, crv))) in yr.iter_mut().zip(cbr.iter_mut().zip(crr.iter_mut())).enumerate() {
            let [r, g, b] = rgb_at(row * w + x);
            let yy = kr * r + kg * g + kb * b;
            *yv = (64.0 + 876.0 * yy).round().clamp(4.0, 1019.0) as u16;
            *cbv = (512.0 + 896.0 * (b - yy) / sb).round().clamp(4.0, 1019.0) as u16;
            *crv = (512.0 + 896.0 * (r - yy) / sr).round().clamp(4.0, 1019.0) as u16;
        }
    });
    if let Some(a) = alpha {
        for (i, dst) in a.iter_mut().enumerate().take(n) {
            *dst = rgba.get(i * 4 + 3).map_or(1023, |&v| ((v as u32 * 1023 + 127) / 255) as u16);
        }
    }
}

/// BT.709 limited-range 10-bit 4:2:2 from straight RGBA8 (chroma averaged horizontally). Planes
/// are filled row by row for the rows `rgba` holds; a source shorter than `w * h` pixels leaves the
/// rest untouched.
pub fn rgba_to_yuv422_10(rgba: &[u8], w: usize, h: usize, y: &mut [u16], cb: &mut [u16], cr: &mut [u16]) {
    if !covers(rgba.len(), w, 1, 4) {
        return;
    }
    let cw = w.div_ceil(2);
    // per-code tables of exactly the products the formula takes: `c / 255.0` and `k * (c / 255.0)`
    let unit: [f32; 256] = std::array::from_fn(|c| c as f32 / 255.0);
    let (kr, kg, kb): ([f32; 256], [f32; 256], [f32; 256]) =
        (std::array::from_fn(|c| 0.2126 * unit[c]), std::array::from_fn(|c| 0.7152 * unit[c]), std::array::from_fn(|c| 0.0722 * unit[c]));
    let scratch = || (vec![0f32; w], vec![0f32; w]);
    y.par_chunks_mut(w).zip(cb.par_chunks_mut(cw).zip(cr.par_chunks_mut(cw))).take(h).enumerate().for_each_init(
        scratch,
        |(us, vs), (row, (yr, (cbr, crr)))| {
            let Some(src) = rgba.get(row * w * 4..(row + 1) * w * 4) else { return };
            for (p, (yo, (u, v))) in src.as_chunks::<4>().0.iter().zip(yr.iter_mut().zip(us.iter_mut().zip(vs.iter_mut()))) {
                let (pr, pg, pb) = (usize::from(p[0]), usize::from(p[1]), usize::from(p[2]));
                let yy = kr[pr] + kg[pg] + kb[pb];
                *yo = code10(64.0 + 876.0 * yy);
                *u = (unit[pb] - yy) / 1.8556;
                *v = (unit[pr] - yy) / 1.5748;
            }
            chroma422_10(us, vs, cbr, crr);
        },
    );
}

/// Limited-range 10-bit 4:2:2 from encoded R'G'B' floats with matrix (Kr, Kb). Planes are filled
/// row by row for the rows `rgb` holds, as [`rgba_to_yuv422_10`].
pub fn rgbf_to_yuv422_10(rgb: &[f32], w: usize, h: usize, m: Matrix, y: &mut [u16], cb: &mut [u16], cr: &mut [u16]) {
    if !covers(rgb.len(), w, 1, 3) {
        return;
    }
    let Matrix { kr, kb } = m;
    let cw = w.div_ceil(2);
    let kg = 1.0 - kr - kb;
    let (sb, sr) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
    let scratch = || (vec![0f32; w], vec![0f32; w]);
    y.par_chunks_mut(w).zip(cb.par_chunks_mut(cw).zip(cr.par_chunks_mut(cw))).take(h).enumerate().for_each_init(
        scratch,
        |(us, vs), (row, (yr, (cbr, crr)))| {
            let Some(src) = rgb.get(row * w * 3..(row + 1) * w * 3) else { return };
            for (p, (yo, (u, v))) in src.as_chunks::<3>().0.iter().zip(yr.iter_mut().zip(us.iter_mut().zip(vs.iter_mut()))) {
                let (r, g, b) = (p[0], p[1], p[2]);
                let yy = kr * r + kg * g + kb * b;
                *yo = code10(64.0 + 876.0 * yy);
                *u = (b - yy) / sb;
                *v = (r - yy) / sr;
            }
            chroma422_10(us, vs, cbr, crr);
        },
    );
}

/// One row's 4:2:2 chroma codes from its per-pixel chroma differences: each pair averaged (an odd
/// last column with itself).
fn chroma422_10(us: &[f32], vs: &[f32], cbr: &mut [u16], crr: &mut [u16]) {
    let last = us.len().saturating_sub(1);
    for (cx, (co, ro)) in cbr.iter_mut().zip(crr.iter_mut()).enumerate() {
        let (a, b) = (cx * 2, (cx * 2 + 1).min(last));
        let (Some(&u0), Some(&u1), Some(&v0), Some(&v1)) = (us.get(a), us.get(b), vs.get(a), vs.get(b)) else { break };
        *co = code10(512.0 + 896.0 * ((u0 + u1) * 0.5));
        *ro = code10(512.0 + 896.0 * ((v0 + v1) * 0.5));
    }
}

/// `x.round().clamp(4.0, 1019.0) as u16` without the `roundf` call, as [`code8`] does for 8 bits.
#[inline(always)]
fn code10(x: f32) -> u16 {
    if x.is_nan() {
        return 0;
    }
    ((x + 0.5) as i32).clamp(4, 1019) as u16
}

/// `x.round().clamp(1.0, 254.0) as u8` for the finite values the conversions produce, without
/// the `roundf` call. For `0.5 <= x < 2^23` the sum `x + 0.5` is a multiple of the spacing of
/// `x` and never rounds up across an integer, so truncating it rounds half away from zero
/// exactly as `round` does; anything below 0.5 clamps to 1 either way. NaN gives 0, as the
/// `round`/`clamp`/`as` chain does.
#[inline(always)]
fn code8(x: f32) -> u8 {
    if x.is_nan() {
        return 0;
    }
    ((x + 0.5) as i32).clamp(1, 254) as u8
}

/// Whether a source of `len` values holds a non-empty `w` x `h` picture of `per_px` values per pixel.
/// The 8-bit conversions size their planes from `w` and `h`, so they check this first: a short
/// source would otherwise allocate planes far larger than the data (or index past its end).
pub(crate) fn covers(len: usize, w: usize, h: usize, per_px: usize) -> bool {
    w > 0 && h > 0 && w.checked_mul(h).and_then(|n| n.checked_mul(per_px)).is_some_and(|n| len >= n)
}

/// BT.709 limited-range 8-bit 4:2:0 from straight RGBA8 (2×2 chroma average).
pub fn rgba_to_yuv420_8(rgba: &[u8], w: usize, h: usize, y: &mut Vec<u8>, u: &mut Vec<u8>, v: &mut Vec<u8>) {
    if !covers(rgba.len(), w, h, 4) {
        y.clear();
        u.clear();
        v.clear();
        return;
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    // per-code tables of exactly the products the formula takes: `c / 255.0` and `k * (c / 255.0)`
    let unit: [f32; 256] = std::array::from_fn(|c| c as f32 / 255.0);
    let (kr, kg, kb): ([f32; 256], [f32; 256], [f32; 256]) =
        (std::array::from_fn(|c| 0.2126 * unit[c]), std::array::from_fn(|c| 0.7152 * unit[c]), std::array::from_fn(|c| 0.0722 * unit[c]));
    // Per row: gather the luma sums, then the vectorisable part (codes, chroma differences) over
    // whole rows, then add the differences pairwise in the order the per-pixel loop added them.
    let rows_init = || (vec![0f32; w], vec![0f32; w], vec![0f32; w], vec![0f32; cw], vec![0f32; cw]);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each_init(
        rows_init,
        |(ty, tb, tr, us, vs), (cy, (yr, (ur, vr)))| {
            let rows = yr.len() / w;
            us.fill(0.0);
            vs.fill(0.0);
            for (dy, yrow) in yr.chunks_exact_mut(w).enumerate() {
                let row = cy * 2 + dy;
                let Some(src) = rgba.get(row * w * 4..(row + 1) * w * 4) else { continue };
                for (p, (yy, (b, r))) in src.as_chunks::<4>().0.iter().zip(ty.iter_mut().zip(tb.iter_mut().zip(tr.iter_mut()))) {
                    let (pr, pg, pb) = (usize::from(p[0]), usize::from(p[1]), usize::from(p[2]));
                    *yy = kr[pr] + kg[pg] + kb[pb];
                    *b = unit[pb];
                    *r = unit[pr];
                }
                for (o, &yy) in yrow.iter_mut().zip(ty.iter()) {
                    *o = code8(16.0 + 219.0 * yy);
                }
                for (b, &yy) in tb.iter_mut().zip(ty.iter()) {
                    *b = (*b - yy) / 1.8556;
                }
                for (r, &yy) in tr.iter_mut().zip(ty.iter()) {
                    *r = (*r - yy) / 1.5748;
                }
                for (acc, pair) in us.iter_mut().zip(tb.as_chunks::<2>().0) {
                    *acc += pair[0];
                    *acc += pair[1];
                }
                for (acc, pair) in vs.iter_mut().zip(tr.as_chunks::<2>().0) {
                    *acc += pair[0];
                    *acc += pair[1];
                }
                if w % 2 == 1 {
                    // the odd last column has a chroma sample of its own
                    us[cw - 1] += tb[w - 1];
                    vs[cw - 1] += tr[w - 1];
                }
            }
            for (cx, (uo, vo)) in ur.iter_mut().zip(vr.iter_mut()).enumerate() {
                // pixels averaged into this chroma sample: 2 per row (1 in an odd last column), `rows` rows
                let cnt = ((w - 2 * cx).min(2) * rows) as f32;
                *uo = code8(128.0 + 224.0 * us[cx] / cnt);
                *vo = code8(128.0 + 224.0 * vs[cx] / cnt);
            }
        },
    );
}

/// BT.709 limited-range 10-bit 4:2:0 (code values 0..1023) from straight RGBA8, for High 10: the
/// matrix and the 2×2 chroma average keep their precision instead of rounding to 8 bits (Y = 64 +
/// 876·Y', C = 512 + 896·C, codes clamped to 4..1019 like [`rgbf_to_yuv420_10`]). The planes are
/// resized to `w * h` and `ceil(w / 2) * ceil(h / 2)`; an `rgba` slice of the wrong length, a zero
/// size or a size whose arithmetic overflows is an error.
pub fn rgba_to_yuv420_10(rgba: &[u8], w: usize, h: usize, y: &mut Vec<u16>, u: &mut Vec<u16>, v: &mut Vec<u16>) -> Result<()> {
    let bad = || ExportError::Encode(format!("a {w}x{h} picture needs w*h*4 bytes, got {}", rgba.len()));
    let px = w.checked_mul(h).ok_or_else(bad)?;
    if w == 0 || h == 0 || px.checked_mul(4) != Some(rgba.len()) {
        return Err(bad());
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    y.clear();
    y.resize(px, 0);
    u.clear();
    u.resize(cw * ch, 0);
    v.clear();
    v.resize(cw * ch, 0);
    let code = |x: f32| x.round().clamp(4.0, 1019.0) as u16;
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        let mut us = vec![0f32; cw];
        let mut vs = vec![0f32; cw];
        let mut cnt = vec![0f32; cw];
        for (dy, yrow) in yr.chunks_exact_mut(w).enumerate() {
            let row = cy * 2 + dy;
            let Some(src) = rgba.get(row * w * 4..(row + 1) * w * 4) else { continue };
            for (x, (&[r, g, b, _], yo)) in src.as_chunks::<4>().0.iter().zip(yrow.iter_mut()).enumerate() {
                let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
                let yy = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                *yo = code(64.0 + 876.0 * yy);
                if let (Some(a), Some(c), Some(n)) = (us.get_mut(x / 2), vs.get_mut(x / 2), cnt.get_mut(x / 2)) {
                    *a += (b - yy) / 1.8556;
                    *c += (r - yy) / 1.5748;
                    *n += 1.0;
                }
            }
        }
        for (cx, (uo, vo)) in ur.iter_mut().zip(vr.iter_mut()).enumerate() {
            let n = cnt.get(cx).copied().unwrap_or(1.0).max(1.0);
            *uo = code(512.0 + 896.0 * us.get(cx).copied().unwrap_or(0.0) / n);
            *vo = code(512.0 + 896.0 * vs.get(cx).copied().unwrap_or(0.0) / n);
        }
    });
    Ok(())
}

/// Limited-range 8-bit 4:2:0 from encoded R'G'B' floats with matrix (Kr, Kb).
pub fn rgbf_to_yuv420_8(rgb: &[f32], w: usize, h: usize, m: Matrix, y: &mut Vec<u8>, u: &mut Vec<u8>, v: &mut Vec<u8>) {
    if !covers(rgb.len(), w, h, 3) {
        y.clear();
        u.clear();
        v.clear();
        return;
    }
    let Matrix { kr, kb } = m;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let kg = 1.0 - kr - kb;
    let (sb, sr) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
    y.resize(w * h, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        let rows = yr.len() / w;
        let mut us = vec![0f32; cw];
        let mut vs = vec![0f32; cw];
        let mut cnt = vec![0f32; cw];
        for dy in 0..rows {
            let row = cy * 2 + dy;
            let src = &rgb[row * w * 3..(row + 1) * w * 3];
            for x in 0..w {
                let (r, g, b) = (src[x * 3], src[x * 3 + 1], src[x * 3 + 2]);
                let yy = kr * r + kg * g + kb * b;
                yr[dy * w + x] = (16.0 + 219.0 * yy).round().clamp(1.0, 254.0) as u8;
                us[x / 2] += (b - yy) / sb;
                vs[x / 2] += (r - yy) / sr;
                cnt[x / 2] += 1.0;
            }
        }
        for cx in 0..cw {
            ur[cx] = (128.0 + 224.0 * us[cx] / cnt[cx]).round().clamp(1.0, 254.0) as u8;
            vr[cx] = (128.0 + 224.0 * vs[cx] / cnt[cx]).round().clamp(1.0, 254.0) as u8;
        }
    });
}

/// Limited-range 10-bit 4:2:0 (code values 0..1023, not MSB-aligned) from encoded R'G'B' floats with
/// matrix (Kr, Kb): Y = 64 + 876·Y', C = 512 + 896·C, chroma averaged over each 2x2 block (one pixel
/// or pair at an odd edge). `rgb` is 3 floats per pixel; NaN counts as 0, infinities and
/// out-of-range values clamp to 0..1 first, and codes clamp to 4..1019 like [`rgbf_to_yuv422_10`]
/// (so black is 64, peak white 940 and the chroma of any colour stays within 64..960).
/// The planes are resized to `w * h` and `ceil(w / 2) * ceil(h / 2)`. A `rgb` slice of the wrong
/// length, a zero size or a size whose arithmetic overflows is an error.
pub fn rgbf_to_yuv420_10(rgb: &[f32], w: usize, h: usize, m: Matrix, y: &mut Vec<u16>, u: &mut Vec<u16>, v: &mut Vec<u16>) -> Result<()> {
    let Matrix { kr, kb } = m;
    let bad = || ExportError::Encode(format!("a {w}x{h} HDR picture needs w*h*3 floats, got {}", rgb.len()));
    let px = w.checked_mul(h).ok_or_else(bad)?;
    if w == 0 || h == 0 || px.checked_mul(3) != Some(rgb.len()) {
        return Err(bad());
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let kg = 1.0 - kr - kb;
    let (sb, sr) = (2.0 * (1.0 - kb), 2.0 * (1.0 - kr));
    y.clear();
    y.resize(px, 0);
    u.clear();
    u.resize(cw * ch, 0);
    v.clear();
    v.resize(cw * ch, 0);
    let unit = |x: f32| if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) };
    let code = |x: f32| x.round().clamp(4.0, 1019.0) as u16;
    y.par_chunks_mut(w * 2).zip(u.par_chunks_mut(cw).zip(v.par_chunks_mut(cw))).enumerate().for_each(|(cy, (yr, (ur, vr)))| {
        let rows = yr.len() / w;
        let mut us = vec![0f32; cw];
        let mut vs = vec![0f32; cw];
        let mut cnt = vec![0f32; cw];
        for (dy, yrow) in yr.chunks_exact_mut(w).enumerate().take(rows) {
            let row = cy * 2 + dy;
            let Some(src) = rgb.get(row * w * 3..(row + 1) * w * 3) else { continue };
            for (x, (&[r, g, b], yo)) in src.as_chunks::<3>().0.iter().zip(yrow.iter_mut()).enumerate() {
                let (r, g, b) = (unit(r), unit(g), unit(b));
                let yy = kr * r + kg * g + kb * b;
                *yo = code(64.0 + 876.0 * yy);
                if let (Some(a), Some(c), Some(n)) = (us.get_mut(x / 2), vs.get_mut(x / 2), cnt.get_mut(x / 2)) {
                    *a += (b - yy) / sb;
                    *c += (r - yy) / sr;
                    *n += 1.0;
                }
            }
        }
        for (cx, (uo, vo)) in ur.iter_mut().zip(vr.iter_mut()).enumerate() {
            let n = cnt.get(cx).copied().unwrap_or(1.0).max(1.0);
            *uo = code(512.0 + 896.0 * us.get(cx).copied().unwrap_or(0.0) / n);
            *vo = code(512.0 + 896.0 * vs.get(cx).copied().unwrap_or(0.0) / n);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The straightforward float formula `rgba_to_yuv420_8` must reproduce bit for bit.
    fn reference_420_8(rgba: &[u8], w: usize, h: usize) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (mut y, mut u, mut v) = (vec![0u8; w * h], vec![0u8; cw * ch], vec![0u8; cw * ch]);
        for cy in 0..ch {
            let mut us = vec![0f32; cw];
            let mut vs = vec![0f32; cw];
            let mut cnt = vec![0f32; cw];
            for row in cy * 2..(cy * 2 + 2).min(h) {
                for x in 0..w {
                    let p = &rgba[(row * w + x) * 4..];
                    let (r, g, b) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
                    let yy = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    y[row * w + x] = (16.0 + 219.0 * yy).round().clamp(1.0, 254.0) as u8;
                    us[x / 2] += (b - yy) / 1.8556;
                    vs[x / 2] += (r - yy) / 1.5748;
                    cnt[x / 2] += 1.0;
                }
            }
            for cx in 0..cw {
                u[cy * cw + cx] = (128.0 + 224.0 * us[cx] / cnt[cx]).round().clamp(1.0, 254.0) as u8;
                v[cy * cw + cx] = (128.0 + 224.0 * vs[cx] / cnt[cx]).round().clamp(1.0, 254.0) as u8;
            }
        }
        (y, u, v)
    }

    fn check(rgba: &[u8], w: usize, h: usize) {
        let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
        rgba_to_yuv420_8(rgba, w, h, &mut y, &mut u, &mut v);
        let (ry, ru, rv) = reference_420_8(rgba, w, h);
        assert!(y == ry, "{w}x{h}: luma differs");
        assert!(u == ru, "{w}x{h}: Cb differs");
        assert!(v == rv, "{w}x{h}: Cr differs");
    }

    #[test]
    fn code8_rounds_like_round_around_every_half() {
        for n in 0..300 {
            let half = n as f32 + 0.5;
            let mut x = half;
            let mut down = half;
            for _ in 0..64 {
                for v in [x, down] {
                    assert_eq!(code8(v), v.round().clamp(1.0, 254.0) as u8, "{v}");
                }
                x = f32::from_bits(x.to_bits() + 1);
                down = f32::from_bits(down.to_bits() - 1);
            }
        }
        for v in [-3.0f32, -0.5, -0.0, 0.0, 0.25, 0.49999997, 0.5, 1.0, 253.5, 254.49998, 1e9, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(code8(v), v.round().clamp(1.0, 254.0) as u8, "{v}");
        }
    }

    #[test]
    fn yuv420_8_matches_the_float_formula_for_every_colour() {
        // 4096 x 4096 holds each of the 2^24 colours once; neighbouring colours share chroma
        let (w, h) = (4096, 4096);
        let mut rgba = vec![255u8; w * h * 4];
        for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p[0] = (i >> 16) as u8;
            p[1] = (i >> 8) as u8;
            p[2] = i as u8;
        }
        check(&rgba, w, h);
    }

    #[test]
    fn yuv420_8_matches_the_float_formula_at_odd_sizes() {
        let mut seed = 0x9e37_79b9u32;
        for (w, h) in [(1, 1), (2, 2), (3, 5), (17, 9), (64, 33), (1921, 3)] {
            let rgba: Vec<u8> = (0..w * h * 4)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed >> 24) as u8
                })
                .collect();
            check(&rgba, w, h);
        }
        // the extremes, where rounding and clamping meet
        for c in [[0u8, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0], [0, 255, 255], [255, 0, 255]] {
            let rgba: Vec<u8> = (0..6 * 4).flat_map(|_| [c[0], c[1], c[2], 255]).collect();
            check(&rgba, 6, 4);
        }
    }

    /// The per-pixel float formula `rgba_to_yuv422_10` (`rgb: false`) and `rgbf_to_yuv422_10`
    /// (`rgb: true`, matrix `m`) must reproduce bit for bit.
    fn reference_422_10(px: &[[f32; 3]], w: usize, h: usize, m: Option<Matrix>) -> (Vec<u16>, Vec<u16>, Vec<u16>) {
        let cw = w.div_ceil(2);
        let (mut y, mut u, mut v) = (vec![0u16; w * h], vec![0u16; cw * h], vec![0u16; cw * h]);
        let (kr, kb) = m.map_or((0.2126, 0.0722), |m| (m.kr, m.kb));
        let kg = if m.is_some() { 1.0 - kr - kb } else { 0.7152 };
        let (sb, sr) = if m.is_some() { (2.0 * (1.0 - kb), 2.0 * (1.0 - kr)) } else { (1.8556, 1.5748) };
        for row in 0..h {
            let mut us = vec![0f32; w];
            let mut vs = vec![0f32; w];
            for x in 0..w {
                let [r, g, b] = px[row * w + x];
                let yy = kr * r + kg * g + kb * b;
                y[row * w + x] = (64.0 + 876.0 * yy).round().clamp(4.0, 1019.0) as u16;
                us[x] = (b - yy) / sb;
                vs[x] = (r - yy) / sr;
            }
            for cx in 0..cw {
                let (a, b2) = (cx * 2, (cx * 2 + 1).min(w - 1));
                u[row * cw + cx] = (512.0 + 896.0 * ((us[a] + us[b2]) * 0.5)).round().clamp(4.0, 1019.0) as u16;
                v[row * cw + cx] = (512.0 + 896.0 * ((vs[a] + vs[b2]) * 0.5)).round().clamp(4.0, 1019.0) as u16;
            }
        }
        (y, u, v)
    }

    fn check_422_10(rgba: &[u8], w: usize, h: usize) {
        let cw = w.div_ceil(2);
        let (mut y, mut u, mut v) = (vec![0u16; w * h], vec![0u16; cw * h], vec![0u16; cw * h]);
        rgba_to_yuv422_10(rgba, w, h, &mut y, &mut u, &mut v);
        let px: Vec<[f32; 3]> = rgba.as_chunks::<4>().0.iter().map(|p| [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0]).collect();
        let (ry, ru, rv) = reference_422_10(&px, w, h, None);
        assert!(y == ry, "{w}x{h}: luma differs");
        assert!(u == ru, "{w}x{h}: Cb differs");
        assert!(v == rv, "{w}x{h}: Cr differs");
    }

    #[test]
    fn code10_rounds_like_round_around_every_half() {
        for n in 0..1100 {
            let half = n as f32 + 0.5;
            let (mut x, mut down) = (half, half);
            for _ in 0..64 {
                for v in [x, down] {
                    assert_eq!(code10(v), v.round().clamp(4.0, 1019.0) as u16, "{v}");
                }
                x = f32::from_bits(x.to_bits() + 1);
                down = f32::from_bits(down.to_bits() - 1);
            }
        }
        for v in [-3.0f32, -0.5, -0.0, 0.0, 3.49, 3.5, 1019.0, 1019.5, 1e9, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(code10(v), v.round().clamp(4.0, 1019.0) as u16, "{v}");
        }
    }

    #[test]
    fn yuv422_10_matches_the_float_formula_for_every_colour() {
        let (w, h) = (4096, 4096);
        let mut rgba = vec![255u8; w * h * 4];
        for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p[0] = (i >> 16) as u8;
            p[1] = (i >> 8) as u8;
            p[2] = i as u8;
        }
        check_422_10(&rgba, w, h);
    }

    fn noise(n: usize, seed: &mut u32) -> Vec<u8> {
        (0..n)
            .map(|_| {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                (*seed >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn yuv422_10_matches_the_float_formula_at_odd_sizes() {
        let mut seed = 0x9e37_79b9u32;
        for (w, h) in [(1, 1), (2, 2), (3, 5), (17, 9), (64, 33), (1921, 3)] {
            check_422_10(&noise(w * h * 4, &mut seed), w, h);
        }
        for c in [[0u8, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 0], [0, 0, 255]] {
            let rgba: Vec<u8> = (0..7 * 3).flat_map(|_| [c[0], c[1], c[2], 255]).collect();
            check_422_10(&rgba, 7, 3);
        }
    }

    #[test]
    fn float_yuv422_10_matches_the_float_formula() {
        let mut seed = 0x1234_5678u32;
        let m = Matrix::new(0.2627, 0.0593);
        for (w, h) in [(1, 1), (5, 3), (64, 9), (1921, 2)] {
            // out of range, NaN and infinities clamp in the code step, as before
            let mut px: Vec<[f32; 3]> = noise(w * h * 3, &mut seed).as_chunks::<3>().0.iter().map(|p| p.map(|c| c as f32 / 200.0 - 0.1)).collect();
            if let Some(p) = px.first_mut() {
                *p = [f32::NAN, f32::INFINITY, -1.0];
            }
            let rgb: Vec<f32> = px.iter().flatten().copied().collect();
            let cw = w.div_ceil(2);
            let (mut y, mut u, mut v) = (vec![0u16; w * h], vec![0u16; cw * h], vec![0u16; cw * h]);
            rgbf_to_yuv422_10(&rgb, w, h, m, &mut y, &mut u, &mut v);
            let (ry, ru, rv) = reference_422_10(&px, w, h, Some(m));
            assert!(y == ry && u == ru && v == rv, "{w}x{h}: float 4:2:2 differs");
        }
    }

    /// A source shorter than its size used to index past its end (a panic in the export thread).
    #[test]
    fn yuv422_10_from_a_short_source_converts_only_the_rows_it_holds() {
        let (w, h) = (4, 3);
        let (mut y, mut u, mut v) = (vec![7u16; w * h], vec![7u16; 2 * h], vec![7u16; 2 * h]);
        rgba_to_yuv422_10(&[255; 4 * 4 + 5], w, h, &mut y, &mut u, &mut v);
        assert_eq!(&y[..4], &[940; 4]);
        assert!(y[4..].iter().all(|&c| c == 7), "rows past the source stay untouched");
        rgbf_to_yuv422_10(&[0.0; 3 * 4 + 1], w, h, Matrix::new(0.2126, 0.0722), &mut y, &mut u, &mut v);
        assert_eq!(&y[..4], &[64; 4]);
        rgba_to_yuv422_10(&[], 0, 0, &mut y, &mut u, &mut v);
        rgba_to_yuv422_10(&[0; 4], usize::MAX, 2, &mut y, &mut u, &mut v);
    }

    /// Conversion time of one 1080p frame. Run with `cargo test --release -p filmcraft-export
    /// convert::tests::yuv422_10_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn yuv422_10_speed() {
        let (w, h) = (1920, 1080);
        let rgba = noise(w * h * 4, &mut 0x4242_4242u32);
        let (mut y, mut u, mut v) = (vec![0u16; w * h], vec![0u16; w / 2 * h], vec![0u16; w / 2 * h]);
        let t = web_time::Instant::now();
        for _ in 0..50 {
            rgba_to_yuv422_10(&rgba, w, h, &mut y, &mut u, &mut v);
        }
        eprintln!("rgba_to_yuv422_10 1080p: {:.2} ms", t.elapsed().as_secs_f64() * 1e3 / 50.0);
    }
}

#[cfg(test)]
mod short_source_tests {
    use super::*;

    #[test]
    fn a_source_shorter_than_its_size_converts_to_nothing_without_allocating_the_planes() {
        let (mut y, mut u, mut v) = (vec![1u8; 4], vec![1u8; 4], vec![1u8; 4]);
        // a huge claimed size over a tiny source: no plane is sized from it
        rgba_to_yuv420_8(&[0; 16], 1 << 30, 1 << 30, &mut y, &mut u, &mut v);
        assert!(y.is_empty() && u.is_empty() && v.is_empty());
        let m = Matrix { kr: 0.2126, kb: 0.0722 };
        rgbf_to_yuv420_8(&[0.0; 6], usize::MAX, 2, m, &mut y, &mut u, &mut v);
        assert!(y.is_empty());
        rgbf_to_yuv420_8(&[0.0; 6], 2, 2, m, &mut y, &mut u, &mut v);
        assert!(y.is_empty(), "2 x 2 needs 12 floats");
        rgba_to_yuv420_8(&[0; 16], 0, 4, &mut y, &mut u, &mut v);
        assert!(y.is_empty());
        // a full-size source still converts
        rgba_to_yuv420_8(&[128; 16], 2, 2, &mut y, &mut u, &mut v);
        assert_eq!((y.len(), u.len(), v.len()), (4, 1, 1));
    }
}
