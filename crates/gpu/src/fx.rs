//! The GPU effect stage: standard effects of a plan layer ([`LayerFx`]) run in WGSL (`fx.wgsl`).
//!
//! A layer with effects is first drawn from its source (YUV planes or RGBA, through the
//! compositor's own `fs` shader, so decoding is the same as for a plain layer) into a working
//! texture of the size the CPU decodes it at; each [`FxOp`] then runs as compute passes that
//! ping-pong between two working textures (three for Unsharp Mask, which keeps the original; six
//! for Wonder Glow, which keeps the original while its combine reads it and blurs three copies of
//! the highlights);
//! the last one is drawn into the accumulator with the layer's matrix, opacity and blend mode
//! like any RGBA layer. Working textures are `Rgba32Float` (the CPU reference's precision) and
//! pooled per size and trimmed at the end of an outermost frame to the largest number of
//! targets any layer of the frame asked for at each size; layers without effects never touch
//! any of this.
//!
//! Box blurs (Gaussian Blur, Camera Blur, the blur inside Unsharp / Sharpen) run per pixel for
//! radii up to [`BOX_PER_PIXEL_MAX`] and as a running sum per row / column above, so a huge
//! radius costs O(1) per pixel like on the CPU (radii are capped by `gaussian_boxes`).

use std::collections::HashMap;

use filmcraft_render::gpufx::FxOp;
use filmcraft_render::plan::LayerFx;

/// Working texture format.
pub(crate) const FX_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Float;
/// Box radii up to this many pixels are summed per output pixel; larger ones as a running sum.
pub const BOX_PER_PIXEL_MAX: u32 = 32;

const OP_BRIGHTNESS_CONTRAST: u32 = 1;
const OP_PROC_AMP: u32 = 2;
const OP_TINT: u32 = 3;
const OP_BLACK_WHITE: u32 = 4;
const OP_COLOR_BALANCE: u32 = 5;
const OP_LEAVE_COLOR: u32 = 6;
const OP_CHANGE_TO_COLOR: u32 = 7;
const OP_COLOR_PASS: u32 = 8;
const OP_GAMMA: u32 = 9;
const OP_LEVELS: u32 = 10;
const OP_EXTRACT: u32 = 11;
const OP_INVERT: u32 = 12;
const OP_INVERT_ALPHA: u32 = 13;
const OP_POSTERIZE: u32 = 14;
const OP_ASC_CDL: u32 = 15;
const OP_CHANNEL_MIX: u32 = 16;
const OP_COLOR_REPLACE: u32 = 17;
const OP_ALPHA_ADJUST: u32 = 18;
const OP_VIGNETTE: u32 = 19;
const OP_BOX: u32 = 20;
const OP_DIRECTIONAL: u32 = 22;
const OP_UNSHARP: u32 = 23;
const OP_CROP: u32 = 24;
const OP_RESAMPLE: u32 = 25;
const OP_HFLIP: u32 = 26;
const OP_VFLIP: u32 = 27;
const OP_MIRROR: u32 = 28;
const OP_OFFSET: u32 = 29;
const OP_VIDEO_LIMITER: u32 = 30;
const OP_LUMETRI: u32 = 31;
const OP_BOKEH_DOWN: u32 = 32;
const OP_BOKEH_BOOST: u32 = 33;
const OP_BOKEH: u32 = 34;
const OP_BOKEH_UP: u32 = 35;
const OP_THREE_WAY: u32 = 36;
const OP_GLOW_HIGHLIGHT: u32 = 37;
const OP_GLOW_ACCUMULATE: u32 = 38;
const OP_GLOW_COMBINE: u32 = 39;

type Target = (wgpu::Texture, wgpu::TextureView);

/// What an outermost frame asked of the per-size working-texture pool: the largest target
/// count requested at each size. Pure bookkeeping (no device), so it is unit tested alone.
#[derive(Default)]
struct PoolLedger {
    max: HashMap<(u32, u32), usize>,
}

impl PoolLedger {
    /// Start an outermost frame: the previous frame's requests are gone.
    fn begin(&mut self) {
        self.max.clear();
    }

    /// Record a request for `n` targets at `size`.
    fn request(&mut self, size: (u32, u32), n: usize) {
        self.max.entry(size).and_modify(|m| *m = (*m).max(n)).or_insert(n);
    }

    /// Drop the sizes the frame did not use and trim each used size to the largest count the
    /// frame asked for.
    fn trim<T>(&self, pool: &mut HashMap<(u32, u32), Vec<T>>) {
        pool.retain(|k, v| match self.max.get(k) {
            Some(&m) => {
                v.truncate(m);
                true
            }
            None => false,
        });
    }
}

