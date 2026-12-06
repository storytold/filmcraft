//! How much memory one CPU render of a frame holds at its peak, estimated from the project alone
//! (no decoding, no pixels).
//!
//! An export renders a batch of frames at once, one per worker. What bounds it so far is the size of
//! the *finished* frames (the exporter's in-flight budget), but the images that produce a
//! frame can be far larger: a 3840×2160 clip scaled by Motion to anything over half size is decoded,
//! colour managed, run through its effects and transformed as a full 4K float image (133 MB), several
//! times over, on every worker at once (#1443). [`frame_working_set`] lets the exporter size its
//! batch to that.
//!
//! The estimate follows `seq_canvas` track by track: the output canvas, plus the largest
//! single layer (layers are drawn one after another and handed back to the pool, so only one is
//! alive besides the canvas). A layer of media costs its decoded picture, the float image at the
//! decimation the renderer will choose (`decimation`), one working copy of it when something works
//! on it (effects, opacity masks, the second picture of a frame blend) and the layer placed on an
//! output-sized image unless it already is one. A frame blend also holds the second decoded picture,
//! and Optical Flow the frame it synthesises while both pictures are alive. A graphic drawn with
//! effects or masks is rasterised at its layer size and gets the same working copy. It is an upper
//! bound for the common cases, not an exact count: the decoder may hand back an already reduced
//! picture, and a few effects hold more than one copy at their peak (a Gaussian blur's vertical pass
//! holds two transposed ones).

use filmcraft_project::{ClipId, ItemId, ItemKind, Project, Sequence, TrackItem};
use filmcraft_time::Tick;

use filmcraft_geom::Affine;

use crate::{
    MAX_NEST_DEPTH, RenderOptions, decimation, identity_placement, info_interpolation, layer_scale, motion_matrix, output_size, source_par, source_size,
};

/// Bytes of one pixel of a working image (premultiplied linear `f32` RGBA).
const IMAGE_PX: u64 = 16;

/// Bytes of one source pixel as decoded, at most: the largest layout a decoder hands back is 16-bit
/// 4:4:4 Y'CbCr with an alpha plane (four full-resolution `u16` planes). Without alpha it is 6, 8-bit
/// RGBA 4 and 16-bit 4:2:0 3, so this overstates those a little rather than understate the largest.
/// Float stills and image sequences take [`DECODED_FLOAT_PX`].
const DECODED_PX: u64 = 8;

/// Bytes of one decoded pixel of OpenEXR, Radiance HDR and DNG media (`f32` RGBA): an image
/// sequence of them decodes a frame of this size for every frame.
const DECODED_FLOAT_PX: u64 = 16;

/// Bytes of one `w` x `h` working image (premultiplied linear `f32` RGBA), saturating.
pub fn image_bytes(w: usize, h: usize) -> u64 {
    u64::try_from(w).unwrap_or(u64::MAX).saturating_mul(u64::try_from(h).unwrap_or(u64::MAX)).saturating_mul(IMAGE_PX)
}

/// The estimated peak bytes of a CPU render of sequence `seq_id` at timeline `t` (see the module
/// docs). 0 when there is no such sequence.
pub fn frame_working_set(project: &Project, seq_id: ItemId, t: Tick, opts: RenderOptions) -> u64 {
    project.sequence(seq_id).map_or(0, |seq| sequence_bytes(project, seq, t, opts, None))
}

/// `seq_canvas` estimated: every enabled track, or with `only` that one track, enabled or not (a
/// multi-camera clip's angle).
fn sequence_bytes(project: &Project, seq: &Sequence, t: Tick, opts: RenderOptions, only: Option<usize>) -> u64 {
    let (w, h) = output_size(seq, opts.scale);
    let canvas = image_bytes(w, h);
    if opts.depth > MAX_NEST_DEPTH {
        return canvas;
    }
    let mut peak = 0u64;
    for (ti, track) in seq.video_tracks.iter().enumerate() {
        if only.is_some_and(|o| o != ti) || (!track.enabled && only.is_none()) {
            continue;
        }
        if let Some(tr) = track.transitions.iter().find(|tr| tr.range().contains(t)) {
            // the picture below, both sides on output-sized images and their mix, besides the
            // larger side's own layer while it is drawn
            let side = |id: Option<ClipId>| id.and_then(|id| track.item(id)).filter(|i| i.enabled).map_or(0, |i| item_bytes(project, seq, i, t, opts));
            let sides = side(tr.from).max(side(tr.to));
            peak = peak.max(canvas.saturating_mul(3).saturating_add(sides));
            continue;
        }
        if let Some(item) = track.item_at(t).filter(|i| i.enabled) {
            peak = peak.max(item_bytes(project, seq, item, t, opts));
        }
    }
    canvas.saturating_add(peak)
}

