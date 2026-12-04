use std::collections::HashMap;
use std::sync::{OnceLock, atomic::Ordering};

use eframe::wgpu;
use filmcraft_scopes::Signal;
use filmcraft_scopes::gpu::{GpuScopes, ScopeSettings, ScopeTexture, SignalTexture};

use crate::dock::{LayoutExt, PanelKind};
use crate::frames::{FrameKey, PLAYING_REVISION_LAG, Target};
use crate::{FilmcraftApp, GpuState};

pub(crate) enum ScopeInput<'a> {
    Preview(&'a wgpu::TextureView, (u32, u32)),
    Signal(&'a Signal),
}

#[derive(Default)]
struct ImageSlot {
    rendered: Option<(u64, u64, bool)>,
    output: Option<ScopeTexture>,
    registered: Option<(egui::TextureId, wgpu::TextureView)>,
}

#[derive(Default)]
pub(crate) struct LiveScopes {
    pipeline: OnceLock<Option<GpuScopes>>,
    uploaded: SignalTexture,
    uploaded_key: Option<(u64, u64)>,
    images: HashMap<String, ImageSlot>,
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
/// renders; anything else needs the current revision, and the frame asked for.
fn follows_monitor(shown: FrameKey, revision: u64, frame: i64, reference: bool, playing: bool) -> bool {
    let follows_playback = playing && !reference;
    let current =
        shown.revision == revision || (follows_playback && shown.revision < revision && shown.revision.saturating_add(PLAYING_REVISION_LAG) >= revision);
    current && (follows_playback || shown.frame == frame)
}

impl FilmcraftApp {
    #[cfg(test)]
    pub(crate) fn rendered_scope_key(&self, slot: &str) -> Option<(u64, u64, bool)> {
        self.gpu.as_ref()?.scopes.images.get(slot)?.rendered
    }

    pub(crate) fn supports_gpu_scopes(&self) -> bool {
        if crate::panels::menu_dialogs::software_renderer(self) {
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
                        let format = rs.adapter.get_texture_format_features(filmcraft_scopes::gpu::OUTPUT_FORMAT);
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
        if !self.supports_gpu_scopes() || !self.ui.dock.is_visible(PanelKind::Program) {
            return None;
        }
        let gpu = self.gpu.as_ref()?;
        let shown = self.program_picture()?;
        if gpu.last_key != Some(shown)
            || self.session.document_epoch != gpu.presented_epoch
            || !matches!(shown.target, Target::SequencePlan(id,_) if Some(id)==self.session.state.active_sequence)
            || !follows_monitor(shown, self.session.revision, frame, reference, self.playback.playing)
        {
            return None;
        }
        Some((shown, gpu.presented_view.clone()?, gpu.size))
    }

    pub(crate) fn gpu_scope_texture(
        &mut self,
        slot: &str,
        key: u64,
        source_key: u64,
        input: ScopeInput<'_>,
        settings: ScopeSettings,
    ) -> Option<egui::TextureId> {
        if !self.supports_gpu_scopes() {
            return None;
        }
        let gpu = self.gpu.as_mut()?;
        let state = &gpu.render_state;
        let epoch = self.session.document_epoch;
        let cache_key = (epoch, key, matches!(input, ScopeInput::Preview(_, _)));
        let image = gpu.scopes.images.entry(slot.to_owned()).or_default();
        if image.rendered == Some(cache_key) {
            return image.registered.as_ref().map(|r| r.0);
        }
        let (source, size) = match input {
            ScopeInput::Preview(view, size) => (view, size),
            ScopeInput::Signal(signal) => {
                if gpu.scopes.uploaded_key != Some((epoch, source_key)) {
                    gpu.scopes.uploaded.upload(&state.device, &state.queue, signal)?;
                    gpu.scopes.uploaded_key = Some((epoch, source_key));
                }
                (gpu.scopes.uploaded.view()?, (signal.w as u32, signal.h as u32))
            }
        };
        let pipeline = gpu.scopes.pipeline.get_mut()?.as_mut()?;
        if !pipeline.render(&state.device, &state.queue, source, size, settings, &mut image.output) {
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