pub(crate) struct FxStage {
    px: wgpu::ComputePipeline,
    run: wgpu::ComputePipeline,
    bgl: wgpu::BindGroupLayout,
    /// Draws a layer's source into a working texture (`composite.wgsl` `fs`, no blending).
    source: wgpu::RenderPipeline,
    pool: HashMap<(u32, u32), Vec<Target>>,
    /// What the current (outermost) frame requested, for the trim at [`end_frame`](Self::end_frame).
    ledger: PoolLedger,
    /// Open [`begin_frame`](Self::begin_frame)s.
    frames: u32,
    /// Working textures created so far (a steady stream of frames creates none).
    created: u64,
}

/// One compute pass of a job.
struct Dispatch {
    run: bool,
    bg: wgpu::BindGroup,
    groups: (u32, u32),
}

/// The recorded work of one layer's effects (bind groups made; recorded into the frame's encoder
/// right before the layer is drawn, so layers can share pooled textures).
pub(crate) struct FxJob {
    source_bg: wgpu::BindGroup,
    source_target: wgpu::TextureView,
    dispatches: Vec<Dispatch>,
    /// The texture holding the result.
    pub(crate) result: wgpu::TextureView,
    pub(crate) result_texture: wgpu::Texture,
}

/// One Wonder Glow chain's phase. Routing is decided by [`route`], which keeps the passes
/// distinct from the targets they read (a storage write cannot share one with a read) — the
/// highlight writes a fresh target, the blur passes ping-pong between two scratch targets, and
/// the weighted sum alternates between two accumulators, so an accumulate never writes where it
/// reads.
#[derive(Clone, Copy, PartialEq, Debug)]
enum GlowPhase {
    Highlight,
    Blur,
    Accumulate,
    Combine,
}

/// One pass before texture routing: entry point, op code, integer and float parameters.
struct Step {
    run: bool,
    code: u32,
    i1: [u32; 4],
    p: [f32; 24],
    /// Unsharp combine: reads the blurred image and the original.
    combine: bool,
    /// A blur pass of Unsharp Mask (the original stays untouched until the combine).
    unsharp_blur: bool,
    /// Bokeh Blur's gather: its kernel (`filmcraft_render::vfx::bokeh_kernel`), read as the aux
    /// texture.
    kernel: Vec<(i32, i32, f32)>,
    /// A Wonder Glow chain's phase (routing decided by `route()`), or None for any other pass.
    glow: Option<GlowPhase>,
}

fn step(code: u32, i1: [u32; 4], p: &[f32]) -> Step {
    let mut q = [0.0; 24];
    for (d, s) in q.iter_mut().zip(p) {
        *d = *s;
    }
    Step { run: false, code, i1, p: q, combine: false, unsharp_blur: false, kernel: Vec::new(), glow: None }
}

/// One pass's routing: the texture indices it reads and the index it writes. The source is target 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PassRoute {
    /// The texture this pass reads.
    src: usize,
    /// The optional second texture it reads (the combine of an Unsharp reads the original; a
    /// glow combine reads the weighted sum). `None`: none (a kernel texture or the dummy).
    aux: Option<usize>,
    /// The texture this pass writes.
    dst: usize,
}

