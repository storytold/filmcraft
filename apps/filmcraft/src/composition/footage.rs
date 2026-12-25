//! A bin source is independent of the optional session-wide foreground.
//! The timeline maps each clip to its own media time before requesting a frame.
use effectcraft_linked_render::{Composition, CompositionEntry, Footage, ItemId};
use eframe::wgpu;
use filmcraft_engine::compositions::{Entry, RenderIssues, Selection, media_info};
use filmcraft_frame::{AudioBuffer, CompositionPicture, PixelData, VideoFrame};
use filmcraft_gpu::CompositionTarget;
use filmcraft_media::{FrameRequest, MediaError, MediaInfo, MediaSource, SharedSource};
use filmcraft_time::{FrameRate, Tick};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

fn entry(e: &CompositionEntry) -> Entry {
    Entry {
        id: e.id.0,
        name: e.name.clone(),
        folder: e.folder.clone(),
        width: e.width,
        height: e.height,
        frame_rate: FrameRate::new(i64::from(e.rate_num), i64::from(e.rate_den)),
        par: filmcraft_project::sane_par(((e.pixel_aspect * 1_000_000.).round() as u32, 1_000_000)),
        has_audio: e.has_audio,
        duration: Tick(e.duration.0),
        root: e.root,
    }
}

pub(super) fn catalog(path: &Path) -> Result<Selection, String> {
    let (entries, bytes) = effectcraft_linked_render::catalog_snapshot(path)?;
    Ok(Selection { entries: entries.iter().map(entry).collect(), confirm: super::trust::confirmation(path, &bytes) })
}

pub(super) fn validate(path: &Path, ids: &[u64]) -> Result<(), String> {
    let items = ids.iter().copied().map(ItemId).collect::<Vec<_>>();
    if let Some((canonical, bytes)) = super::trust::verified(path) {
        effectcraft_linked_render::validate_trusted_selection(&canonical, &items, &bytes)
    } else {
        effectcraft_linked_render::validate_selection(path, &items).map_err(restricted)
    }
}

pub(super) fn open(path: &Path, id: u64, issues: RenderIssues) -> Result<SharedSource, String> {
    let (path, footage, trusted) = if let Some((canonical, bytes)) = super::trust::verified(path) {
        let footage = Footage::open_trusted(&canonical, ItemId(id), &bytes)?;
        (canonical, footage, true)
    } else {
        (path.to_owned(), Footage::open(path, ItemId(id)).map_err(restricted)?, false)
    };
    if footage.entry().has_audio && !footage.has_audio() {
        return Err(restricted("The selected composition has audio.".to_owned()));
    }
    let info = media_info(&entry(footage.entry()));
    let frame = u64::from(footage.entry().width) * u64::from(footage.entry().height) * 16;
    Ok(Arc::new(Source { info, scene: Arc::new(Scene { frame, path, trusted, issues, footage: Mutex::new(footage) }) }))
}

fn restricted(error: String) -> String {
    format!("{error} To use the full EffectCraft renderer, trust this saved project in Import or Replace Footage.")
}

struct Scene {
    issues: RenderIssues,
    frame: u64,
    path: PathBuf,
    trusted: bool,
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

    fn audio(&self, start: i64, frames: usize, sample_rate: u32) -> filmcraft_media::Result<AudioBuffer> {
        if !self.info.has_audio() {
            return Err(MediaError::NoStream("audio"));
        }
        mix_stereo(start, frames, sample_rate, self.info.duration, |t, count| {
            self.scene
                .footage
                .lock()
                .map_err(|_| MediaError::Decode("composition unavailable".into()))?
                .audio(effectcraft_linked_render::Tick(t.0), count, sample_rate)
                .map_err(MediaError::Decode)
        })
        .inspect_err(|error| self.scene.issues.report(&error.to_string()))
    }
}

