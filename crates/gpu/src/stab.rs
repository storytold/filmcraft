#![allow(dead_code)]
//! GPU stages of the Warp Stabilizer analysis: the prefilter of the analysis frames
//! (`filmcraft_render::vfx::smooth_gray`) and the ECC-like refinement of each step
//! (`filmcraft_render::track::refine_similarity`), compute passes in WGSL with the CPU functions
//! as the reference (tests compare the two). [`install_stabilizer`] hands them to the render
//! crate, which falls back to its CPU code when no device is available or `FILMCRAFT_STAB_GPU=0`.
//!
//! Both stages keep their working buffers per frame size in a small pool and write into them
//! with `queue.write_buffer`: allocating and filling fifteen buffers per call (which is what the
//! first version did) cost more than the computation — 21 ms per prefilter against ~40 ms of CPU
//! work. The refinement loop (12 Gauss–Newton steps) is driven entirely from the GPU side, so a
//! pair costs one submission and one 32-byte readback.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_geom::{Affine, Vec2};
use filmcraft_render::Image;
use filmcraft_render::stab_gpu::{self, BlockFrame, StabGpu};
use filmcraft_render::track::{Gray, Prepared, refine_points};
use rayon::prelude::*;

const WG: u32 = 128;
const OP_BINOM_H: u32 = 1;
const OP_BINOM_V: u32 = 2;
const OP_BOX_H: u32 = 3;
const OP_BOX_V: u32 = 4;
const OP_BOX_H_SQ: u32 = 5;
const OP_COMBINE: u32 = 6;
const OP_REFINE: u32 = 7;
const OP_SOLVE: u32 = 8;
/// `OP_LUMA` of `stab.wgsl`: RGBA f32 → gray (luma + sRGB curve).
const OP_LUMA: u32 = 9;
/// Ops of `features.wgsl` (its own numbering: a separate pipeline, same bind group layout).
const OP_TENSOR: u32 = 1;
const OP_NMS: u32 = 2;
/// Most polygon vertices a mask may have for the GPU features (more: the CPU `features`).
const POLY_MAX: usize = 4096;
/// Candidate capacity of the GPU features list: a pair with more local maxima above the
/// threshold falls back to the CPU `features` (the list is sorted and picked there).
const CAND_MAX: usize = 32768;
/// Partial-sum slots per workgroup in the refinement: gradient (4), normal equations (16),
/// point count (1).
const ACC: usize = 21;
/// Box radius of the local contrast normalisation (25×25 window).
const BOX_R: f32 = 12.0;
/// Gauss–Newton iterations of the refinement (as in the CPU loop).
const REFINE_ITERS: usize = 12;
/// Words of one pair's refinement state (see `stab.wgsl`): tx, ty, angle, ln scale, status, the
/// initial ax, ay, angle, ln scale, then padding to 16.
const STATE: usize = 16;
/// Block LK limits: a block has at most `ANALYSIS_BLOCK` pairs over one more distinct frame, the
/// feature slots of a pair are padded to a fixed stride so the buffer pool stays warm.
const LK_BLOCK_FRAMES: usize = 18;
const LK_BLOCK_PAIRS: usize = 24;
const LK_PTS_STRIDE: usize = 512;
/// Resident frame slots of the block frame buffer (D2, §11.4 of the plan): a ring. The analysis
/// pipeline keeps the tracked block (17 frames), two blocks of prepared frames ahead (32) and the
/// prepares in flight (up to 4) alive at once: 53, so 64 slots mean a frame's slot is never
/// rewritten while the frame may still be read (frames are never freed explicitly).
const RESIDENT_FRAMES: usize = 64;
/// Tail slots of the ring reserved for ordinary gray uploads (per-grid counter): resident ids
/// never use them, so a gray upload from another clip cannot overwrite a resident frame.
const SCRATCH_SLOTS: usize = 8;
pub(crate) const RESIDENT_SLOTS: usize = RESIDENT_FRAMES - SCRATCH_SLOTS;

