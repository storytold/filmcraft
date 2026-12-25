//! Background media thumbnails share the monitor's device. Timeline tiles stay
//! on that device. A ColorImage consumer receives only the reduced RGBA image.
use super::{
    Arc, AtomicBool, FrameKey, FrameServer, ItemId, Job, JobProvider, MediaPool, Mutex, Ordering, PoisonError, Rgba, Services, Shared, Target, VecDeque,
    provider,
};
use eframe::wgpu;
use filmcraft_render::{SourceProvider, colorman};

pub(crate) struct Tile {
    pub view: wgpu::TextureView,
    pub size: (u32, u32),
}

pub(super) struct Tiles {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: filmcraft_gpu::thumbnail::Thumbnails,
    posters: Mutex<filmcraft_gpu::thumbnail::Posters>,
    enabled: Arc<AtomicBool>,
    broken: Arc<AtomicBool>,
    pending: Mutex<VecDeque<(FrameKey, Tile)>>,
}

enum Picture {
    Sequence(Rgba),
    Native(Tile),
    Cpu(Rgba),
}

impl Tiles {
    fn active(&self) -> bool {
        self.enabled.load(Ordering::Acquire) && !self.broken.load(Ordering::Relaxed)
    }

    fn render(&self, job: &Job, item: ItemId, provider: &JobProvider) -> Option<Picture> {
        if !self.active() || job.scale > 0.25 {
            return None;
        }
        if matches!(job.key.target, Target::Poster(_))
            && let Some(seq) = job.project.sequence(item)
        {
            use filmcraft_render::plan::{DeviceCaps, is_cpu_frame, plan_frame};
            let (w, h) = filmcraft_render::output_size(seq, job.scale);
            let opts = filmcraft_render::RenderOptions { scale: job.scale, ..Default::default() };
            let caps = DeviceCaps { resident_nv12: true, ..DeviceCaps::NONE };
            if w.saturating_mul(h) > 256 * 256 || is_cpu_frame(&job.project, item, job.time, opts, caps) {
                return None;
            }
            // The poster compositor accepts NV12 layers only. If the top
            // active layer is synthetic, planning could fetch the underlying
            // movie only to request it again in the CPU fallback. A generator
            // hidden below a covering movie must not disable the fast path.
            if let Some(top) = seq.video_tracks.iter().rev().filter(|track| track.enabled).find_map(|track| track.item_at(job.time).filter(|clip| clip.enabled))
                && let Some((_, media, _)) = job.project.resolve_media(top.item)
                && matches!(media.media, filmcraft_project::MediaRef::Generator(_))
            {
                return None;
            }
            let plan = plan_frame(&job.project, item, job.time, opts, caps, provider);
            if job.cancel.load(Ordering::Relaxed) || !self.active() || filmcraft_media::pending::is_set() {
                return None;
            }
            if let filmcraft_render::plan::FramePlan::Image(img) = plan {
                return Some(Picture::Cpu(Rgba { w: img.w, h: img.h, px: img.over_black_with_alpha_rgba8() }));
            }
            let (w, h, px) = self.posters.lock().unwrap_or_else(PoisonError::into_inner).render(&plan)?;
            return Some(Picture::Sequence(Rgba { w: w as usize, h: h as usize, px }));
        }
        if !matches!(job.project.item(item)?.kind, filmcraft_project::ItemKind::Media(_)) {
            return None;
        }
        let src = provider.source(item)?;
        if src.info().kind != filmcraft_media::MediaKind::Movie {
            return None;
        }
        let req = filmcraft_media::FrameRequest { time: job.time, scale: job.scale };
        let (f, turns) = filmcraft_frame::with_resident_nv12(true, || src.video_frame_unturned(req)).ok()?;
        if turns != 0 || job.cancel.load(Ordering::Relaxed) || filmcraft_media::pending::is_set() {
            return None;
        }
        let pipe = filmcraft_color::ColorPipeline::REC709;
        let full = src.info().video.as_ref().map_or(f.width, |v| v.width);
        let n = filmcraft_render::decimation(f.width as f32, full as f32 * job.scale);
        // Software codecs already returned the right picture. Do not fetch it
        // a second time just because this device also supports native video.
        if !matches!(f.data, filmcraft_frame::PixelData::Nv12(_)) {
            let img = colorman::decode(&job.project, item, &f, n, &pipe);
            return Some(Picture::Cpu(Rgba { w: img.w, h: img.h, px: img.over_black_with_alpha_rgba8() }));
        }
        if colorman::needs_management(&pipe, colorman::source_space(&job.project, item, &f), &f) {
            return None;
        }
        let (w, h) = f.decimated_size(n);
        if w.saturating_mul(h) > 256 * 256 || job.cancel.load(Ordering::Relaxed) || !self.active() {
            return None;
        }
        let view = filmcraft_frame::with_resident_nv12(true, || self.renderer.render(&f, n))?;
        Some(Picture::Native(Tile { view, size: (w as u32, h as u32) }))
    }

