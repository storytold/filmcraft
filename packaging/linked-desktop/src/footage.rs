//! A bin source is independent of the optional session-wide foreground.
//! The timeline maps each clip to its own media time before requesting a frame.
use effectcraft_linked_render::{Composition, CompositionEntry, Footage, ItemId};
use filmcraft_engine::compositions::{Entry, media_info};
use filmcraft_frame::{AudioBuffer, CompositionPicture, PixelData, VideoFrame};
use filmcraft_gpu::CompositionTarget;
use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource, SharedSource};
use filmcraft_time::{FrameRate, Tick};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

fn entry(e: &CompositionEntry) -> Entry {
    Entry {
        id: e.id.0,
        name: e.name.clone(),
        folder: e.folder.clone(),
        width: e.width,
        height: e.height,
        frame_rate: FrameRate::new(i64::from(e.rate_num), i64::from(e.rate_den)),
        duration: Tick(e.duration.0),
        root: e.root,
    }
}

pub(super) fn catalog(path: &Path) -> Result<Vec<Entry>, String> {
    Ok(effectcraft_linked_render::catalog(path)?.iter().map(entry).collect())
}

pub(super) fn validate(path: &Path, ids: &[u64]) -> Result<(), String> {
    let items = ids.iter().copied().map(ItemId).collect::<Vec<_>>();
    effectcraft_linked_render::validate_selection(path, &items)
}

pub(super) fn open(path: &Path, id: u64) -> Result<SharedSource, String> {
    let footage = Footage::open(path, ItemId(id))?;
    let info = media_info(&entry(footage.entry()));
    Ok(Arc::new(Source { info, scene: Arc::new(Scene { path: path.to_owned(), footage: Mutex::new(footage) }) }))
}

struct Scene {
    path: PathBuf,
    footage: Mutex<Footage>,
}

struct Source {
    info: MediaInfo,
    scene: Arc<Scene>,
}

impl MediaSource for Source {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        self.video_frame_unturned(req)?.0.cpu_pixels().map(Arc::new).map_err(MediaError::Decode)
    }

    fn video_frame_unturned(&self, req: FrameRequest) -> filmcraft_media::Result<(Arc<VideoFrame>, u8)> {
        let video = self.info.video.as_ref().ok_or(MediaError::NoStream("video"))?;
        if req.time < Tick::ZERO || req.time >= self.info.duration {
            return Err(MediaError::Decode("outside linked composition duration".into()));
        }
        let picture = Picture { scene: self.scene.clone(), time: effectcraft_linked_render::Tick(req.time.0) };
        Ok((
            Arc::new(VideoFrame {
                data: PixelData::Composition(Arc::new(picture)),
                width: video.width,
                height: video.height,
                pts: req.time,
                par: video.par,
                color: video.color,
            }),
            0,
        ))
    }

    fn audio(&self, _start: i64, _frames: usize, _sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        Err(MediaError::NoStream("audio"))
    }
}

struct Picture {
    scene: Arc<Scene>,
    time: effectcraft_linked_render::Tick,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Composition").field("time", &self.time).finish_non_exhaustive()
    }
}

/// Retain a single renderer and scratch image per compositor. The conversion
/// to an immutable layer texture is submitted before this buffer can be reused.
struct Workspace {
    source: Weak<Scene>,
    renderer: Mutex<Composition>,
    buffer: wgpu::Buffer,
    _lease: Arc<dyn Send + Sync>,
}

impl Picture {
    fn prepare(&self, target: &CompositionTarget) -> Result<Workspace, String> {
        use craft_gpu_link::budget::{Buffers, choose};
        let source = self.scene.footage.lock().map_err(|_| "composition unavailable")?;
        let e = source.entry();
        let frame = u64::from(e.width) * u64::from(e.height) * 16;
        let budget = filmcraft::link::composition_budget(&target.adapter);
        let (_, lease) = budget.reserve(false, |room, storage, active| choose(room, storage, active, Buffers::Foreground { frame }, true, false))?;
        let renderer =
            super::provider::current()?.cache.open_verified(&self.scene.path, Some(e.id), &target.adapter, &target.device, &target.queue, source.bytes())?;
        let buffer = target.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("filmcraft-composition-source"),
            size: frame,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Ok(Workspace { source: Arc::downgrade(&self.scene), renderer: Mutex::new(renderer), buffer, _lease: lease })
    }
}

impl CompositionPicture for Picture {
    fn linear_pixels(&self) -> Result<Arc<Vec<f32>>, String> {
        self.scene.footage.lock().map_err(|_| "composition unavailable")?.render_cpu(self.time).map(Arc::new)
    }

    fn render(&self, target: &mut dyn std::any::Any) -> Result<u64, String> {
        let target = target.downcast_mut::<CompositionTarget>().ok_or("incompatible composition target")?;
        let same = target.workspace.as_ref().and_then(|w| w.downcast_ref::<Workspace>()).is_some_and(|w| w.source.ptr_eq(&Arc::downgrade(&self.scene)));
        if !same {
            target.workspace = None;
            target.workspace = Some(Box::new(self.prepare(target)?));
        }
        let workspace = target.workspace.as_mut().and_then(|w| w.downcast_mut::<Workspace>()).ok_or("missing composition workspace")?;
        let renderer = workspace.renderer.get_mut().map_err(|_| "composition renderer unavailable")?;
        let uploads = renderer.render_into(self.time, 1, &workspace.buffer)?;
        target.output = Some(workspace.buffer.clone());
        Ok(uploads.rgba_bytes.saturating_add(uploads.matte_bytes))
    }
}
