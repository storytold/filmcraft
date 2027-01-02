use std::collections::HashMap;
use std::sync::{OnceLock, atomic::Ordering};

use craft_scopes::gpu::{GpuScopes, Sampling, ScopeSettings, ScopeTexture, SignalTexture};
use eframe::wgpu;

use crate::dock::{LayoutExt, PanelKind};
use crate::frames::{FrameKey, PLAYING_REVISION_LAG, Target};
use crate::{FilmcraftApp, GpuState};

struct UploadedSignal {
    epoch: u64,
    key: u64,
    view: wgpu::TextureView,
}

#[derive(Default)]
struct SignalSlot {
    texture: SignalTexture,
    uploaded: Option<UploadedSignal>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TraceSource {
    Preview(FrameKey),
    Signal(u64),
}

#[derive(Default)]
struct ImageSlot {
    rendered: Option<(u64, u64, TraceSource)>,
    output: Option<ScopeTexture>,
    registered: Option<(egui::TextureId, wgpu::TextureView)>,
}

#[derive(Default)]
pub(crate) struct LiveScopes {
    pipeline: OnceLock<Option<GpuScopes>>,
    images: HashMap<String, ImageSlot>,
    signals: HashMap<String, SignalSlot>,
}

impl Drop for GpuState {
    fn drop(&mut self) {
        let mut renderer = self.render_state.renderer.write();
        if let Some(id) = self.texture {
            renderer.free_texture(&id);
        }
        for slot in self.scopes.images.values() {
            if let Some((id, _)) = &slot.registered {
                renderer.free_texture(id);
            }
        }
    }
}

/// Whether the scopes may plot the Program picture `shown` for `frame` at project `revision`.
/// Forward or backward playback follows whatever the monitor shows, including the stand-in of an
/// earlier revision (within [`PLAYING_REVISION_LAG`]) it keeps up while the edited frame
/// renders. A paused or independently parked monitor needs an exact, non-draft frame.
fn follows_monitor(shown: FrameKey, revision: u64, frame: i64, parked: bool, playing: bool) -> bool {
    if playing && !parked {
        revision.checked_sub(shown.revision).is_some_and(|lag| lag <= PLAYING_REVISION_LAG)
    } else {
        !shown.draft && shown.revision == revision && shown.frame == frame
    }
}

impl FilmcraftApp {
    #[cfg(test)]
    pub(crate) fn rendered_scope_key(&self, slot: &str) -> Option<(u64, u64)> {
        let (epoch, key, _) = self.gpu.as_ref()?.scopes.images.get(slot)?.rendered?;
        Some((epoch, key))
    }

    pub(crate) fn supports_gpu_scopes(&self) -> bool {
        if crate::panels::menu_commands::software_renderer(self) {
            return false;
        }
        self.gpu.as_ref().is_some_and(|gpu| {
            !gpu.broken.load(Ordering::Relaxed)
                && gpu
                    .scopes
                    .pipeline
                    .get_or_init(|| {
                        let rs = &gpu.render_state;
                        let caps = rs.adapter.get_downlevel_capabilities();
                        let format = rs.adapter.get_texture_format_features(craft_scopes::gpu::OUTPUT_FORMAT);
                        if !caps.flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS) || !format.allowed_usages.contains(wgpu::TextureUsages::STORAGE_BINDING)
                        {
                            return None;
                        }
                        GpuScopes::new(&rs.device)
                    })
                    .is_some()
        })
    }