fn mix_stereo(
    start: i64,
    frames: usize,
    sample_rate: u32,
    duration: Tick,
    mut mix: impl FnMut(Tick, usize) -> filmcraft_media::Result<Vec<f32>>,
) -> filmcraft_media::Result<AudioBuffer> {
    filmcraft_media::bounded_audio_dimensions(sample_rate, 2)?;
    filmcraft_media::validate_audio_buffer_shape(2, frames)?;
    let mut out = AudioBuffer::silence(sample_rate, 2, frames);
    let rate = i64::from(sample_rate);
    let end = duration.to_units_floor(rate);
    let end = end + i64::from(Tick::from_units(end, rate) < duration);
    let first = start.max(0);
    let last = start.saturating_add(frames as i64).min(end);
    if last <= first {
        return Ok(out);
    }
    // Keep EC's intermediate stereo blocks bounded even for long exports.
    let mut pos = first;
    while pos < last {
        let mut t = Tick::from_units(pos, rate);
        // EC floors the timestamp back to a sample. Round up for rates
        // that do not divide the common clock, or every block repeats one sample.
        if t.to_units_floor(rate) < pos {
            t.0 = t.0.saturating_add(1);
        }
        let count = (last - pos).min(1 << 20) as usize;
        let samples = mix(t, count)?;
        if samples.len() != count * 2 {
            return Err(MediaError::Decode("incorrect stereo composition mix length".into()));
        }
        let offset = (pos - start) as usize;
        for (index, stereo) in samples.as_chunks::<2>().0.iter().enumerate() {
            out.channels[0][offset + index] = stereo[0];
            out.channels[1][offset + index] = stereo[1];
        }
        pos += count as i64;
    }
    Ok(out)
}