/// Route every pass of a chain to its target indices — the same routing [`job`] uses, as a pure
/// function so the index arithmetic is checkable without a device. Returns `(n, routes)`: the
/// number of targets the chain needs and one route per pass. `None` if the target set cannot
/// hold the chain.
fn route(all: &[Step]) -> Option<(usize, Vec<PassRoute>)> {
    // Wonder Glow needs six targets: the original (kept while the combine reads it), the highlights,
    // two scratch targets for the ping-pong blur passes and two accumulators (an accumulate never
    // writes where it reads); an Unsharp combine needs three; anything else needs two.
    let n = if all.iter().any(|s| s.glow.is_some()) {
        6
    } else if all.iter().any(|s| s.combine) {
        3
    } else {
        2
    };
    let mut cur = 0usize;
    // Unsharp: the image its blur started from (kept until the combine)
    let mut orig: Option<usize> = None;
    // Wonder Glow routing
    let mut glow_source: Option<usize> = None;
    let mut glow_hi: Option<usize> = None;
    let mut glow_scratch = [0usize; 2];
    let mut glow_acc = [0usize; 2];
    let mut glow_acc_write = 0usize;
    let mut glow_final_acc: Option<usize> = None;
    let mut glow_scratch_next = 0usize;
    // whether the next blur pass (or the next empty-group accumulate) starts from the highlights
    // image: every radii group is an independent blurred copy of the same highlights
    let mut glow_expect_hi = false;
    let mut routes = Vec::with_capacity(all.len());
    for s in all {
        // (an Unsharp without blur passes, radius 0, combines the original with itself)
        if (s.unsharp_blur || s.combine) && orig.is_none() {
            orig = Some(cur);
        }
        let (src, dst, aux) = match s.glow {
            Some(GlowPhase::Highlight) => {
                let hi = (0..n).find(|k| *k != cur)?;
                let rest: Vec<usize> = (0..n).filter(|k| *k != cur && *k != hi).collect();
                glow_scratch = [rest[0], rest[1]];
                glow_acc = [rest[2], rest[3]];
                glow_acc_write = 0;
                glow_final_acc = None;
                glow_source = Some(cur);
                glow_hi = Some(hi);
                glow_scratch_next = glow_scratch[0];
                glow_expect_hi = true;
                (cur, hi, None)
            }
            Some(GlowPhase::Blur) => {
                // the first blur pass of a group reads the highlights image, the rest read the
                // pass before them
                let src = if glow_expect_hi { glow_hi? } else { cur };
                glow_expect_hi = false;
                let dst = glow_scratch_next;
                glow_scratch_next = if glow_scratch_next == glow_scratch[0] { glow_scratch[1] } else { glow_scratch[0] };
                (src, dst, None)
            }
            Some(GlowPhase::Accumulate) => {
                let write = glow_acc_write;
                let dst = glow_acc[write];
                let aux = if s.i1[0] == 0 { Some(glow_acc[1 - write]) } else { None };
                // the first accumulate initialises the sum; later ones read the previous
                // accumulator; either way the next group starts from the highlights again
                let src = if glow_expect_hi { glow_hi? } else { cur };
                glow_expect_hi = true;
                glow_final_acc = Some(dst);
                glow_acc_write = 1 - write;
                (src, dst, aux)
            }
            Some(GlowPhase::Combine) => {
                let src = glow_source?;
                let acc = glow_final_acc?;
                let dst = glow_scratch_next;
                (src, dst, Some(acc))
            }
            None => {
                let keep = if s.unsharp_blur || s.combine { orig } else { None };
                let aux = if s.combine { keep } else { None };
                (cur, (0..n).find(|k| *k != cur && Some(*k) != keep)?, aux)
            }
        };
        routes.push(PassRoute { src, aux, dst });
        cur = dst;
        if s.combine {
            orig = None;
        }
    }
    Some((n, routes))
}

/// Texels a row of a kernel texture holds.
const KERNEL_ROW: usize = 64;

/// Bokeh Blur's kernel as a texture: entry `k` at (`k` % [`KERNEL_ROW`], `k` / [`KERNEL_ROW`]),
/// (dx, dy, weight, 0). At most 2500 entries: 40 rows.
fn kernel_texture(device: &wgpu::Device, queue: &wgpu::Queue, kernel: &[(i32, i32, f32)]) -> wgpu::TextureView {
    let rows = kernel.len().div_ceil(KERNEL_ROW).max(1);
    let mut texels = vec![0f32; rows * KERNEL_ROW * 4];
    for (t, &(dx, dy, wt)) in texels.as_chunks_mut::<4>().0.iter_mut().zip(kernel) {
        *t = [dx as f32, dy as f32, wt, 0.0];
    }
    let size = wgpu::Extent3d { width: KERNEL_ROW as u32, height: rows as u32, depth_or_array_layers: 1 };
    let t = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("filmcraft-fx-kernel"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let bytes: Vec<u8> = texels.iter().flat_map(|v| v.to_le_bytes()).collect();
    queue.write_texture(
        t.as_image_copy(),
        &bytes,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some((KERNEL_ROW * 16) as u32), rows_per_image: Some(rows as u32) },
        size,
    );
    t.create_view(&Default::default())
}

/// Box passes along x (vertical = false) or y for the radii (radius 0 is a no-op on the CPU).
fn boxes(radii: &[u32], vertical: bool, repeat: bool, out: &mut Vec<Step>) {
    for &r in radii.iter().filter(|r| **r > 0) {
        let mut s = step(OP_BOX, [r, repeat as u32, vertical as u32, 0], &[]);
        s.run = r > BOX_PER_PIXEL_MAX;
        out.push(s);
    }
}