    /// The Program texture is reused by the compositor. A reference at another time, a
    /// different document/revision, or a Program panel showing a CPU frame cannot use it.
    pub(crate) fn scope_preview_source(&self, frame: i64, reference: bool) -> Option<(FrameKey, wgpu::TextureView, (u32, u32))> {
        if !self.ui.dock.is_visible(PanelKind::Program) {
            return None;
        }
        let gpu = self.gpu.as_ref()?;
        let shown = self.program_picture()?;
        let parked = reference && !self.ui.panels.reference.ganged;
        if gpu.last_key != Some(shown)
            || self.session.document_epoch != gpu.presented_epoch
            || !matches!(shown.target, Target::SequencePlan(id, _) if Some(id) == self.session.state.active_sequence)
            || !follows_monitor(shown, self.session.monitor_revision(), frame, parked, self.playback.playing)
            || !self.supports_gpu_scopes()
        {
            return None;
        }
        Some((shown, gpu.presented_view.clone()?, gpu.size))
    }

    /// The traces last drawn for `slot`, one per `{slot}-{name}`, while the picture they are
    /// waiting for is still rendering. Only those of the current document count, and only when
    /// every named trace has one; the cache keys still change when the exact picture arrives.
    pub(crate) fn scope_last_textures(&self, slot: &str, names: &[&str]) -> Option<Vec<egui::TextureId>> {
        self.last_textures(slot, names, false)
    }

    /// Like [`Self::scope_last_textures`], but only when every named trace was last drawn from
    /// Program's picture of the active sequence. A signal kept for the slot may be older than
    /// those traces, so it must not replace them before a signal of the current frame lands.
    pub(crate) fn scope_last_preview_textures(&self, slot: &str, names: &[&str]) -> Option<Vec<egui::TextureId>> {
        self.last_textures(slot, names, true)
    }

    fn last_textures(&self, slot: &str, names: &[&str], from_preview: bool) -> Option<Vec<egui::TextureId>> {
        if !self.supports_gpu_scopes() {
            return None;
        }
        let gpu = self.gpu.as_ref()?;
        names
            .iter()
            .map(|name| {
                let image = gpu.scopes.images.get(&format!("{slot}-{name}"))?;
                let (epoch, _, source) = image.rendered?;
                (epoch == self.session.document_epoch).then_some(())?;
                let active = self.session.state.active_sequence;
                (!from_preview || matches!(source, TraceSource::Preview(shown) if matches!(shown.target, Target::SequencePlan(id, _) if Some(id) == active)))
                    .then_some(())?;
                image.registered.as_ref().map(|r| r.0)
            })
            .collect()
    }

    /// Share a single floating-point input across all the traces of a parked reference
    /// or a working-space HDR signal. Never read the monitor back to make this input.
    pub(crate) fn scope_signal_source(&mut self, slot: &str, key: u64, signal: &filmcraft_scopes::Signal) -> Option<(wgpu::TextureView, (u32, u32))> {
        if signal.w > craft_scopes::MAX_SIGNAL_W || signal.h > craft_scopes::MAX_SIGNAL_H || !self.supports_gpu_scopes() {
            return None;
        }
        let gpu = self.gpu.as_mut()?;
        let epoch = self.session.document_epoch;
        let input = gpu.scopes.signals.entry(slot.to_owned()).or_default();
        let size = (signal.w as u32, signal.h as u32);
        if let Some(upload) = &input.uploaded
            && upload.epoch == epoch
            && upload.key == key
        {
            let texture = upload.view.texture();
            return ((texture.width(), texture.height()) == size).then(|| (upload.view.clone(), size));
        }
        let state = &gpu.render_state;
        let uploaded = input.texture.upload_rgb(&state.device, &state.queue, signal.w, signal.h, &signal.rgb)?;
        if gpu.broken.load(Ordering::Relaxed) {
            return None;
        }
        // SignalTexture reuses a same-sized allocation. Give each upload a distinct view
        // so an older clone cannot silently name the new signal in gpu_scope_texture.
        let view = uploaded.texture().create_view(&Default::default());
        input.uploaded = Some(UploadedSignal { epoch, key, view: view.clone() });
        Some((view, size))
    }