#[test]
fn composition_mix_preserves_sample_boundaries_stereo_and_padding() {
    let mix = |t: Tick, count: usize| {
        let start = t.to_units_floor(44101);
        Ok((0..count)
            .flat_map(|i| {
                let n = (start + i as i64 + 1) as f32;
                [n, -n]
            })
            .collect::<Vec<_>>())
    };
    let duration = Tick::from_units(3, 44101);
    let all = mix_stereo(-1, 5, 44101, duration, mix).unwrap();
    assert_eq!(all.interleaved(), [0., 0., 1., -1., 2., -2., 3., -3., 0., 0.]);
    let part = mix_stereo(1, 3, 44101, duration, mix).unwrap();
    assert_eq!(part.interleaved(), all.interleaved()[4..]);
    assert!(mix_stereo(0, 1, 44101, duration, |_, _| Ok(vec![0.])).is_err());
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

/// Keep two independent renderers for alternating layers or a transition.
/// The key is the opened source, never its path, name or project-local ID.
/// Cached frames do not pin their source through this weak key.
struct Recent<S, W> {
    entries: Vec<(Weak<S>, W)>,
}

impl<S, W> Default for Recent<S, W> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<S, W> Recent<S, W> {
    fn render<L, R>(
        &mut self,
        scene: &Arc<S>,
        reserve: impl Fn(bool) -> Result<L, String>,
        prepare: impl FnOnce(L) -> Result<W, String>,
        render: impl FnOnce(&mut W) -> Result<R, String>,
    ) -> Result<R, String> {
        self.entries.retain(|(source, _)| source.strong_count() > 0);
        let key = Arc::downgrade(scene);
        let mut workspace = if let Some(index) = self.entries.iter().position(|(source, _)| source.ptr_eq(&key)) {
            let (_, workspace) = self.entries.remove(index);
            // Consecutive use of just the latest clip: release the previous
            // shot even if it is still in the bin or a decoded frame cache.
            if index == self.entries.len() {
                self.entries.clear();
            }
            workspace
        } else {
            if self.entries.len() == 2 {
                self.entries.remove(0);
            }
            let lease = if self.entries.is_empty() {
                reserve(false)?
            } else {
                reserve(true).or_else(|_| {
                    // A small device must be able to switch clips. Return the
                    // old lease before re-sampling for the mandatory renderer.
                    self.entries.clear();
                    reserve(false)
                })?
            };
            prepare(lease)?
        };
        // A failed renderer and its reservation must never re-enter the cache.
        let result = render(&mut workspace)?;
        self.entries.push((key, workspace));
        Ok(result)
    }
}

/// Each retained clip owns its scratch image for as long as it holds
/// the shared reservation. Conversion to a layer is submitted before reuse.
struct Workspace {
    renderer: Mutex<Composition>,
    buffer: wgpu::Buffer,
    _lease: Arc<dyn Send + Sync>,
}

struct Claim {
    allocated: Arc<AtomicBool>,
    lease: Arc<dyn Send + Sync>,
}

fn claim(target: &CompositionTarget, frame: u64, extra: bool) -> Result<Claim, String> {
    use craft_gpu_link::budget::{Buffers, choose};
    let budget = filmcraft::link::composition_budget(&target.adapter);
    let free = if extra { filmcraft::link::available_ram() } else { None };
    let allocated = Arc::new(AtomicBool::new(false));
    // The pair probe protects the playing clip as well as a potential
    // successor. We retain only the single new renderer charge and its GPU
    // claim. The first clip is already accounted for until its own eviction.
    let (_, lease) = super::provider::RENDERERS.reserve(frame, free, |pair| {
        if extra && !pair {
            return Err("no spare composition RAM".into());
        }
        budget.reserve_for_handoff(false, &mut false, &allocated, |room, storage, active| {
            if extra && (room.is_none() || storage.is_none()) {
                return None;
            }
            choose(room, storage, active, Buffers::Foreground { frame }, true, false)
        })
    })?;
    Ok(Claim { allocated, lease })
}

impl Picture {
    fn prepare(&self, target: &CompositionTarget, frame: u64, claim: Claim) -> Result<Workspace, String> {
        let source = self.scene.footage.lock().map_err(|_| "composition unavailable")?;
        let cache = &super::provider::current()?.cache;
        let open = if self.scene.trusted {
            effectcraft_linked_render::DeviceCache::open_trusted_verified
        } else {
            effectcraft_linked_render::DeviceCache::open_verified
        };
        let mut renderer = open(cache, &self.scene.path, Some(source.entry().id), &target.adapter, &target.device, &target.queue, source.bytes())?;
        renderer.limit_clip_caches();
        let buffer = target.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("filmcraft-composition-source"),
            size: frame,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        claim.allocated.store(true, Ordering::Release);
        Ok(Workspace { renderer: Mutex::new(renderer), buffer, _lease: claim.lease })
    }
}

impl CompositionPicture for Picture {
    fn linear_pixels(&self) -> Result<Arc<Vec<f32>>, String> {
        self.scene
            .footage
            .lock()
            .map_err(|_| "composition unavailable".to_owned())
            .and_then(|mut source| source.render_cpu(self.time))
            .map(Arc::new)
            .inspect_err(|error| self.scene.issues.report(error))
    }

    fn render(&self, target: &mut dyn std::any::Any) -> Result<u64, String> {
        let target = target.downcast_mut::<CompositionTarget>().ok_or("incompatible composition target")?;
        target.output = None;
        let mut cache = target.workspace.take().and_then(|w| w.downcast::<Recent<Scene, Workspace>>().ok()).unwrap_or_default();
        let frame = self.scene.frame;
        let result = cache.render(
            &self.scene,
            |extra| claim(target, frame, extra),
            |claim| self.prepare(target, frame, claim),
            |workspace| {
                let renderer = workspace.renderer.get_mut().map_err(|_| "composition renderer unavailable")?;
                let uploads = renderer.render_into(self.time, 1, &workspace.buffer)?;
                Ok((workspace.buffer.clone(), uploads.rgba_bytes.saturating_add(uploads.matte_bytes)))
            },
        );
        if !cache.entries.is_empty() {
            target.workspace = Some(cache);
        }
        let (buffer, uploaded) = result?;
        target.output = Some(buffer);
        Ok(uploaded)
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Recent};
    use std::cell::Cell;

    #[test]
    fn alternating_sources_reuse_workspaces_but_replacements_and_failures_do_not() -> Result<(), String> {
        let a = Arc::new("shot");
        let b = Arc::new("other");
        let replacement = Arc::new("shot");
        let mut cache = Recent::default();
        let opens = Cell::new(0);
        let mut draw = |source: &Arc<_>, fail| {
            cache.render(
                source,
                |_| Ok(()),
                |()| {
                    opens.set(opens.get() + 1);
                    Ok(opens.get())
                },
                |index| if fail { Err("render failed".into()) } else { Ok(*index) },
            )
        };
        let first = draw(&a, false)?;
        let second = draw(&b, false)?;
        assert_eq!(draw(&a, false)?, first);
        assert_eq!(draw(&b, false)?, second);
        let next = draw(&replacement, false)?;
        assert_ne!(next, first);
        assert_ne!(draw(&a, false)?, first);
        assert!(draw(&replacement, true).is_err());
        assert_ne!(draw(&replacement, false)?, next);
        Ok(())
    }

    #[test]
    fn failed_pair_admission_returns_the_previous_charge_before_single_retry() -> Result<(), String> {
        let a = Arc::new(1);
        let b = Arc::new(2);
        let held = Arc::new(());
        let mut cache = Recent::default();
        let mut draw = |source: &Arc<_>, allow: bool| {
            cache.render(
                source,
                |extra| {
                    if !extra {
                        assert_eq!(Arc::strong_count(&held), 1);
                    } else if !allow {
                        return Err("unknown headroom".into());
                    }
                    Ok(held.clone())
                },
                Ok,
                |_| Ok(()),
            )
        };
        draw(&a, true)?;
        draw(&b, false)?;
        assert_eq!(Arc::strong_count(&held), 2);
        draw(&a, true)?;
        assert_eq!(Arc::strong_count(&held), 3);
        draw(&a, true)?;
        assert_eq!(Arc::strong_count(&held), 2);
        drop(a);
        draw(&b, true)?;
        assert_eq!(Arc::strong_count(&held), 2);
        Ok(())
    }
}