/// The passes of an op on a `w`×`h` working image (empty: no-op). Unsharp's blur passes come
/// first, then the combine.
fn steps(op: &FxOp, w: u32, h: u32) -> Vec<Step> {
    let mut out = Vec::new();
    match op {
        FxOp::BrightnessContrast { br, co } => out.push(step(OP_BRIGHTNESS_CONTRAST, [0; 4], &[*br, *co])),
        FxOp::ProcAmp { br, co, hue, sat } => out.push(step(OP_PROC_AMP, [0; 4], &[*br, *co, *hue, *sat])),
        FxOp::Tint { black, white, amount } => {
            out.push(step(OP_TINT, [0; 4], &[black[0], black[1], black[2], *amount, white[0], white[1], white[2]]));
        }
        FxOp::BlackWhite => out.push(step(OP_BLACK_WHITE, [0; 4], &[])),
        FxOp::ColorBalance { sh, md, hi, preserve } => {
            out.push(step(OP_COLOR_BALANCE, [*preserve as u32, 0, 0, 0], &[sh[0], sh[1], sh[2], 0.0, md[0], md[1], md[2], 0.0, hi[0], hi[1], hi[2]]))
        }
        FxOp::ThreeWay { sh, md, hi, range, sat } => out.push(step(
            OP_THREE_WAY,
            [op.is_identity_three_way() as u32, 0, 0, 0],
            &[sh[0], sh[1], sh[2], sh[3], md[0], md[1], md[2], md[3], hi[0], hi[1], hi[2], hi[3], range[0], range[1], range[2], range[3], *sat],
        )),
        FxOp::LeaveColor { amount, key_hue, tol, soft } => out.push(step(OP_LEAVE_COLOR, [0; 4], &[*amount, *key_hue, *tol, *soft])),
        FxOp::ChangeToColor { from_hue, to_hue, tol, soft } => out.push(step(OP_CHANGE_TO_COLOR, [0; 4], &[*from_hue, *to_hue, *tol, *soft])),
        FxOp::ColorPass { key, sim, reverse } => out.push(step(OP_COLOR_PASS, [*reverse as u32, 0, 0, 0], &[key[0], key[1], key[2], *sim])),
        FxOp::Gamma { g } => out.push(step(OP_GAMMA, [0; 4], &[*g])),
        FxOp::Levels { ib, iw, ob, ow, g } => out.push(step(OP_LEVELS, [0; 4], &[*ib, *iw, *ob, *ow, *g])),
        FxOp::Extract { lo, hi, soft, invert } => out.push(step(OP_EXTRACT, [*invert as u32, 0, 0, 0], &[*lo, *hi, *soft])),
        FxOp::Invert { channel: 4, blend } => out.push(step(OP_INVERT_ALPHA, [0; 4], &[*blend])),
        FxOp::Invert { channel, blend } => out.push(step(OP_INVERT, [*channel, 0, 0, 0], &[*blend])),
        FxOp::Posterize { n } => out.push(step(OP_POSTERIZE, [0; 4], &[*n])),
        FxOp::Gaussian { rx, ry, repeat } => {
            boxes(rx, false, *repeat, &mut out);
            boxes(ry, true, *repeat, &mut out);
        }
        FxOp::DirectionalBlur { dx, dy, steps } => {
            if *steps >= 2 {
                out.push(step(OP_DIRECTIONAL, [*steps, 0, 0, 0], &[*dx, *dy]));
            }
        }
        FxOp::Bokeh { levels, boost, threshold, sides, rot, rr, rings } => {
            if *rings > 0 {
                // `vfx::bokeh` on the top-left part of the working textures: each halving writes
                // the half-size image there, the boost and the gather work in place, and the
                // last pass scales it back up to the whole image.
                let (mut ww, mut wh) = (w, h);
                for _ in 0..*levels {
                    out.push(step(OP_BOKEH_DOWN, [ww, wh, 0, 0], &[]));
                    (ww, wh) = ((ww / 2).max(1), (wh / 2).max(1));
                }
                if *boost > 0.0 {
                    out.push(step(OP_BOKEH_BOOST, [ww, wh, 0, 0], &[*boost, *threshold]));
                }
                let kernel = filmcraft_render::vfx::bokeh_kernel(*sides, *rot, *rr, *rings);
                let mut gather = step(OP_BOKEH, [ww, wh, kernel.len() as u32, 0], &[]);
                gather.kernel = kernel;
                out.push(gather);
                if *levels > 0 {
                    // `Image::transformed` by scale(w / ww, h / wh): its inverse, in f64 as there
                    let m = filmcraft_geom::Affine::scale(w as f64 / ww as f64, h as f64 / wh as f64);
                    if let Some(inv) = m.inverse() {
                        out.push(step(OP_BOKEH_UP, [ww, wh, 0, 0], &[inv.a as f32, inv.d as f32, inv.e as f32, inv.f as f32]));
                    }
                }
            }
        }
        FxOp::Unsharp { rx, ry, amount, threshold } => {
            boxes(rx, false, true, &mut out);
            boxes(ry, true, true, &mut out);
            for s in &mut out {
                s.unsharp_blur = true;
            }
            let mut s = step(OP_UNSHARP, [0; 4], &[*amount, *threshold]);
            s.combine = true;
            out.push(s);
        }
        FxOp::Crop { x0, x1, y0, y1, feather } => out.push(step(OP_CROP, [0; 4], &[*x0, *x1, *y0, *y1, *feather])),
        FxOp::Resample(r) => {
            let op = if (r.opacity - 1.0).abs() < 1e-6 { 1.0 } else { r.opacity };
            match &r.inv {
                Some(m) => out.push(step(OP_RESAMPLE, r.rect, &[m.a as f32, m.b as f32, m.c as f32, m.d as f32, m.e as f32, m.f as f32, op, 1.0])),
                None => out.push(step(OP_RESAMPLE, [0; 4], &[0.0; 8])),
            }
        }
        FxOp::HFlip => out.push(step(OP_HFLIP, [0; 4], &[])),
        FxOp::VFlip => out.push(step(OP_VFLIP, [0; 4], &[])),
        FxOp::Mirror { cx, cy, nx, ny } => out.push(step(OP_MIRROR, [0; 4], &[*cx, *cy, *nx, *ny])),
        FxOp::Offset { dx, dy, blend } => out.push(step(OP_OFFSET, [0; 4], &[*dx, *dy, *blend])),
        FxOp::AscCdl { slope: s, offset: o, power: p, sat } => {
            out.push(step(OP_ASC_CDL, [0; 4], &[s[0], s[1], s[2], *sat, o[0], o[1], o[2], 0.0, p[0], p[1], p[2]]));
        }
        FxOp::ChannelMix { m } => {
            let p: Vec<f32> = m.iter().flatten().copied().collect();
            out.push(step(OP_CHANNEL_MIX, [0; 4], &p));
        }
        FxOp::ColorReplace { sim, solid, target: t, replace: r, replace_hsl: h } => {
            out.push(step(OP_COLOR_REPLACE, [*solid as u32, 0, 0, 0], &[t[0], t[1], t[2], *sim, r[0], r[1], r[2], 0.0, h[0], h[1], h[2]]))
        }
        FxOp::AlphaAdjust { opacity, ignore, invert, mask_only } => {
            out.push(step(OP_ALPHA_ADJUST, [*ignore as u32, *invert as u32, *mask_only as u32, 0], &[*opacity]));
        }
        FxOp::Vignette { amount, midpoint, roundness, feather, target } => {
            if amount.abs() >= 1e-5 {
                out.push(step(OP_VIGNETTE, [0; 4], &[*amount, *midpoint, *roundness, *feather, target[0], target[1], target[2]]));
            }
        }
        FxOp::VideoLimiter { max, comp, axis, warn, warning_color } => {
            out.push(step(OP_VIDEO_LIMITER, [*axis, *warn as u32, 0, 0], &[*max, *comp, warning_color[0], warning_color[1], warning_color[2]]));
        }
        FxOp::WonderGlow { threshold, intensity, saturation, use_color, color, screen, radii, .. } => {
            // Zero intensity multiplies the glow by zero on both paths: return the empty pass
            // list and leave the working image untouched instead of running the glow.
            if *intensity == 0.0 {
                return out;
            }
            // one pointwise pass (highlights + saturation + optional tint) into a temporary
            // target, then three blurred copies — the radii the op was evaluated with, through the
            // same box passes the Gaussian effect runs, radius 0 being a no-op there too — then a
            // combine pass (weighted sum, then additive or screen). The target routing is decided
            // in `route()` (it depends on where this op sits in the chain).
            let mut hi = step(OP_GLOW_HIGHLIGHT, [*use_color as u32, 0, 0, 0], &[*threshold, *saturation, color[0], color[1], color[2]]);
            hi.glow = Some(GlowPhase::Highlight);
            out.push(hi);
            let mut first = true;
            for ((rx, ry), wgt) in radii.iter().zip([0.45f32, 0.35, 0.2]) {
                for &r in rx.iter().filter(|&r| *r > 0) {
                    let mut s = step(OP_BOX, [r, 0, 0, 0], &[]);
                    s.run = r > BOX_PER_PIXEL_MAX;
                    s.glow = Some(GlowPhase::Blur);
                    out.push(s);
                }
                for &r in ry.iter().filter(|&r| *r > 0) {
                    let mut s = step(OP_BOX, [r, 0, 1, 0], &[]);
                    s.run = r > BOX_PER_PIXEL_MAX;
                    s.glow = Some(GlowPhase::Blur);
                    out.push(s);
                }
                let mut acc = step(OP_GLOW_ACCUMULATE, [first as u32, 0, 0, 0], &[wgt]);
                acc.glow = Some(GlowPhase::Accumulate);
                out.push(acc);
                first = false;
            }
            let mut combine = step(OP_GLOW_COMBINE, [*screen as u32, 0, 0, 0], &[*intensity * 1.5]);
            combine.glow = Some(GlowPhase::Combine);
            out.push(combine);
        }
        FxOp::Lumetri {
            gains,
            exposure,
            contrast,
            hl,
            sh,
            wh,
            bl,
            sat,
            creative_on,
            faded,
            vib,
            st,
            ht,
            vignette_on,
            va,
            vmid,
            vround,
            vfeather,
            aspect,
            ..
        } => {
            let ge = [gains[0] * exposure, gains[1] * exposure, gains[2] * exposure];
            let b0 = -bl * 0.15;
            let w0 = 1.0 - wh * 0.15;
            let sh_k = sh * 0.35;
            let hl_k = hl * 0.35;
            let vround_aspect = filmcraft_render::gpufx::lumetri_vignette_aspect(*aspect, *vround);
            let st_k = [(st[0] - 0.5) * 0.3, (st[1] - 0.5) * 0.3, (st[2] - 0.5) * 0.3];
            let ht_k = [(ht[0] - 0.5) * 0.3, (ht[1] - 0.5) * 0.3, (ht[2] - 0.5) * 0.3];

            let p = [
                ge[0],
                ge[1],
                ge[2],
                b0,
                w0,
                sh_k,
                hl_k,
                *contrast,
                *faded,
                *sat,
                *vib,
                *va,
                *vmid,
                *vfeather,
                vround_aspect,
                0.0,
                st_k[0],
                st_k[1],
                st_k[2],
                0.0,
                ht_k[0],
                ht_k[1],
                ht_k[2],
                0.0,
            ];
            out.push(step(OP_LUMETRI, [*creative_on as u32, *vignette_on as u32, 0, 0], &p));
        }
    }
    out
}