    pub(crate) fn gpu_scope_texture(
        &mut self,
        slot: &str,
        key: u64,
        source: &wgpu::TextureView,
        size: (u32, u32),
        settings: ScopeSettings,
    ) -> Option<egui::TextureId> {
        if !self.supports_gpu_scopes() {
            return None;
        }
        let gpu = self.gpu.as_mut()?;
        // A cloned view can outlive a resize, a document change or a device reset.
        let epoch = self.session.document_epoch;
        let input = match settings.sampling {
            Sampling::Decimate if gpu.presented_view.as_ref() == Some(source) && gpu.presented_epoch == epoch && gpu.size == size => {
                let shown = self.program_shown?;
                if gpu.last_key != Some(shown) {
                    return None;
                }
                TraceSource::Preview(shown)
            }
            Sampling::AsIs => {
                let (panel, _) = slot.split_once('-')?;
                let upload = gpu.scopes.signals.get(panel)?.uploaded.as_ref()?;
                if upload.epoch != epoch || &upload.view != source || (source.texture().width(), source.texture().height()) != size {
                    return None;
                }
                TraceSource::Signal(upload.key)
            }
            _ => return None,
        };
        let state = &gpu.render_state;
        let cache_key = (epoch, key, input);
        let image = gpu.scopes.images.entry(slot.to_owned()).or_default();
        if image.rendered == Some(cache_key) {
            return image.registered.as_ref().map(|r| r.0);
        }
        let pipeline = gpu.scopes.pipeline.get_mut()?.as_mut()?;
        if !pipeline.render(&state.device, &state.queue, source, size, settings, &mut image.output) || gpu.broken.load(Ordering::Relaxed) {
            return None;
        }
        let view = &image.output.as_ref()?.view;
        let id = match &image.registered {
            Some((id, previous)) if previous == view => *id,
            Some((id, _)) => {
                state.renderer.write().update_egui_texture_from_wgpu_texture(&state.device, view, wgpu::FilterMode::Linear, *id);
                *id
            }
            None => state.renderer.write().register_native_texture(&state.device, view, wgpu::FilterMode::Linear),
        };
        image.registered = Some((id, view.clone()));
        image.rendered = Some(cache_key);
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::ItemId;

    fn shown(revision: u64, frame: i64) -> FrameKey {
        FrameKey { target: Target::Item(ItemId(1)), frame, size: 250, revision, draft: false }
    }

    #[test]
    fn only_a_monitor_following_playback_can_reuse_a_draft_picture() {
        let draft = FrameKey { draft: true, ..shown(12, 4) };
        assert!(follows_monitor(draft, 12, 4, false, true));
        assert!(!follows_monitor(draft, 12, 4, false, false));
        assert!(!follows_monitor(draft, 12, 4, true, true));
        assert!(follows_monitor(shown(12, 4), 12, 4, true, true));
    }

    #[test]
    fn scopes_follow_the_stand_in_the_monitor_keeps_up_during_playback() {
        let lag = PLAYING_REVISION_LAG;
        // playing: an earlier revision within the lag is what the monitor shows, so it is plotted
        assert!(follows_monitor(shown(100 - lag, 9), 100, 7, false, true));
        assert!(follows_monitor(shown(99, 9), 100, 7, false, true));
        // beyond the lag the monitor does not keep it up either
        assert!(!follows_monitor(shown(99 - lag, 9), 100, 7, false, true));
        // a picture of a revision not yet reached is no stand-in
        assert!(!follows_monitor(shown(101, 9), 100, 7, false, true));
        // paused, or the reference (another time): only the current revision, only the asked frame
        assert!(!follows_monitor(shown(99, 7), 100, 7, false, false));
        assert!(!follows_monitor(shown(99, 7), 100, 7, true, true));
        assert!(follows_monitor(shown(100, 7), 100, 7, false, false));
        assert!(!follows_monitor(shown(100, 9), 100, 7, false, false));
        assert!(follows_monitor(shown(100, 9), 100, 7, false, true));
    }
}