/// One clip's layer at its peak, its output-sized placement included.
fn item_bytes(project: &Project, seq: &Sequence, item: &TrackItem, t: Tick, opts: RenderOptions) -> u64 {
    let (w, h) = output_size(seq, opts.scale);
    let placed = image_bytes(w, h);
    let (Some(pi), Some(src)) = (project.item(item.item), source_size(project, item.item)) else { return 0 };
    let mt = item.effect_time_at(t);
    let motion = motion_matrix(seq, item, src, source_par(project, item.item), mt);
    let want = layer_scale(&motion, opts.scale);
    let (sw, sh) = (src.0 as usize, src.1 as usize);
    match &pi.kind {
        ItemKind::Media(_) | ItemKind::Subclip { .. } => {
            let n = decimation(src.0 as f32, src.0 as f32 * want).max(1);
            let (lw, lh) = (sw.div_ceil(n), sh.div_ceil(n));
            let layer = image_bytes(lw, lh);
            let media = project.resolve_media(item.item).map(|(_, m, _)| &m.info);
            let float = media.is_some_and(|m| m.decodes_to_float());
            let decoded = u64::from(src.0).saturating_mul(u64::from(src.1)).saturating_mul(if float { DECODED_FLOAT_PX } else { DECODED_PX });
            // a working copy only for effects, opacity masks or a frame blend's second picture,
            // decided as the renderer does from the file the clip shows (a subclip's parent)
            let blend = media.is_some_and(|m| info_interpolation(item, t, m, seq.settings.frame_rate).is_some());
            let worked = (opts.effects && item.has_standard_effects()) || item.has_opacity_masks() || blend;
            let copy = if worked { layer } else { 0 };
            // a frame blend also decodes the second picture; Optical Flow draws its frame while
            // both pictures are alive (`media_image`)
            let flow = if item.time_interpolation == filmcraft_project::TimeInterpolation::OpticalFlow { layer } else { 0 };
            let blended = if blend { decoded.saturating_add(flow) } else { 0 };
            // a layer that is the output already, placed as it is, is mixed (or kept) as it is
            let px = lw as f64 / f64::from(src.0.max(1));
            let s = f64::from(opts.scale);
            let m = Affine::scale(s, s).then_apply(&motion).then_apply(&Affine::scale(1.0 / px, 1.0 / px));
            let placed = if (lw, lh) == (w, h) && identity_placement(&m) { 0 } else { placed };
            decoded.saturating_add(layer).saturating_add(copy).saturating_add(blended).saturating_add(placed)
        }
        ItemKind::Sequence(nested) => {
            let sub = RenderOptions { scale: want, depth: opts.depth.saturating_add(1), ..opts };
            // The nested render hands back its canvas as the layer. Its effects then work on a copy
            // of that canvas, after everything else the nested render held has gone back to the pool.
            let (nw, nh) = output_size(nested, want);
            let ft = item.source_time_at(t);
            // a multi-camera clip draws its angle's track only, or nothing (`base_layer`)
            let rendered = match item.multicam_angle(nested) {
                Some(angle) => match nested.angle_video_track_index(angle) {
                    Some(ti) => sequence_bytes(project, nested, ft, sub, Some(ti)),
                    None => image_bytes(nw, nh),
                },
                None => sequence_bytes(project, nested, ft, sub, None),
            };
            let worked = (opts.effects && item.has_standard_effects()) || item.has_opacity_masks();
            let with_copy = if worked { image_bytes(nw, nh).saturating_mul(2) } else { 0 };
            rendered.max(with_copy).saturating_add(placed)
        }
        ItemKind::Graphic { .. } => {
            // without effects or masks the vectors are drawn straight onto the output-sized layer
            // (`item_layer_ex`); with them, rasterised at the layer size and worked on like media
            let (gw, gh) = (((sw as f32 * want).ceil() as usize).max(1), ((sh as f32 * want).ceil() as usize).max(1));
            let worked = (opts.effects && item.has_standard_effects()) || item.has_opacity_masks();
            let copy = if worked { image_bytes(gw, gh) } else { 0 };
            image_bytes(gw, gh).saturating_add(copy).saturating_add(placed)
        }
        // a script has no picture: `source_size` is `None` for it, so it never gets here
        ItemKind::Script(_) => 0,
        // the picture below, its adjusted copy and the opacity weight, all output-sized; a Motion
        // that leaves part of the output uncovered adds the output-sized region, built from a
        // frame-sized image and then read into one `f32` of coverage per pixel (`adjustment_region`)
        ItemKind::AdjustmentLayer { .. } => {
            let three = placed.saturating_mul(3);
            if crate::adjustment_covers_output(seq, item, project, mt, opts.scale, w, h) {
                return three;
            }
            let s = f64::from(opts.scale);
            let (fw, fh) = (((f64::from(src.0) * s).round() as usize).max(1), ((f64::from(src.1) * s).round() as usize).max(1));
            let coverage = placed / 4;
            three.saturating_add(placed).saturating_add(image_bytes(fw, fh).max(coverage))
        }
    }
}