impl FxStage {
    /// Whether `device` can run the stage: compute shaders with 16×16 workgroups and a storage
    /// texture (WebGL2-class devices can't; they render effects on the CPU).
    pub(crate) fn supported(device: &wgpu::Device) -> bool {
        let l = device.limits();
        l.max_storage_textures_per_shader_stage >= 1
            && l.max_compute_invocations_per_workgroup >= 256
            && l.max_compute_workgroup_size_x >= 64
            && l.max_compute_workgroup_size_y >= 16
            && l.max_compute_workgroups_per_dimension >= 1
    }

    pub(crate) fn new(device: &wgpu::Device, composite: &wgpu::ShaderModule, layer_bgl: &wgpu::BindGroupLayout) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-fx"),
            source: wgpu::ShaderSource::Wgsl(include_str!("fx.wgsl").into()),
        });
        let tex = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fx"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: FX_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                tex(3),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("fx"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
        let compute = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("fx"),
                layout: Some(&pl),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let spl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fx-source"),
            bind_group_layouts: &[Some(layer_bgl)],
            immediate_size: 0,
        });
        let source = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fx-source"),
            layout: Some(&spl),
            vertex: wgpu::VertexState { module: composite, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: composite,
                entry_point: Some("fs_fx_source"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: FX_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { px: compute("fx_px"), run: compute("fx_run"), bgl, source, pool: HashMap::new(), ledger: PoolLedger::default(), frames: 0, created: 0 }
    }

    /// Start a frame: pooled textures are released or trimmed to the largest count the frame
    /// asked for at each size by [`end_frame`](Self::end_frame). Frames nest (a composite of
    /// several steps is one frame around the layers of each step): the pool is trimmed when the
    /// outermost one ends.
    pub(crate) fn begin_frame(&mut self) {
        if self.frames == 0 {
            self.ledger.begin();
        }
        self.frames = self.frames.saturating_add(1);
    }

    pub(crate) fn end_frame(&mut self) {
        self.frames = self.frames.saturating_sub(1);
        if self.frames == 0 {
            self.ledger.trim(&mut self.pool);
        }
    }

    #[cfg(test)]
    pub(crate) fn created(&self) -> u64 {
        self.created
    }

    /// The textures the pool holds at `size` (tests).
    #[cfg(test)]
    pub(crate) fn pool_count(&self, size: (u32, u32)) -> usize {
        self.pool.get(&size).map_or(0, Vec::len)
    }

    /// No working textures held.
    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.pool.is_empty()
    }

    fn targets(&mut self, device: &wgpu::Device, size: (u32, u32), n: usize) -> Vec<Target> {
        self.ledger.request(size, n);
        let v = self.pool.entry(size).or_default();
        while v.len() < n {
            let t = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("filmcraft-fx"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FX_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = t.create_view(&Default::default());
            v.push((t, view));
            self.created = self.created.saturating_add(1);
        }
        v.iter().take(n).cloned().collect()
    }

    /// Prepare the passes of `fx`, whose source draw uses `source_bg` (a layer bind group whose
    /// uniforms map the frame onto the working image). None when the working image does not fit
    /// in a texture (the layer is then drawn without its effects — never larger than the source
    /// frame, which would not have uploaded either).
    pub(crate) fn job(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        fx: &LayerFx,
        source_bg: wgpu::BindGroup,
        dummy: &wgpu::TextureView,
    ) -> Option<FxJob> {
        let (w, h) = (fx.size.0.max(1), fx.size.1.max(1));
        let max = device.limits().max_texture_dimension_2d;
        if w > max || h > max {
            return None;
        }
        let all: Vec<Step> = fx.ops.iter().flat_map(|op| steps(op, w, h)).collect();
        let (n, routes) = route(&all)?;
        let targets = self.targets(device, (w, h), n);
        let views: Vec<wgpu::TextureView> = targets.iter().map(|t| t.1.clone()).collect();
        let mut dispatches = Vec::with_capacity(all.len());
        for (s, r) in all.iter().zip(&routes) {
            // A storage write cannot share a texture with a read in one dispatch (binding 2 is
            // STORAGE_WRITE_ONLY). The routing must not do it — and must not be able to.
            debug_assert!(r.dst != r.src, "fx pass writes to the texture it reads");
            if let Some(a) = r.aux {
                debug_assert!(r.dst != a, "fx pass writes to the texture it reads as aux");
            }
            let src_view = r.src;
            let (dst, aux_view) = (r.dst, r.aux);
            let kernel = (!s.kernel.is_empty()).then(|| kernel_texture(device, queue, &s.kernel));
            let aux = match aux_view {
                Some(a) => views.get(a)?,
                None => match &kernel {
                    Some(k) => k,
                    None => dummy,
                },
            };
            let mut bytes = Vec::with_capacity(128);
            for v in [s.code, w, h, 0].iter().chain(&s.i1) {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            for v in &s.p {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("fx-u"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buf, 0, &bytes);
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fx"),
                layout: &self.bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(views.get(src_view)?) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(views.get(dst)?) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(aux) },
                ],
            });
            let groups = if s.run {
                let lines = if s.i1[2] != 0 { w } else { h };
                (lines.div_ceil(64), 1)
            } else {
                (w.div_ceil(16), h.div_ceil(16))
            };
            dispatches.push(Dispatch { run: s.run, bg, groups });
        }
        let result = routes.last().map(|r| r.dst).unwrap_or(0);
        Some(FxJob {
            source_bg,
            source_target: views.first()?.clone(),
            dispatches,
            result: views.get(result)?.clone(),
            result_texture: targets.get(result)?.0.clone(),
        })
    }

    /// Record a job (source draw, then its compute passes) into `enc`.
    pub(crate) fn record(&self, enc: &mut wgpu::CommandEncoder, job: &FxJob) {
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fx-source"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &job.source_target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.source);
            pass.set_bind_group(0, &job.source_bg, &[]);
            pass.draw(0..6, 0..1);
        }
        if job.dispatches.is_empty() {
            return;
        }
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("fx"), timestamp_writes: None });
        for d in &job.dispatches {
            pass.set_pipeline(if d.run { &self.run } else { &self.px });
            pass.set_bind_group(0, &d.bg, &[]);
            pass.dispatch_workgroups(d.groups.0, d.groups.1, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_render::gpufx::FxOp;

    fn glow_op(radii: [(Vec<u32>, Vec<u32>); 3]) -> FxOp {
        FxOp::WonderGlow { threshold: 0.3, radius: 40.0, intensity: 0.5, saturation: 1.2, use_color: true, color: [0.9, 0.3, 0.8], screen: false, radii }
    }

    fn assert_route_ok(all: &[Step]) {
        let (n, routes) = route(all).expect("routing is possible");
        // a glow chain needs its six targets; a plain one two or three
        let glow = all.iter().any(|s| s.glow.is_some());
        assert_eq!(n, if glow { 6 } else { 2 });
        assert_eq!(routes.len(), all.len());
        for (i, r) in routes.iter().enumerate() {
            assert!(r.dst != r.src, "pass {i} writes the texture it reads");
            if let Some(a) = r.aux {
                assert!(r.dst != a, "pass {i} writes the texture it reads as aux");
            }
        }
    }

    fn unsharp_op(rx: Vec<u32>, ry: Vec<u32>) -> FxOp {
        FxOp::Unsharp { rx, ry, amount: 1.0, threshold: 0.0 }
    }

    /// [Unsharp Mask]: the original kept while the box passes run, the combine reading it.
    #[test]
    fn route_matches_base_unsharp_mask() {
        let all = steps(&unsharp_op(vec![3], vec![5]), 64, 64);
        let (n, routes) = route(&all).unwrap();
        assert_eq!(n, 3);
        assert_eq!(routes, vec![PassRoute { src: 0, aux: None, dst: 1 }, PassRoute { src: 1, aux: None, dst: 2 }, PassRoute { src: 2, aux: Some(0), dst: 1 },]);
    }

    /// Every ordered pair of {Wonder Glow, Unsharp Mask, Gaussian Blur}: no pass
    /// writes the texture it reads or the texture it reads as aux, and every route stays within
    /// the targets the route asked for.
    #[test]
    fn paired_ops_route_without_a_shared_target() {
        let gaussian = || FxOp::Gaussian { rx: vec![3], ry: vec![5], repeat: true };
        let ops: [(&str, fn() -> FxOp); 3] = [
            ("wonder_glow", || glow_op([(vec![3], vec![5]), (vec![], vec![12]), (vec![40], vec![32])])),
            ("unsharp_mask", || unsharp_op(vec![3], vec![5])),
            ("gaussian_blur", gaussian),
        ];
        for (name_a, op_a) in ops.iter() {
            for (name_b, op_b) in ops.iter() {
                let mut all = steps(&op_a(), 64, 64);
                all.extend(steps(&op_b(), 64, 64));
                let (n, routes) = route(&all).expect("routing is possible");
                assert_eq!(routes.len(), all.len());
                let glow = all.iter().any(|s| s.glow.is_some());
                let need = if glow {
                    6
                } else if all.iter().any(|s| s.combine) {
                    3
                } else {
                    2
                };
                assert_eq!(n, need, "{name_a} + {name_b}: the targets are sufficient");
                for (i, r) in routes.iter().enumerate() {
                    assert!(r.src < n && r.dst < n && r.aux.is_none_or(|a| a < n), "{name_a} + {name_b} pass {i}: route within the targets");
                    assert_ne!(r.dst, r.src, "{name_a} + {name_b} pass {i}: dst == src");
                    if let Some(a) = r.aux {
                        assert_ne!(r.dst, a, "{name_a} + {name_b} pass {i}: dst == aux");
                    }
                }
            }
        }
    }

    /// The glow chain routes without a destination that equals a source or aux.
    #[test]
    fn glow_routing_reads_and_writes_disjoint_targets() {
        let build = |radii: [(Vec<u32>, Vec<u32>); 3]| steps(&glow_op(radii), 67, 41);
        // (a) all three groups blurred, each with several passes
        assert_route_ok(&build([(vec![24, 48], vec![16]), (vec![12], vec![12]), (vec![40], vec![32])]));
        // (b) a tiny radius: the group whose sigma is <= 0.3 has no blur passes at all
        assert_route_ok(&build([(vec![], vec![]), (vec![3, 9], vec![5]), (vec![], vec![])]));
        // (c) the op not first in the chain: a plain op runs ahead of it
        let brightness = FxOp::BrightnessContrast { br: 0.1, co: 0.0 };
        let mut all = steps(&brightness, 67, 41);
        all.extend(build([(vec![24], vec![16]), (vec![12], vec![12]), (vec![40], vec![32])]));
        assert_route_ok(&all);
    }

    /// The per-frame bookkeeping: the largest request at a size wins, each size keeps its own
    /// count, and a new frame starts from nothing.
    #[test]
    fn pool_ledger_keeps_the_largest_request_per_size() {
        let mut b = PoolLedger::default();
        b.begin();
        b.request((64, 36), 6);
        b.request((64, 36), 2);
        b.request((32, 32), 3);
        assert_eq!(b.max.get(&(64, 36)), Some(&6));
        assert_eq!(b.max.get(&(32, 32)), Some(&3));
        b.begin();
        assert!(b.max.is_empty(), "the previous frame's requests are gone");
    }

    /// The trim drops the sizes the frame did not use and trims the used sizes to the largest
    /// request of the frame — the glow-to-Gaussian transition the pool used to keep.
    #[test]
    fn trim_drops_unused_sizes_and_trims_used_ones() {
        let mut b = PoolLedger::default();
        b.begin();
        b.request((64, 36), 2);
        b.request((32, 32), 3);
        let mut pool = HashMap::from([((64, 36), vec![0usize, 1, 2, 3, 4, 5]), ((32, 32), vec![0usize, 1, 2, 3]), ((128, 128), vec![0usize, 1])]);
        b.trim(&mut pool);
        assert_eq!(pool.len(), 2, "the size the frame never used is dropped");
        assert_eq!(pool[&(64, 36)].as_slice(), &[0, 1], "the glow frame's six targets trim to two");
        assert_eq!(pool[&(32, 32)].as_slice(), &[0, 1, 2], "the unsharp frame's four trim to three");
        assert!(!pool.contains_key(&(128, 128)));
    }
}