    fn take(&self, key: &FrameKey) -> Option<Tile> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let at = pending.iter().position(|(k, _)| k == key)?;
        pending.remove(at).map(|(_, tile)| tile)
    }
}

impl FrameServer {
    pub(crate) fn set_thumbnail_device(&self, gpu: Option<&crate::GpuState>) {
        let tiles = gpu.and_then(|gpu| {
            let enabled = gpu.resident_nv12.clone()?;
            let rs = &gpu.render_state;
            Some(Arc::new(Tiles {
                device: rs.device.clone(),
                queue: rs.queue.clone(),
                posters: Mutex::new(gpu.compositor.posters()),
                renderer: filmcraft_gpu::thumbnail::Thumbnails::new(&rs.device, &rs.queue),
                enabled,
                broken: gpu.broken.clone(),
                pending: Default::default(),
            }))
        });
        *self.shared.tiles.lock().unwrap_or_else(PoisonError::into_inner) = tiles;
    }

    pub(crate) fn take_tile(&self, key: &FrameKey) -> Option<Tile> {
        let tiles = self.shared.tiles.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
        tiles.active().then(|| tiles.take(key))?
    }
}

/// A miss uses the existing item path, including CPU recovery after a failed import.
pub(super) fn try_thumbnail(sh: &Shared, job: &Job, pool: &Arc<MediaPool>, services: &Arc<dyn Services>) -> bool {
    let (Target::TimelineTile(item) | Target::Poster(item)) = job.key.target else { return false };
    let Some(tiles) = sh.tiles.lock().unwrap_or_else(PoisonError::into_inner).clone() else { return false };
    let Some(picture) = tiles.render(job, item, &provider(job, pool, services)) else { return false };
    if job.cancel.load(Ordering::Relaxed) || filmcraft_media::pending::is_set() {
        return false;
    }
    let tile = match picture {
        Picture::Native(tile) => tile,
        Picture::Sequence(img) => {
            let mut stats = sh.stats.lock().unwrap_or_else(PoisonError::into_inner);
            stats.sequence_posters += 1;
            stats.poster_readbacks += 1;
            stats.poster_bytes += img.px.len() as u64;
            drop(stats);
            sh.done.lock().unwrap_or_else(PoisonError::into_inner).insert(job.key, Arc::new(img));
            return true;
        }
        Picture::Cpu(img) => {
            sh.done.lock().unwrap_or_else(PoisonError::into_inner).insert(job.key, Arc::new(img));
            return true;
        }
    };
    let (w, h) = tile.size;
    if matches!(job.key.target, Target::TimelineTile(_)) {
        // Only a handoff, bounded to 8 MiB even when the user has scrolled away.
        let mut pending = tiles.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|(k, _)| *k != job.key);
        if pending.len() >= 32 {
            pending.pop_front();
        }
        pending.push_back((job.key, tile));
        drop(pending);
        sh.stats.lock().unwrap_or_else(PoisonError::into_inner).native_tiles += 1;
    } else {
        let Some(px) = filmcraft_gpu::thumbnail_rgba(&tiles.device, &tiles.queue, &tile.view, w, h) else { return false };
        let mut stats = sh.stats.lock().unwrap_or_else(PoisonError::into_inner);
        stats.poster_readbacks += 1;
        stats.poster_bytes += px.len() as u64;
        drop(stats);
        if !job.cancel.load(Ordering::Relaxed) {
            sh.done.lock().unwrap_or_else(PoisonError::into_inner).insert(job.key, Arc::new(Rgba { w: w as usize, h: h as usize, px }));
        }
    }
    true
}