fn storage(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

/// Working buffers of the prefilter for one frame size.
struct PrefilterBufs {
    w: u32,
    h: u32,
    /// The analysis frame as the colour decode left it (RGBA f32, w·h·4 words) for `smooth_rgba`.
    rgba: wgpu::Buffer,
    src: wgpu::Buffer,
    t0: wgpu::Buffer,
    b: wgpu::Buffer,
    h1: wgpu::Buffer,
    mean: wgpu::Buffer,
    h2: wgpu::Buffer,
    mean2: wgpu::Buffer,
    read: wgpu::Buffer,
    /// One uniform per pass (seven): a single `write_buffer` per pass, all before the submit.
    u: [wgpu::Buffer; 7],
    /// Bind groups of the seven passes, in the same order.
    bg: Vec<wgpu::BindGroup>,
    /// The luma pass of `smooth_rgba`: RGBA → `src`, then the seven passes as they are.
    u_luma: wgpu::Buffer,
    bg_luma: wgpu::BindGroup,
}

pub struct GpuStab {
    _instance: Option<wgpu::Instance>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    /// Shi–Tomasi corners (`features.wgsl`), same bind group layout as `pipeline`.
    feat_pipeline: wgpu::ComputePipeline,
    /// Pyramidal LK (`lk.wgsl`), same layout.
    lk_pipeline: wgpu::ComputePipeline,
    /// Pyramid levels of the analysis frames (`pyr.wgsl`), same layout.
    pyr_pipeline: wgpu::ComputePipeline,
    bgl: wgpu::BindGroupLayout,
    dummy_read: wgpu::Buffer,
    dummy_rw: wgpu::Buffer,
    prefilter: Mutex<Vec<PrefilterBufs>>,
    block: Mutex<Vec<std::sync::Arc<Block>>>,
    /// Next resident frame id (ring position = id % RESIDENT_FRAMES).
    resident: std::sync::atomic::AtomicU64,
    /// Frame size of each resident id handed out (for `resident_gray`, the rare CPU fallback).
    resident_dims: Mutex<std::collections::HashMap<u64, (u32, u32)>>,
}

/// Working buffers of one analysis block (stage C, §7.18–7.19 of the plan): the frames of the
/// block go up once as their base levels into `frames` (18 slots, each `frame_words` f32), their
/// pyramids are built next to them on the GPU, and the batch stages share the object: the LK
/// (`tab`/`pts`/`out`), the features (`feat`) and the refinement (`refine`).
/// One analysis block object of a frame size: its buffers and the lock of the stages that share
/// them. The frame ring (`bufs.frames`) is not under that lock: the prepare workers of the next
/// block write their slots while the stages read the frames of the one being tracked (stage 3,
/// §11.4 of the plan) — `stages` guards the working buffers only (pyramid scratch, LK tables,
/// the feature response and the refinement), and the ring slots are disjoint by id.
struct Block {
    bufs: BlockBufs,
    stages: Mutex<()>,
    /// This grid has handed out resident frame ids: it must stay in the pool while they exist.
    resident: std::sync::atomic::AtomicBool,
}

struct BlockBufs {
    w: u32,
    h: u32,
    levels: u32,
    /// f32 words of one frame's levels, packed.
    frame_words: u32,
    /// Levels: (offset within a frame in f32 words, width, height).
    lev: Vec<(u32, u32, u32)>,
    frames: wgpu::Buffer,
    /// Scratch of the pyramid passes: the horizontal binomial in full size, then the level.
    tmp: wgpu::Buffer,
    lo: wgpu::Buffer,
    pyr_u: Vec<wgpu::Buffer>,
    pyr_bg_h: Vec<wgpu::BindGroup>,
    pyr_bg_v: Vec<wgpu::BindGroup>,
    /// LK: `levels` level entries, then `LK_BLOCK_PAIRS` pair entries (u32 bit patterns in f32).
    lk_tab: wgpu::Buffer,
    lk_pts: wgpu::Buffer,
    lk_out: wgpu::Buffer,
    lk_read: wgpu::Buffer,
    lk_u: wgpu::Buffer,
    lk_bg: wgpu::BindGroup,
    feat: Mutex<Option<FeatBlk>>,
    refine: Mutex<Option<RefBlk>>,
    /// Next scratch ring slot for ordinary gray uploads on this grid (never crosses into the
    /// resident slots, and other grids have their own counter).
    next_scratch: std::sync::atomic::AtomicU32,
}

/// Batch features buffers: response, candidates and state of every pair of the block.
struct FeatBlk {
    bw: u32,
    bh: u32,
    poly: wgpu::Buffer,
    /// Per pair: (source offset, response offset, candidate offset, state slot), bit patterns.
    tab: wgpu::Buffer,
    resp: wgpu::Buffer,
    cand: wgpu::Buffer,
    read_cand: wgpu::Buffer,
    state: wgpu::Buffer,
    read_state: wgpu::Buffer,
    u_tensor: wgpu::Buffer,
    u_nms: wgpu::Buffer,
    bg_tensor: wgpu::BindGroup,
    bg_nms: wgpu::BindGroup,
}

/// Batch refinement buffers: the shared point grid, the pairs' frames table, the partial sums,
/// the states.
struct RefBlk {
    npts: usize,
    gpp: usize,
    pts: wgpu::Buffer,
    tab: wgpu::Buffer,
    part: wgpu::Buffer,
    state: wgpu::Buffer,
    read: wgpu::Buffer,
    u_ref: wgpu::Buffer,
    u_solve: wgpu::Buffer,
    bg_ref: wgpu::BindGroup,
    bg_solve: wgpu::BindGroup,
}

/// Levels `Gray::pyramid` builds for a frame of this size: up to four while the last is ≥ 32.
fn pyramid_levels(w: u32, h: u32) -> u32 {
    let (mut lw, mut lh, mut n) = (w, h, 1u32);
    while n < 4 && lw >= 32 && lh >= 32 {
        lw = lw.div_ceil(2);
        lh = lh.div_ceil(2);
        n += 1;
    }
    n
}

impl GpuStab {
    pub fn new(instance: Option<wgpu::Instance>, device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-stab"),
            source: wgpu::ShaderSource::Wgsl(include_str!("stab.wgsl").into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("stab"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                storage(1, true),
                storage(2, true),
                storage(3, true),
                storage(4, true),
                storage(5, false),
                storage(6, false),
                storage(7, false),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("stab"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("stab"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let feat_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-stab-features"),
            source: wgpu::ShaderSource::Wgsl(include_str!("features.wgsl").into()),
        });
        let feat_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("filmcraft-stab-features"),
            layout: Some(&pl),
            module: &feat_shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let lk_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-stab-lk"),
            source: wgpu::ShaderSource::Wgsl(include_str!("lk.wgsl").into()),
        });
        let lk_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("filmcraft-stab-lk"),
            layout: Some(&pl),
            module: &lk_shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let pyr_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("filmcraft-stab-pyr"),
            source: wgpu::ShaderSource::Wgsl(include_str!("pyr.wgsl").into()),
        });
        let pyr_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("filmcraft-stab-pyr"),
            layout: Some(&pl),
            module: &pyr_shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let empty = |label: &str| {
            device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: 64, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false })
        };
        GpuStab {
            _instance: instance.clone(),
            device: device.clone(),
            queue: queue.clone(),
            pipeline,
            feat_pipeline,
            lk_pipeline,
            pyr_pipeline,
            bgl,
            dummy_read: empty("stab-dummy-read"),
            dummy_rw: empty("stab-dummy-rw"),
            prefilter: Mutex::new(Vec::new()),
            block: Mutex::new(Vec::new()),
            resident: std::sync::atomic::AtomicU64::new(1),
            resident_dims: Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn storage_buf(&self, label: &str, bytes: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        use wgpu::util::DeviceExt;
        self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents: bytes, usage })
    }

    fn empty_buf(&self, label: &str, size: u64, usage: wgpu::BufferUsages) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false })
    }

    fn f32_bytes(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn uniform_bytes(dims: [u32; 4], p0: [f32; 4], p1: [f32; 4]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(48);
        for v in dims {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        for v in p0.iter().chain(p1.iter()) {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes
    }

    fn uniform(&self, dims: [u32; 4], p0: [f32; 4], p1: [f32; 4]) -> wgpu::Buffer {
        self.storage_buf("stab-u", &Self::uniform_bytes(dims, p0, p1), wgpu::BufferUsages::UNIFORM)
    }

    /// One bind group for a fixed set of buffers; cached in the pools, because creating one
    /// costs about as much as the pass it feeds (~1 ms in wgpu's validation and tracking).
    #[allow(clippy::too_many_arguments)]
    fn make_bg(
        &self,
        ub: &wgpu::Buffer,
        src: &wgpu::Buffer,
        src2: Option<&wgpu::Buffer>,
        src3: Option<&wgpu::Buffer>,
        pts: Option<&wgpu::Buffer>,
        out: Option<&wgpu::Buffer>,
        partials: Option<&wgpu::Buffer>,
        state: Option<&wgpu::Buffer>,
    ) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("stab"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ub.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: src.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: src2.unwrap_or(&self.dummy_read).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: src3.unwrap_or(&self.dummy_read).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: pts.unwrap_or(&self.dummy_read).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: out.unwrap_or(&self.dummy_rw).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: partials.unwrap_or(&self.dummy_rw).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: state.unwrap_or(&self.dummy_rw).as_entire_binding() },
            ],
        })
    }

    /// Record one pass against an already-filled uniform buffer. The bind group is pushed into
    /// `keep`: wgpu does not hold the resources of a recorded pass alive, so they must outlive
    /// the submission.
    #[allow(clippy::too_many_arguments)]
    fn pass_with(
        &self,
        enc: &mut wgpu::CommandEncoder,
        keep: &mut Vec<wgpu::BindGroup>,
        ub: &wgpu::Buffer,
        src: &wgpu::Buffer,
        src2: Option<&wgpu::Buffer>,
        src3: Option<&wgpu::Buffer>,
        pts: Option<&wgpu::Buffer>,
        out: Option<&wgpu::Buffer>,
        partials: Option<&wgpu::Buffer>,
        state: Option<&wgpu::Buffer>,
        groups: u32,
    ) {
        let bg = self.make_bg(ub, src, src2, src3, pts, out, partials, state);
        keep.push(bg.clone());
        self.record(enc, &bg, groups);
    }

    fn record(&self, enc: &mut wgpu::CommandEncoder, bg: &wgpu::BindGroup, groups: u32) {
        self.record_pipe(enc, &self.pipeline, bg, groups);
    }

    fn record_pipe(&self, enc: &mut wgpu::CommandEncoder, pipe: &wgpu::ComputePipeline, bg: &wgpu::BindGroup, groups: u32) {
        self.record_pipe_xy(enc, pipe, bg, groups, 1);
    }

    fn record_pipe_xy(&self, enc: &mut wgpu::CommandEncoder, pipe: &wgpu::ComputePipeline, bg: &wgpu::BindGroup, gx: u32, gy: u32) {
        let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("stab"), timestamp_writes: None });
        cp.set_pipeline(pipe);
        cp.set_bind_group(0, bg, &[]);
        cp.dispatch_workgroups(gx, gy, 1);
    }

    fn read_u32(&self, buf: &wgpu::Buffer, n: usize, sub: Option<wgpu::SubmissionIndex>) -> Option<Vec<u32>> {
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        if crate::wait_submission_mapped(&self.device, sub, &rx).is_none() {
            buf.unmap();
            return None;
        }
        let data = match slice.get_mapped_range() {
            Ok(d) => d,
            Err(_) => {
                buf.unmap();
                return None;
            }
        };
        let v: Vec<u32> = match bytemuck::try_cast_slice::<u8, u32>(&data) {
            Ok(cast) => cast.to_vec(),
            Err(_) => data.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect(),
        };
        drop(data);
        buf.unmap();
        if v.len() < n {
            return None;
        }
        Some(if v.len() == n { v } else { v[..n].to_vec() })
    }

    fn read_f32(&self, buf: &wgpu::Buffer, n: usize, sub: Option<wgpu::SubmissionIndex>) -> Option<Vec<f32>> {
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        if crate::wait_submission_mapped(&self.device, sub, &rx).is_none() {
            buf.unmap();
            return None;
        }
        let data = match slice.get_mapped_range() {
            Ok(d) => d,
            Err(_) => {
                buf.unmap();
                return None;
            }
        };
        let v: Vec<f32> = match bytemuck::try_cast_slice::<u8, f32>(&data) {
            Ok(cast) => cast.to_vec(),
            Err(_) => data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect(),
        };
        drop(data);
        buf.unmap();
        if v.len() < n {
            return None;
        }
        Some(if v.len() == n { v } else { v[..n].to_vec() })
    }

    fn new_prefilter(&self, w: u32, h: u32) -> PrefilterBufs {
        let size = (w as u64) * (h as u64) * 4;
        let gpu = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        let uni = wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST;
        let u = [
            self.empty_buf("stab-u", 48, uni),
            self.empty_buf("stab-u", 48, uni),
            self.empty_buf("stab-u", 48, uni),
            self.empty_buf("stab-u", 48, uni),
            self.empty_buf("stab-u", 48, uni),
            self.empty_buf("stab-u", 48, uni),
            self.empty_buf("stab-u", 48, uni),
        ];
        let rgba = self.empty_buf("stab-rgba", size * 4, gpu);
        let u_luma = self.empty_buf("stab-u", 48, uni);
        let src = self.empty_buf("stab-src", size, gpu);
        let bg_luma = self.make_bg(&u_luma, &rgba, None, None, None, Some(&src), None, None);
        let mut b = PrefilterBufs {
            w,
            h,
            rgba,
            src,
            t0: self.empty_buf("stab-t0", size, gpu),
            b: self.empty_buf("stab-b", size, gpu),
            h1: self.empty_buf("stab-h1", size, gpu),
            mean: self.empty_buf("stab-mean", size, gpu),
            h2: self.empty_buf("stab-h2", size, gpu),
            mean2: self.empty_buf("stab-mean2", size, gpu),
            read: self.empty_buf("stab-read", size, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ),
            u,
            bg: Vec::new(),
            u_luma,
            bg_luma,
        };
        b.bg = vec![
            // horizontal binomial: src → t0; vertical: t0 → b (blurred)
            self.make_bg(&b.u[0], &b.src, None, None, None, Some(&b.t0), None, None),
            self.make_bg(&b.u[1], &b.t0, None, None, None, Some(&b.b), None, None),
            // box mean of b and of b², each separable: rows then columns
            self.make_bg(&b.u[2], &b.b, None, None, None, Some(&b.h1), None, None),
            self.make_bg(&b.u[3], &b.h1, None, None, None, Some(&b.mean), None, None),
            self.make_bg(&b.u[4], &b.b, None, None, None, Some(&b.h2), None, None),
            self.make_bg(&b.u[5], &b.h2, None, None, None, Some(&b.mean2), None, None),
            // (x − mean) / (std + eps) · gain + offset into t0, which is free again
            self.make_bg(&b.u[6], &b.b, Some(&b.mean), Some(&b.mean2), None, Some(&b.t0), None, None),
        ];
        b
    }

    fn new_block(&self, w: u32, h: u32, levels: u32) -> BlockBufs {
        let mut lev = Vec::with_capacity(levels as usize);
        let (mut lw, mut lh, mut off) = (w, h, 0u32);
        for _ in 0..levels {
            lev.push((off, lw, lh));
            off += lw * lh;
            lw = lw.div_ceil(2).max(1);
            lh = lh.div_ceil(2).max(1);
        }
        let frame_words = off;
        let gpu = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        let rd = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ;
        let uni = wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST;
        let frames = self.empty_buf("blk-frames", RESIDENT_FRAMES as u64 * frame_words as u64 * 4, gpu);
        let tmp = self.empty_buf("blk-tmp", (w as u64) * (h as u64) * 4, gpu);
        let lo = self.empty_buf("blk-lo", lev.get(1).map(|l| l.1 as u64 * l.2 as u64 * 4).unwrap_or(16), gpu);
        // Pyramid uniforms and bind groups, one pair per (frame position in a block, level above
        // 0): the uniforms carry the frame's slot base, so they are rewritten for every block
        // (`record_pyramids`), one buffer per pair so a submission can hold all of them.
        let nl = levels.saturating_sub(1) as usize;
        let mut pyr_u = Vec::with_capacity(LK_BLOCK_FRAMES * nl * 2);
        let mut pyr_bg_h = Vec::with_capacity(LK_BLOCK_FRAMES * nl);
        let mut pyr_bg_v = Vec::with_capacity(LK_BLOCK_FRAMES * nl);
        for _ in 0..LK_BLOCK_FRAMES * nl {
            let uh = self.empty_buf("blk-pyru", 48, uni);
            let uv = self.empty_buf("blk-pyru", 48, uni);
            pyr_bg_h.push(self.make_bg(&uh, &frames, None, None, None, Some(&tmp), None, None));
            pyr_bg_v.push(self.make_bg(&uv, &tmp, None, None, None, Some(&lo), None, None));
            pyr_u.push(uh);
            pyr_u.push(uv);
        }
        let lk_tab = self.empty_buf("lk-tab", (levels as usize + LK_BLOCK_PAIRS) as u64 * 16, gpu);
        let lk_pts = self.empty_buf("lk-pts", (LK_BLOCK_PAIRS * LK_PTS_STRIDE * 8) as u64, gpu);
        let lk_out = self.empty_buf("lk-out", (LK_BLOCK_PAIRS * LK_PTS_STRIDE * 16) as u64, gpu);
        let lk_read = self.empty_buf("lk-read", (LK_BLOCK_PAIRS * LK_PTS_STRIDE * 16) as u64, rd);
        let lk_u = self.empty_buf("lk-u", 48, uni);
        let lk_bg = self.make_bg(&lk_u, &frames, None, Some(&lk_tab), Some(&lk_pts), Some(&lk_out), None, None);
        BlockBufs {
            w,
            h,
            levels,
            frame_words,
            lev,
            frames,
            tmp,
            lo,
            pyr_u,
            pyr_bg_h,
            pyr_bg_v,
            lk_tab,
            lk_pts,
            lk_out,
            lk_read,
            lk_u,
            lk_bg,
            feat: Mutex::new(None),
            refine: Mutex::new(None),
            next_scratch: std::sync::atomic::AtomicU32::new(0),
        }
    }

    /// The one block buffer object of a frame size, shared by every caller (the pairs lane and
    /// the prepare workers run at once): its lock serialises them. One object per frame size is
    /// what keeps the resident frame buffer single — a pool that hands out objects to concurrent
    /// callers made one per thread (5 x 413 MB at the 6K analysis grid: out of memory).
    /// Whether the grid's buffers fit the adapter's limits. An oversized allocation would be a
    /// wgpu validation error, and the process-wide error latch would then disable the GPU stages
    /// for later clips that would fit; a refusal here lets those clips fall back to the CPU only.
    fn block_fits(&self, w: u32, h: u32, levels: u32) -> bool {
        let lim = self.device.limits();
        let mut fw: u64 = 0;
        let (mut lw, mut lh) = (w as u64, h as u64);
        for _ in 0..levels.max(1) {
            fw += lw * lh;
            lw = lw.div_ceil(2);
            lh = lh.div_ceil(2);
        }
        let frames = fw * RESIDENT_FRAMES as u64 * 4;
        let base = w as u64 * h as u64 * 4;
        let bind = lim.max_storage_buffer_binding_size;
        frames <= lim.max_buffer_size && frames <= bind && base <= lim.max_buffer_size && base <= bind
    }

    fn shared_block(&self, w: u32, h: u32, levels: u32) -> Option<std::sync::Arc<Block>> {
        if !self.block_fits(w, h, levels) {
            return None;
        }
        // Grids are kept for reuse, but idle scratch ones are released: each block carries a
        // resident frame ring (hundreds of MB at 6K). A grid that has handed out resident ids is
        // never evicted (the ids are just ring positions: no caller holds the block alive), and a
        // new block is always cached so a resident id always has its buffer in the pool.
        const MAX_IDLE_GRIDS: usize = 2;
        let mut pool = self.block.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = pool.iter().find(|b| b.bufs.w == w && b.bufs.h == h && b.bufs.levels == levels) {
            return Some(b.clone());
        }
        while pool.len() >= MAX_IDLE_GRIDS {
            let idle = pool.iter().position(|b| std::sync::Arc::strong_count(b) == 1 && !b.resident.load(Ordering::Relaxed));
            match idle {
                Some(i) => {
                    pool.remove(i);
                }
                None => break,
            }
        }
        let b = std::sync::Arc::new(Block { bufs: self.new_block(w, h, levels), stages: Mutex::new(()), resident: std::sync::atomic::AtomicBool::new(false) });
        pool.push(b.clone());
        Some(b)
    }

    fn keep_prefilter(pool: &mut Vec<PrefilterBufs>, b: PrefilterBufs) {
        // One idle scratch set per size is enough; extra concurrent sets are dropped instead of
        // accumulating for the life of the process (~78 MB per set at 1560x1040).
        const MAX_IDLE_PREFILTER: usize = 1;
        if pool.len() < MAX_IDLE_PREFILTER {
            pool.push(b);
        }
    }

    /// The base offset (f32 words) of a resident id's slot in the frame buffer.
    /// The resident analysis is over: no id is live any more, so the grids it marked can be
    /// evicted again and the id -> size records are dropped.
    /// Whether a resident id is still live (recorded and backed by its grid), without reading
    /// pixels back: the block preflight must not download 32 full frames per block.
    fn resident_live(&self, id: u64) -> bool {
        let Some(&(wu, hu)) = self.resident_dims.lock().unwrap_or_else(|e| e.into_inner()).get(&id) else {
            return false;
        };
        let pool = self.block.lock().unwrap_or_else(|e| e.into_inner());
        pool.iter().any(|b| b.bufs.w == wu && b.bufs.h == hu)
    }

    fn release_resident(&self) {
        self.resident_dims.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let pool = self.block.lock().unwrap_or_else(|e| e.into_inner());
        for b in pool.iter() {
            b.resident.store(false, Ordering::Relaxed);
        }
    }

    fn slot_base(b: &BlockBufs, id: u64) -> u32 {
        ((id as usize % RESIDENT_SLOTS) as u32) * b.frame_words
    }

    /// The frames of a block as base offsets in `b.frames`: resident frames already sit in their
    /// slots (nothing is uploaded), plain gray frames are uploaded into fresh ring slots (tests,
    /// a machine without the resident path). Mixed lists are refused. `None` for a bad frame.
    fn resolve_frames(&self, b: &BlockBufs, frames: &[BlockFrame<'_>]) -> Option<Vec<u32>> {
        if frames.is_empty() {
            return Some(Vec::new());
        }
        let mut bases = Vec::with_capacity(frames.len());
        match frames[0] {
            BlockFrame::Resident(_) => {
                let dims = self.resident_dims.lock().unwrap_or_else(|e| e.into_inner());
                for f in frames {
                    match f {
                        BlockFrame::Resident(id) => {
                            if dims.get(id) != Some(&(b.w, b.h)) {
                                return None;
                            }
                            bases.push(Self::slot_base(b, *id));
                        }
                        BlockFrame::Gray(_) => return None,
                    }
                }
            }
            BlockFrame::Gray(_) => {
                if frames.len() > SCRATCH_SLOTS {
                    return None;
                }
                let fw_bytes = b.frame_words as u64 * 4;
                for f in frames {
                    match f {
                        BlockFrame::Gray(g) => {
                            if g.w != b.w as usize || g.h != b.h as usize || g.px.len() != b.w as usize * b.h as usize {
                                return None;
                            }
                            // per-grid scratch counter, in the tail slots only: never a resident slot
                            let n = b.next_scratch.fetch_add(1, Ordering::Relaxed);
                            let slot = RESIDENT_SLOTS + (n as usize % SCRATCH_SLOTS);
                            self.queue.write_buffer(&b.frames, slot as u64 * fw_bytes, bytemuck::cast_slice(&g.px));
                            bases.push(slot as u32 * b.frame_words);
                        }
                        BlockFrame::Resident(_) => return None,
                    }
                }
            }
        }
        Some(bases)
    }

    /// Record the pyramid passes for the block's frames, at the given slot bases.
    fn record_pyramids(&self, b: &BlockBufs, enc: &mut wgpu::CommandEncoder, bases: &[u32]) {
        let nl = (b.levels - 1) as usize;
        for (k, &base) in bases.iter().enumerate() {
            for l in 1..b.levels as usize {
                let i = k * nl + (l - 1);
                let (sw, sh) = (b.lev[l - 1].1, b.lev[l - 1].2);
                let (dw, dh) = (b.lev[l].1, b.lev[l].2);
                self.queue.write_buffer(
                    &b.pyr_u[2 * i],
                    0,
                    &Self::uniform_bytes([sw, sh, 1, sw], [f32::from_bits(base + b.lev[l - 1].0), sh as f32, 0.0, 0.0], [0.0; 4]),
                );
                self.queue.write_buffer(&b.pyr_u[2 * i + 1], 0, &Self::uniform_bytes([sw, sh, 2, dw], [f32::from_bits(0), dh as f32, 0.0, 0.0], [0.0; 4]));
                self.record_pipe(enc, &self.pyr_pipeline, &b.pyr_bg_h[i], (sw * sh).div_ceil(WG));
                self.record_pipe(enc, &self.pyr_pipeline, &b.pyr_bg_v[i], (dw * dh).div_ceil(WG));
                enc.copy_buffer_to_buffer(&b.lo, 0, &b.frames, (base as u64 + b.lev[l].0 as u64) * 4, dw as u64 * dh as u64 * 4);
            }
        }
    }

    /// The prefilter of one analysis frame into a resident slot (D2, §11.4 of the plan): the gray
    /// (6.5 MB) is uploaded once, the seven prefilter passes run on the device and their result is
    /// copied into the slot's level 0; nothing comes back to the CPU. Asynchronous: the work is
    /// queued in order behind what is already on the queue and the block stages read the slot
    /// later on the same queue; the slot is not reused for `RESIDENT_FRAMES` frames. `None` when
    /// the frame does not fit (the caller falls back to `smooth_gray` + a plain frame).
    pub fn resident_prepare(&self, g: &Gray) -> Option<u64> {
        let (w, h) = (g.w, g.h);
        if w == 0 || h == 0 || g.px.len() != w * h || w > 8192 || h > 8192 {
            return None;
        }
        let (wu, hu) = (w as u32, h as u32);
        let levels = pyramid_levels(wu, hu);
        let size = (w * h) as u64 * 4;
        let groups = (w * h).div_ceil(WG as usize) as u32;
        let z = [0.0f32; 4];
        // refuse the grid before checking out or allocating prefilter buffers: otherwise the
        // caller's smooth_gray fallback would allocate a set that this path drops again every frame
        let shared = self.shared_block(wu, hu, levels)?;
        let b = {
            let mut pool = self.prefilter.lock().unwrap_or_else(|e| e.into_inner());
            pool.iter().position(|p| p.w == wu && p.h == hu).map(|i| pool.swap_remove(i))
        }
        .unwrap_or_else(|| self.new_prefilter(wu, hu));
        shared.resident.store(true, Ordering::Relaxed);
        // no stage lock: the ring is written without waiting for the block being tracked (§11.4)
        let _serial = std::env::var_os("FILMCRAFT_STAB_SERIAL").map(|_| shared.stages.lock().unwrap_or_else(|e| e.into_inner()));
        let blk = &shared.bufs;
        let id = self.resident.fetch_add(1, Ordering::Relaxed);
        let base = Self::slot_base(blk, id);
        self.queue.write_buffer(&b.src, 0, bytemuck::cast_slice(&g.px));
        self.queue.write_buffer(&b.u[0], 0, &Self::uniform_bytes([wu, hu, OP_BINOM_H, 0], z, z));
        self.queue.write_buffer(&b.u[1], 0, &Self::uniform_bytes([wu, hu, OP_BINOM_V, 0], z, z));
        let r = [BOX_R, 0.0, 0.0, 0.0];
        self.queue.write_buffer(&b.u[2], 0, &Self::uniform_bytes([wu, hu, OP_BOX_H, 0], r, z));
        self.queue.write_buffer(&b.u[3], 0, &Self::uniform_bytes([wu, hu, OP_BOX_V, 0], r, z));
        self.queue.write_buffer(&b.u[4], 0, &Self::uniform_bytes([wu, hu, OP_BOX_H_SQ, 0], r, z));
        self.queue.write_buffer(&b.u[5], 0, &Self::uniform_bytes([wu, hu, OP_BOX_V, 0], r, z));
        self.queue.write_buffer(&b.u[6], 0, &Self::uniform_bytes([wu, hu, OP_COMBINE, 0], r, z));
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stab-resident") });
        for i in 0..7 {
            self.record(&mut enc, &b.bg[i], groups);
        }
        enc.copy_buffer_to_buffer(&b.t0, 0, &blk.frames, base as u64 * 4, size);
        let _sub = self.queue.submit([enc.finish()]);
        {
            let mut pool = self.prefilter.lock().unwrap_or_else(|e| e.into_inner());
            Self::keep_prefilter(&mut pool, b);
        }
        self.resident_dims.lock().unwrap_or_else(|e| e.into_inner()).insert(id, (wu, hu));
        Some(id)
    }

    /// The gray level 0 of a resident frame, read back (the CPU fallbacks of a resident frame:
    /// a pair the batch refused). Rare by design — the analysis keeps no CPU copy otherwise.
    pub fn resident_gray(&self, id: u64) -> Option<Gray> {
        let (wu, hu) = *self.resident_dims.lock().unwrap_or_else(|e| e.into_inner()).get(&id)?;
        let (w, h) = (wu as usize, hu as usize);
        let levels = pyramid_levels(wu, hu);
        let shared = self.shared_block(wu, hu, levels)?;
        let b = &shared.bufs;
        let base = Self::slot_base(b, id);
        let bytes = w as u64 * h as u64 * 4;
        let read = self.empty_buf("blk-read", bytes, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stab-resident-read") });
        enc.copy_buffer_to_buffer(&b.frames, base as u64 * 4, &read, 0, bytes);
        let sub = self.queue.submit([enc.finish()]);
        self.read_f32(&read, w * h, Some(sub)).map(|px| Gray::new(w, h, px))
    }

    fn ensure_feat(&self, b: &BlockBufs, slot: &mut Option<FeatBlk>, bw: u32, bh: u32) {
        if slot.as_ref().is_some_and(|f| f.bw == bw && f.bh == bh) {
            return;
        }
        let gpu = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        let rd = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ;
        let uni = wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST;
        let pair_f = LK_BLOCK_PAIRS as u64;
        let resp_words = bw as u64 * bh as u64;
        let resp = self.empty_buf("feat-resp", pair_f * resp_words * 4, gpu);
        let cand = self.empty_buf("feat-cand", pair_f * CAND_MAX as u64 * 16, gpu);
        let read_cand = self.empty_buf("feat-read-cand", pair_f * CAND_MAX as u64 * 16, rd);
        let tab = self.empty_buf("feat-tab", pair_f * 16, gpu);
        let poly = self.empty_buf("feat-poly", (POLY_MAX * 8) as u64, gpu);
        let state = self.empty_buf("feat-state", pair_f * 16, gpu);
        let read_state = self.empty_buf("feat-read-state", pair_f * 16, rd);
        let u_tensor = self.empty_buf("feat-u", 48, uni);
        let u_nms = self.empty_buf("feat-u", 48, uni);
        let bg_tensor = self.make_bg(&u_tensor, &b.frames, Some(&tab), None, Some(&poly), Some(&resp), Some(&cand), Some(&state));
        let bg_nms = self.make_bg(&u_nms, &b.frames, Some(&tab), None, Some(&poly), Some(&resp), Some(&cand), Some(&state));
        *slot = Some(FeatBlk { bw, bh, poly, tab, resp, cand, read_cand, state, read_state, u_tensor, u_nms, bg_tensor, bg_nms });
    }

    fn ensure_refine(&self, b: &BlockBufs, slot: &mut Option<RefBlk>, npts: usize) {
        if slot.as_ref().is_some_and(|r| r.npts == npts) {
            return;
        }
        let gpu = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        let rd = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ;
        let uni = wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST;
        let gpp = npts.div_ceil(WG as usize);
        let pair_f = LK_BLOCK_PAIRS as u64;
        let pts = self.empty_buf("ref-pts", npts as u64 * 8, gpu);
        let tab = self.empty_buf("ref-tab", pair_f * 16, gpu);
        let part = self.empty_buf("ref-part", pair_f * gpp as u64 * ACC as u64 * 4, gpu);
        let state = self.empty_buf("ref-state", pair_f * STATE as u64 * 4, gpu);
        let read = self.empty_buf("ref-read", pair_f * STATE as u64 * 4, rd);
        let u_ref = self.empty_buf("ref-u", 48, uni);
        let u_solve = self.empty_buf("ref-u", 48, uni);
        // the pair table rides in the `out` binding (5), free in the refinement ops
        let bg_ref = self.make_bg(&u_ref, &b.frames, None, None, Some(&pts), Some(&tab), Some(&part), Some(&state));
        let bg_solve = self.make_bg(&u_solve, &b.frames, None, None, Some(&pts), Some(&tab), Some(&part), Some(&state));
        *slot = Some(RefBlk { npts, gpp, pts, tab, part, state, read, u_ref, u_solve, bg_ref, bg_solve });
    }

    /// Map a slice of a readback buffer (`word_off` f32 words in, `n` words long).
    fn read_f32_at(&self, buf: &wgpu::Buffer, word_off: usize, n: usize, sub: Option<wgpu::SubmissionIndex>) -> Option<Vec<f32>> {
        let lo = word_off as u64 * 4;
        let hi = (word_off + n) as u64 * 4;
        let slice = buf.slice(lo..hi);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        if crate::wait_submission_mapped(&self.device, sub, &rx).is_none() {
            buf.unmap();
            return None;
        }
        let data = match slice.get_mapped_range() {
            Ok(d) => d,
            Err(_) => {
                buf.unmap();
                return None;
            }
        };
        let v: Vec<f32> = match bytemuck::try_cast_slice::<u8, f32>(&data) {
            Ok(cast) => cast.to_vec(),
            Err(_) => data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect(),
        };
        drop(data);
        buf.unmap();
        (v.len() >= n).then(|| v[..n].to_vec())
    }

    /// Shi–Tomasi features of a block: `features.wgsl` over every pair's frame in one submission
    /// (the frames are uploaded here, once per block token; the tuning of the response follows
    /// `track::features`), then the candidates of each pair are sorted and picked on the CPU
    /// (`track::pick_features`) so the points match the CPU reference. `None` when the block
    /// should go through the per-pair path (sizes, too many pairs or candidates, no room).
    pub fn features_block(
        &self,
        _token: u64,
        frames: &[BlockFrame<'_>],
        pairs: &[(usize, usize)],
        region: &[Vec2],
        max: usize,
        min_dist: f32,
    ) -> Option<Vec<Vec<[f32; 2]>>> {
        if frames.is_empty()
            || pairs.is_empty()
            || frames.len() > LK_BLOCK_FRAMES
            || pairs.len() > LK_BLOCK_PAIRS
            || region.len() < 3
            || region.len() > POLY_MAX
            || max == 0
        {
            return None;
        }
        let (w, h) = match frames[0] {
            BlockFrame::Gray(g) => (g.w, g.h),
            BlockFrame::Resident(id) => {
                let (wu, hu) = *self.resident_dims.lock().unwrap_or_else(|e| e.into_inner()).get(&id)?;
                (wu as usize, hu as usize)
            }
        };
        if w == 0
            || h == 0
            || w > 8192
            || h > 8192
            || frames.iter().any(|f| match f {
                BlockFrame::Gray(g) => g.w != w || g.h != h || g.px.len() != w * h,
                BlockFrame::Resident(id) => !self.resident_dims.lock().unwrap_or_else(|e| e.into_inner()).contains_key(id),
            })
        {
            return None;
        }
        for &(a, b) in pairs {
            if a >= frames.len() || b >= frames.len() {
                return None;
            }
        }
        // the bounding box of `track::features`: the polygon's extent shrunk by the window
        // radius plus two pixels
        let margin = 9i32;
        let (mut lox, mut loy, mut hix, mut hiy) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
        for v in region {
            lox = lox.min(v.x);
            loy = loy.min(v.y);
            hix = hix.max(v.x);
            hiy = hiy.max(v.y);
        }
        let x0 = (lox.floor() as i32).max(margin);
        let y0 = (loy.floor() as i32).max(margin);
        let x1 = (hix.ceil() as i32).min(w as i32 - 1 - margin);
        let y1 = (hiy.ceil() as i32).min(h as i32 - 1 - margin);
        if x1 <= x0 || y1 <= y0 {
            return Some(vec![Vec::new(); pairs.len()]);
        }
        let (bw, bh) = ((x1 - x0 + 1) as u32, (y1 - y0 + 1) as u32);
        let (wu, hu) = (w as u32, h as u32);
        let levels = pyramid_levels(wu, hu);
        let shared = self.shared_block(wu, hu, levels)?;
        let _stage = shared.stages.lock().unwrap_or_else(|e| e.into_inner());
        let b = &shared.bufs;
        let bases = self.resolve_frames(b, frames)?;
        let mut feat = b.feat.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_feat(b, &mut feat, bw, bh);
        let result: Option<Vec<Vec<[f32; 2]>>> = (|| {
            let f = feat.as_ref()?;
            let resp_words = bw as u64 * bh as u64;
            let mut poly_bytes = Vec::with_capacity(region.len() * 8);
            for p in region {
                poly_bytes.extend_from_slice(&(p.x as f32).to_le_bytes());
                poly_bytes.extend_from_slice(&(p.y as f32).to_le_bytes());
            }
            self.queue.write_buffer(&f.poly, 0, &poly_bytes);
            let mut tab = Vec::with_capacity(pairs.len() * 4);
            for (p, &(a, _)) in pairs.iter().enumerate() {
                tab.push(f32::from_bits(bases[a]));
                tab.push(f32::from_bits((p as u64 * resp_words) as u32));
                tab.push(f32::from_bits((p * CAND_MAX * 4) as u32));
                tab.push(f32::from_bits(p as u32));
            }
            self.queue.write_buffer(&f.tab, 0, bytemuck::cast_slice(&tab));
            self.queue.write_buffer(&f.state, 0, &vec![0u8; pairs.len() * 16]);
            let gpp = (bw * bh).div_ceil(WG);
            let per = gpp * WG;
            let bbox = [x0 as f32, y0 as f32, bw as f32, bh as f32];
            let p1 = [region.len() as f32, per as f32, pairs.len() as f32, 0.0];
            self.queue.write_buffer(&f.u_tensor, 0, &Self::uniform_bytes([wu, hu, OP_TENSOR, CAND_MAX as u32], bbox, p1));
            self.queue.write_buffer(&f.u_nms, 0, &Self::uniform_bytes([wu, hu, OP_NMS, CAND_MAX as u32], bbox, p1));
            let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stab-features") });
            self.record_pipe_xy(&mut enc, &self.feat_pipeline, &f.bg_tensor, gpp, pairs.len() as u32);
            self.record_pipe_xy(&mut enc, &self.feat_pipeline, &f.bg_nms, gpp, pairs.len() as u32);
            enc.copy_buffer_to_buffer(&f.state, 0, &f.read_state, 0, pairs.len() as u64 * 16);
            enc.copy_buffer_to_buffer(&f.cand, 0, &f.read_cand, 0, pairs.len() as u64 * CAND_MAX as u64 * 16);
            let sub = self.queue.submit([enc.finish()]);
            let st = self.read_u32(&f.read_state, pairs.len() * 4, Some(sub))?;
            let counts: Vec<(f32, usize)> = (0..pairs.len()).map(|p| (f32::from_bits(st[4 * p]), st[4 * p + 1] as usize)).collect();
            if counts.iter().any(|&(_, c)| c > CAND_MAX) {
                return None;
            }
            // Read each pair's slice of the candidate list (only its count), then sort and pick
            // all pairs in parallel: the picks are ~1.5 ms each and ran one after another on one
            // thread before. (One bulk readback of the whole candidate region was slower: mapping
            // 8.4 MB beat what the picks cost, §7.21.)
            let mut slices: Vec<Vec<f32>> = Vec::with_capacity(pairs.len());
            for p in 0..pairs.len() {
                let (best, count) = counts[p];
                if best <= 1e-9 || count == 0 {
                    slices.push(Vec::new());
                } else {
                    slices.push(self.read_f32_at(&f.read_cand, p * CAND_MAX * 4, count * 4, None)?);
                }
            }
            let out: Vec<Vec<[f32; 2]>> = slices
                .into_par_iter()
                .map(|words| {
                    let count = words.len() / 4;
                    if count == 0 {
                        return Vec::new();
                    }
                    let cand: Vec<(f32, i32, i32)> = (0..count).map(|k| (words[4 * k], words[4 * k + 1] as i32, words[4 * k + 2] as i32)).collect();
                    filmcraft_render::track::pick_features(cand, max, min_dist)
                })
                .collect();
            Some(out)
        })();
        result
    }

    /// `filmcraft_render::track::track_pairs_cpu` for a block of pairs at once: the pyramids of
    /// the block's distinct frames are built on the GPU from the uploaded base levels (`pyr.wgsl`)
    /// and stay in one buffer, then every pair's features are tracked forward and back in one
    /// submission (`lk.wgsl`, one workgroup per feature: workgroup `w` is pair `w / stride`,
    /// feature `w % stride`). Only the base levels travel up: 6.5 MB per distinct frame against
    /// the 17.4 MB of two packed pyramids per pair of the per-pair path (§7.17 of the plan).
    /// `None` when the block should go through the CPU function or the per-pair path.
    pub fn lk_block(&self, _token: u64, frames: &[BlockFrame<'_>], pairs: &[(usize, usize)], feats: &[&[[f32; 2]]]) -> Option<Vec<Vec<(Vec2, Vec2)>>> {
        if frames.is_empty() || pairs.is_empty() || pairs.len() != feats.len() || frames.len() > LK_BLOCK_FRAMES || pairs.len() > LK_BLOCK_PAIRS {
            return None;
        }
        let (w, h) = match frames[0] {
            BlockFrame::Gray(g) => (g.w, g.h),
            BlockFrame::Resident(id) => {
                let (wu, hu) = *self.resident_dims.lock().unwrap_or_else(|e| e.into_inner()).get(&id)?;
                (wu as usize, hu as usize)
            }
        };
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return None;
        }
        for &(a, b) in pairs {
            if a >= frames.len() || b >= frames.len() {
                return None;
            }
        }
        if feats.iter().any(|f| f.len() > LK_PTS_STRIDE) {
            return None;
        }
        let (wu, hu) = (w as u32, h as u32);
        let levels = pyramid_levels(wu, hu);
        let shared = self.shared_block(wu, hu, levels)?;
        let _stage = shared.stages.lock().unwrap_or_else(|e| e.into_inner());
        let b = &shared.bufs;
        let bases = self.resolve_frames(b, frames)?;
        let result: Option<Vec<Vec<(Vec2, Vec2)>>> = (|| {
            let fw_words = b.frame_words;
            let _ = fw_words;
            let mut tab: Vec<f32> = Vec::with_capacity((levels as usize + pairs.len()) * 4);
            for &(off, lw, lh) in &b.lev {
                tab.extend_from_slice(&[f32::from_bits(off), f32::from_bits(lw), f32::from_bits(lh), 0.0]);
            }
            for (p, &(a, bf)) in pairs.iter().enumerate() {
                tab.extend_from_slice(&[
                    f32::from_bits(bases[a]),
                    f32::from_bits(bases[bf]),
                    f32::from_bits(p as u32 * LK_PTS_STRIDE as u32),
                    f32::from_bits(feats[p].len() as u32),
                ]);
            }
            self.queue.write_buffer(&b.lk_tab, 0, bytemuck::cast_slice(&tab));
            let mut pts = vec![0.0f32; pairs.len() * LK_PTS_STRIDE * 2];
            for (p, f) in feats.iter().enumerate() {
                let base = p * LK_PTS_STRIDE * 2;
                for (i, q) in f.iter().enumerate() {
                    pts[base + 2 * i] = q[0];
                    pts[base + 2 * i + 1] = q[1];
                }
            }
            self.queue.write_buffer(&b.lk_pts, 0, bytemuck::cast_slice(&pts));
            self.queue.write_buffer(
                &b.lk_u,
                0,
                &Self::uniform_bytes([wu, hu, LK_PTS_STRIDE as u32, levels], [f32::from_bits(pairs.len() as u32), 0.0, 0.0, 0.0], [0.0; 4]),
            );
            let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stab-lk-block") });
            self.record_pyramids(b, &mut enc, &bases);
            self.record_pipe(&mut enc, &self.lk_pipeline, &b.lk_bg, pairs.len() as u32 * LK_PTS_STRIDE as u32);
            let total = pairs.len() * LK_PTS_STRIDE;
            enc.copy_buffer_to_buffer(&b.lk_out, 0, &b.lk_read, 0, total as u64 * 16);
            let sub = self.queue.submit([enc.finish()]);
            let v = self.read_f32(&b.lk_read, total * 4, Some(sub))?;
            let mut all = Vec::with_capacity(pairs.len());
            for (p, f) in feats.iter().enumerate() {
                let mut out = Vec::new();
                let base = p * LK_PTS_STRIDE;
                for i in 0..f.len() {
                    let k = 4 * (base + i);
                    if v[k + 3] > 0.5 {
                        let q = &f[i];
                        out.push((Vec2::new(q[0] as f64, q[1] as f64), Vec2::new(v[k] as f64, v[k + 1] as f64)));
                    }
                }
                all.push(out);
            }
            Some(all)
        })();
        result
    }

    /// One pair through [`Self::lk_block`]: its base levels are uploaded (13 MB) and its pyramid is
    /// built on the GPU. `None` when the pair should go through the CPU function.
    pub fn lk_pairs(&self, a: &Prepared, b: &Prepared, feats: &[[f32; 2]]) -> Option<Vec<(Vec2, Vec2)>> {
        if feats.is_empty() {
            return Some(Vec::new());
        }
        let fr = [a.frame(), b.frame()];
        let mut v = self.lk_block(next_token(), &fr, &[(0, 1)], &[feats])?;
        v.pop()
    }

    /// `filmcraft_render::track::features` on the GPU for one pair: [`Self::features_block`] with a
    /// single pair (the frame is uploaded into the block buffer).
    pub fn features(&self, g: &Gray, region: &[Vec2], max: usize, min_dist: f32) -> Option<Vec<[f32; 2]>> {
        let mut v = self.features_block(next_token(), &[BlockFrame::Gray(g)], &[(0, 0)], region, max, min_dist)?;
        v.pop()
    }

    /// The analysis preparation straight from the RGBA frame (D2, §7.21 of the plan):
    /// `gray_of` (luma + sRGB curve) as `OP_LUMA` into the gray buffer, then the seven prefilter
    /// passes on it — one submission, and the CPU no longer sweeps the pixels (`gray_of` was
    /// 15.7 ms of a prepare worker's frame wall on the 6K quarter grid).
    pub fn smooth_rgba(&self, img: &Image) -> Option<Gray> {
        let (w, h) = (img.w, img.h);
        if w == 0 || h == 0 || img.px.len() != w * h * 4 || w > 8192 || h > 8192 {
            return None;
        }
        let size = (w * h) as u64 * 4;
        let (wu, hu) = (w as u32, h as u32);
        let groups = (w * h).div_ceil(WG as usize) as u32;
        let z = [0.0f32; 4];
        let b = {
            let mut pool = self.prefilter.lock().unwrap_or_else(|e| e.into_inner());
            pool.iter().position(|p| p.w == wu && p.h == hu).map(|i| pool.swap_remove(i))
        }
        .unwrap_or_else(|| self.new_prefilter(wu, hu));
        self.queue.write_buffer(&b.rgba, 0, bytemuck::cast_slice(&img.px));
        self.queue.write_buffer(&b.u_luma, 0, &Self::uniform_bytes([wu, hu, OP_LUMA, 0], z, z));
        self.queue.write_buffer(&b.u[0], 0, &Self::uniform_bytes([wu, hu, OP_BINOM_H, 0], z, z));
        self.queue.write_buffer(&b.u[1], 0, &Self::uniform_bytes([wu, hu, OP_BINOM_V, 0], z, z));
        let r = [BOX_R, 0.0, 0.0, 0.0];
        self.queue.write_buffer(&b.u[2], 0, &Self::uniform_bytes([wu, hu, OP_BOX_H, 0], r, z));
        self.queue.write_buffer(&b.u[3], 0, &Self::uniform_bytes([wu, hu, OP_BOX_V, 0], r, z));
        self.queue.write_buffer(&b.u[4], 0, &Self::uniform_bytes([wu, hu, OP_BOX_H_SQ, 0], r, z));
        self.queue.write_buffer(&b.u[5], 0, &Self::uniform_bytes([wu, hu, OP_BOX_V, 0], r, z));
        self.queue.write_buffer(&b.u[6], 0, &Self::uniform_bytes([wu, hu, OP_COMBINE, 0], r, z));
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stab-prefilter-rgba") });
        self.record(&mut enc, &b.bg_luma, groups);
        for i in 0..7 {
            self.record(&mut enc, &b.bg[i], groups);
        }
        enc.copy_buffer_to_buffer(&b.t0, 0, &b.read, 0, size);
        let sub = self.queue.submit([enc.finish()]);
        let px = self.read_f32(&b.read, w * h, Some(sub))?;
        {
            let mut pool = self.prefilter.lock().unwrap_or_else(|e| e.into_inner());
            Self::keep_prefilter(&mut pool, b);
        }
        Some(Gray::new(w, h, px))
    }

    /// `filmcraft_render::vfx::smooth_gray` on the GPU: binomial low-pass and the local contrast
    /// normalisation as seven passes (the intermediate buffers are one frame each).
    pub fn smooth_gray(&self, g: &Gray) -> Option<Gray> {
        let (w, h) = (g.w, g.h);
        if w == 0 || h == 0 || g.px.len() != w * h || w > 8192 || h > 8192 {
            return None;
        }
        let size = (w * h) as u64 * 4;
        let (wu, hu) = (w as u32, h as u32);
        let groups = (w * h).div_ceil(WG as usize) as u32;
        let z = [0.0f32; 4];
        let b = {
            let mut pool = self.prefilter.lock().unwrap_or_else(|e| e.into_inner());
            pool.iter().position(|p| p.w == wu && p.h == hu).map(|i| pool.swap_remove(i))
        }
        .unwrap_or_else(|| self.new_prefilter(wu, hu));
        self.queue.write_buffer(&b.src, 0, bytemuck::cast_slice(&g.px));
        self.queue.write_buffer(&b.u[0], 0, &Self::uniform_bytes([wu, hu, OP_BINOM_H, 0], z, z));
        self.queue.write_buffer(&b.u[1], 0, &Self::uniform_bytes([wu, hu, OP_BINOM_V, 0], z, z));
        let r = [BOX_R, 0.0, 0.0, 0.0];
        self.queue.write_buffer(&b.u[2], 0, &Self::uniform_bytes([wu, hu, OP_BOX_H, 0], r, z));
        self.queue.write_buffer(&b.u[3], 0, &Self::uniform_bytes([wu, hu, OP_BOX_V, 0], r, z));
        self.queue.write_buffer(&b.u[4], 0, &Self::uniform_bytes([wu, hu, OP_BOX_H_SQ, 0], r, z));
        self.queue.write_buffer(&b.u[5], 0, &Self::uniform_bytes([wu, hu, OP_BOX_V, 0], r, z));
        self.queue.write_buffer(&b.u[6], 0, &Self::uniform_bytes([wu, hu, OP_COMBINE, 0], r, z));
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stab-prefilter") });
        for i in 0..7 {
            self.record(&mut enc, &b.bg[i], groups);
        }
        enc.copy_buffer_to_buffer(&b.t0, 0, &b.read, 0, size);
        let sub = self.queue.submit([enc.finish()]);
        let px = self.read_f32(&b.read, w * h, Some(sub))?;
        {
            let mut pool = self.prefilter.lock().unwrap_or_else(|e| e.into_inner());
            Self::keep_prefilter(&mut pool, b);
        }
        Some(Gray::new(w, h, px))
    }

    /// `filmcraft_render::track::refine_similarity` for a block of pairs at once: the whole
    /// Gauss–Newton loop (12 iterations) of every pair runs in one submission — each iteration is
    /// two dispatches over all pairs (`OP_REFINE` over `pairs × groups` workgroups, `OP_SOLVE` one
    /// workgroup per pair) instead of a submission per pair. The frames are already in the block's
    /// frame buffer (level 0 of each) when `token` matches the features/LK stages of the same
    /// block; otherwise they are uploaded here (as `refine_similarity` alone does). Per pair an
    /// affine: the refined similarity, or `None` when the pair has no usable refinement (the
    /// caller keeps its fit); the outer `None` is a refusal of the block.
    pub fn refine_block(
        &self,
        _token: u64,
        frames: &[BlockFrame<'_>],
        pairs: &[(usize, usize)],
        region: &[Vec2],
        inits: &[Affine],
    ) -> Option<Vec<Option<Affine>>> {
        if pairs.is_empty() {
            return Some(Vec::new());
        }
        if pairs.len() != inits.len() || frames.is_empty() || frames.len() > LK_BLOCK_FRAMES || pairs.len() > LK_BLOCK_PAIRS {
            return None;
        }
        let (w, h) = match frames[0] {
            BlockFrame::Gray(g) => (g.w, g.h),
            BlockFrame::Resident(id) => {
                let (wu, hu) = *self.resident_dims.lock().unwrap_or_else(|e| e.into_inner()).get(&id)?;
                (wu as usize, hu as usize)
            }
        };
        if w < 32 || h < 32 || region.len() < 3 {
            return None;
        }
        for &(a, b) in pairs {
            if a >= frames.len() || b >= frames.len() {
                return None;
            }
        }
        let pts_xy = refine_points(w, h, region);
        let npts = pts_xy.len();
        if npts < 100 {
            return None;
        }
        let (wf, hf) = (w as f64, h as f64);
        let (cx, cy) = (wf / 2.0, hf / 2.0);
        let mut states = vec![0.0f32; pairs.len() * STATE];
        for (p, init) in inits.iter().enumerate() {
            let s0 = (init.a * init.a + init.b * init.b).sqrt();
            let st = &mut states[p * STATE..(p + 1) * STATE];
            if !(s0.is_finite() && s0 > 1e-6) {
                st[4] = 2.0;
                continue;
            }
            let th0 = init.b.atan2(init.a);
            let phi0 = s0.ln();
            let c0 = init.apply(Vec2::new(cx, cy));
            let (ax, ay) = (c0.x - cx, c0.y - cy);
            st[0] = ax as f32;
            st[1] = ay as f32;
            st[2] = th0 as f32;
            st[3] = phi0 as f32;
            st[5] = ax as f32;
            st[6] = ay as f32;
            st[7] = th0 as f32;
            st[8] = phi0 as f32;
        }
        let (wu, hu) = (w as u32, h as u32);
        let levels = pyramid_levels(wu, hu);
        let shared = self.shared_block(wu, hu, levels)?;
        let _stage = shared.stages.lock().unwrap_or_else(|e| e.into_inner());
        let b = &shared.bufs;
        let bases = self.resolve_frames(b, frames)?;
        let mut refine = b.refine.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_refine(b, &mut refine, npts);
        let result: Option<Vec<Option<Affine>>> = (|| {
            let r = refine.as_ref()?;
            let mut tab: Vec<f32> = Vec::with_capacity(pairs.len() * 4);
            for &(a, bf) in pairs {
                tab.extend_from_slice(&[f32::from_bits(bases[a]), f32::from_bits(bases[bf]), 0.0, 0.0]);
            }
            self.queue.write_buffer(&r.tab, 0, bytemuck::cast_slice(&tab));
            let mut pts: Vec<u8> = Vec::with_capacity(npts * 8);
            for q in &pts_xy {
                pts.extend_from_slice(&q[0].to_le_bytes());
                pts.extend_from_slice(&q[1].to_le_bytes());
            }
            self.queue.write_buffer(&r.pts, 0, &pts);
            self.queue.write_buffer(&r.state, 0, &Self::f32_bytes(&states));
            let gpp = r.gpp as f32;
            let np = pairs.len() as f32;
            let p0 = [cx as f32, cy as f32, gpp, np];
            self.queue.write_buffer(&r.u_ref, 0, &Self::uniform_bytes([wu, hu, OP_REFINE, npts as u32], p0, [0.0; 4]));
            self.queue.write_buffer(&r.u_solve, 0, &Self::uniform_bytes([wu, hu, OP_SOLVE, npts as u32], p0, [0.0; 4]));
            let groups = pairs.len() as u32 * r.gpp as u32;
            let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stab-refine-block") });
            for _ in 0..REFINE_ITERS {
                self.record(&mut enc, &r.bg_ref, groups);
                self.record(&mut enc, &r.bg_solve, pairs.len() as u32);
            }
            let bytes = pairs.len() as u64 * STATE as u64 * 4;
            enc.copy_buffer_to_buffer(&r.state, 0, &r.read, 0, bytes);
            let sub = self.queue.submit([enc.finish()]);
            let v = self.read_f32(&r.read, pairs.len() * STATE, Some(sub))?;
            let mut out = Vec::with_capacity(pairs.len());
            for p in 0..pairs.len() {
                let q = &v[p * STATE..(p + 1) * STATE];
                if q[4] >= 2.0 {
                    out.push(None);
                    continue;
                }
                let pp = [q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64];
                let s = pp[3].exp();
                let (sn, cs) = pp[2].sin_cos();
                let (a_, b_) = (s * cs, s * sn);
                let e = cx + pp[0] - (a_ * cx - b_ * cy);
                let f = cy + pp[1] - (b_ * cx + a_ * cy);
                let aff = Affine { a: a_, b: b_, c: -b_, d: a_, e, f };
                // The shader counted the support before the last update. Recount it under the
                // final transform on the host (same grid and bounds as `refine_similarity`): a
                // refinement that leaves fewer than 100 in-frame samples is refused like the CPU's.
                let kept = pts_xy
                    .iter()
                    .filter(|&&xy| {
                        let p = aff.apply(Vec2::new(xy[0] as f64, xy[1] as f64));
                        p.x >= 2.0 && p.y >= 2.0 && p.x <= wf - 3.0 && p.y <= hf - 3.0
                    })
                    .count();
                if kept < 100 {
                    out.push(None);
                    continue;
                }
                out.push(Some(aff));
            }
            Some(out)
        })();
        result
    }

    /// `filmcraft_render::track::refine_similarity` on the GPU for one pair: [`Self::refine_block`]
    /// with a single pair. `None` when the refinement cannot be trusted (the caller keeps the fit).
    pub fn refine_similarity(&self, a: &Gray, b: &Gray, region: &[Vec2], init: Affine) -> Option<Affine> {
        if a.w != b.w || a.h != b.h {
            return None;
        }
        self.refine_block(next_token(), &[BlockFrame::Gray(a), BlockFrame::Gray(b)], &[(0, 1)], region, &[init])?.pop()?
    }
}

/// A fresh block token: one per standalone call or block (0 is "nothing uploaded").
fn next_token() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// (tests only) Run one prefilter op over `src` and return its output.
#[cfg(test)]
impl GpuStab {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn debug_op(&self, op: u32, w: u32, h: u32, p0: [f32; 4], src: &[f32], src2: Option<&[f32]>, src3: Option<&[f32]>) -> Vec<f32> {
        let n = (w as usize) * (h as usize);
        let size = n as u64 * 4;
        let z = [0.0f32; 4];
        let s1 = self.storage_buf("dbg-src", &Self::f32_bytes(src), wgpu::BufferUsages::STORAGE);
        let s2 = src2.map(|v| self.storage_buf("dbg-src2", &Self::f32_bytes(v), wgpu::BufferUsages::STORAGE));
        let s3 = src3.map(|v| self.storage_buf("dbg-src3", &Self::f32_bytes(v), wgpu::BufferUsages::STORAGE));
        let out = self.empty_buf("dbg-out", size, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let read = self.empty_buf("dbg-read", size, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);
        let ub = self.uniform([w, h, op, 0], p0, z);
        let groups = (w * h).div_ceil(WG);
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("stab-debug") });
        let mut keep = Vec::new();
        self.pass_with(&mut enc, &mut keep, &ub, &s1, s2.as_ref(), s3.as_ref(), None, Some(&out), None, None, groups);
        enc.copy_buffer_to_buffer(&out, 0, &read, 0, size);
        let sub = self.queue.submit([enc.finish()]);
        let v = self.read_f32(&read, n, Some(sub)).expect("readback");
        drop(keep);
        v
    }
}

static BACKEND: OnceLock<Option<GpuStab>> = OnceLock::new();
static FAILED: AtomicBool = AtomicBool::new(false);

fn gpu_resident_live(id: u64) -> bool {
    backend().is_some_and(|g| g.resident_live(id))
}

fn gpu_release_resident() {
    if let Some(Some(g)) = BACKEND.get() {
        g.release_resident();
    }
}

fn backend() -> Option<&'static GpuStab> {
    if FAILED.load(Ordering::Relaxed) {
        return None;
    }
    BACKEND.get_or_init(create_backend).as_ref()
}

fn create_backend() -> Option<GpuStab> {
    // A build without a wgpu backend for this platform has no GPU to offer.
    if wgpu::Instance::enabled_backend_features().is_empty() {
        return None;
    }
    let instance = crate::adapter::native_instance();
    let power = wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance);
    let mut adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    if let Some(named) = wgpu::Backends::from_env()
        && adapters.iter().any(|a| named.contains(a.get_info().backend.into()))
    {
        adapters.retain(|a| named.contains(a.get_info().backend.into()));
    }
    let adapter = crate::adapter::pick(&adapters, None, power).ok()?;
    log::info!("stabilizer analysis on {} ({:?})", adapter.get_info().name, adapter.get_info().backend);
    // A block of the analysis keeps the pyramids of its frames in one buffer (~150 MB for the
    // 6K clip's quarter grid), above the WebGPU default binding limit of 128 MB: ask for what
    // the adapter offers.
    let limits = wgpu::Limits {
        max_storage_buffer_binding_size: adapter.limits().max_storage_buffer_binding_size,
        max_buffer_size: adapter.limits().max_buffer_size,
        ..Default::default()
    };
    let desc = wgpu::DeviceDescriptor { required_features: crate::optional_features(&adapter), required_limits: limits, ..Default::default() };
    let (device, queue) = match pollster::block_on(adapter.request_device(&desc)) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("[stab-gpu] device refused: {e}");
            return None;
        }
    };
    device.on_uncaptured_error(std::sync::Arc::new(|e: wgpu::Error| {
        FAILED.store(true, Ordering::Relaxed);
        eprintln!("[stab-gpu] disabled: {e}");
    }));
    Some(GpuStab::new(Some(instance), &device, &queue))
}

fn gpu_smooth_gray(g: &Gray) -> Option<Gray> {
    backend()?.smooth_gray(g)
}

fn gpu_smooth_rgba(img: &Image) -> Option<Gray> {
    backend()?.smooth_rgba(img)
}

fn gpu_resident_frame(g: &Gray) -> Option<u64> {
    backend()?.resident_prepare(g)
}

fn gpu_resident_gray(id: u64) -> Option<Gray> {
    backend()?.resident_gray(id)
}

fn gpu_refine_similarity(a: &Gray, b: &Gray, region: &[Vec2], init: Affine) -> Option<Affine> {
    backend()?.refine_similarity(a, b, region, init)
}

fn gpu_features(g: &Gray, region: &[Vec2], max: usize, min_dist: f32) -> Option<Vec<[f32; 2]>> {
    backend()?.features(g, region, max, min_dist)
}

fn gpu_lk_pairs(a: &Prepared, b: &Prepared, feats: &[[f32; 2]]) -> Option<Vec<(Vec2, Vec2)>> {
    backend()?.lk_pairs(a, b, feats)
}

fn gpu_features_block(
    token: u64,
    frames: &[BlockFrame<'_>],
    pairs: &[(usize, usize)],
    region: &[Vec2],
    max: usize,
    min_dist: f32,
) -> Option<Vec<Vec<[f32; 2]>>> {
    backend()?.features_block(token, frames, pairs, region, max, min_dist)
}

fn gpu_lk_block(token: u64, frames: &[BlockFrame<'_>], pairs: &[(usize, usize)], feats: &[&[[f32; 2]]]) -> Option<Vec<Vec<(Vec2, Vec2)>>> {
    backend()?.lk_block(token, frames, pairs, feats)
}

fn gpu_refine_block(token: u64, frames: &[BlockFrame<'_>], pairs: &[(usize, usize)], region: &[Vec2], inits: &[Affine]) -> Option<Vec<Option<Affine>>> {
    backend()?.refine_block(token, frames, pairs, region, inits)
}

/// Install the GPU stages of the Warp Stabilizer analysis into `filmcraft_render` (see
/// [`filmcraft_render::stab_gpu`]): the prefilter of the analysis frames and the ECC-like
/// refinement of each step. Call once at startup, from a binary that links this crate; harmless to
/// call again (the first call wins). A machine without a usable adapter keeps the CPU analysis.
pub fn install_stabilizer() -> bool {
    // Default: the prefilter, the Shi–Tomasi features and the LK run on the GPU (with four
    // prepare workers, measured 20.0 → 17.7 s); the refine stays on the CPU — unbatched (one
    // submit per pair) its GPU call waits in the queue of the sixteen pairs longer than the CPU
    // one takes (§7.10–7.11, §7.16–7.17 of the plan).
    // `FILMCRAFT_STAB_GPU=features` keeps the LK on the CPU, `=prefilter` keeps only the
    // prefilter on the GPU, `=all` (or `1`) adds the refine, `=0` turns the whole backend off
    // (see `filmcraft_render::stab_gpu`).
    let env = std::env::var("FILMCRAFT_STAB_GPU").ok();
    let v = env.as_deref();
    let all = matches!(v, Some("all" | "1" | "full"));
    let refine = all.then_some(gpu_refine_similarity as fn(&Gray, &Gray, &[Vec2], Affine) -> Option<Affine>);
    let on = v.is_none_or(|v| !matches!(v, "0" | "prefilter"));
    let features = on.then_some(gpu_features as fn(&Gray, &[Vec2], usize, f32) -> Option<Vec<[f32; 2]>>);
    let lk_on = on && !matches!(v, Some("features"));
    let lk_pairs = lk_on.then_some(gpu_lk_pairs as fn(&Prepared, &Prepared, &[[f32; 2]]) -> Option<Vec<(Vec2, Vec2)>>);
    let lk_block = lk_on.then_some(gpu_lk_block as filmcraft_render::stab_gpu::LkBlockFn);
    let features_block = lk_on.then_some(gpu_features_block as filmcraft_render::stab_gpu::FeaturesBlockFn);
    let refine_block = lk_on.then_some(gpu_refine_block as filmcraft_render::stab_gpu::RefineBlockFn);
    // Off by default: uploading the RGBA frame (26 MB a frame at the 6K quarter grid) costs more
    // than the CPU gray sweep it replaces — the GPU queue and the copies took the prefilter from
    // 18.2 to 30.1 ms a frame under the four prepare workers (§7.21). Kept for the YUV upload
    // path; `FILMCRAFT_STAB_PREFILTER_RGBA=1` turns it on.
    let rgba_on = on && std::env::var("FILMCRAFT_STAB_PREFILTER_RGBA").is_ok_and(|v| v == "1");
    let smooth_rgba = rgba_on.then_some(gpu_smooth_rgba as fn(&Image) -> Option<Gray>);
    // D2: with the block stages on the GPU the frames live there too (prefilter into a resident
    // slot, nothing back to the CPU); the single-pair `=features` mode keeps the old upload path.
    let resident_frame = lk_on.then_some(gpu_resident_frame as fn(&Gray) -> Option<u64>);
    let resident_gray = lk_on.then_some(gpu_resident_gray as fn(u64) -> Option<Gray>);
    stab_gpu::install(StabGpu {
        smooth_gray: gpu_smooth_gray,
        smooth_rgba,
        resident_frame,
        resident_gray,
        refine_similarity: refine,
        features,
        lk_pairs,
        lk_block,
        features_block,
        refine_block,
        release_resident: lk_on.then_some(gpu_release_resident as fn()),
        resident_live: lk_on.then_some(gpu_resident_live as fn(u64) -> bool),
    })
}
