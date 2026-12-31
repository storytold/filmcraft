//! Views of footage alone (the Footage panel, the Project panel's thumbnail) for HLG footage that
//! compositions convert for SDR ([`crate::color::Pipe::hlg_to_sdr`]). Its picture depends on the
//! project's whole colour pipeline, so the views render it through the compositor, as the one
//! layer of a composition of its own: they show what a comp shows by construction, every comp
//! step included. Other footage is drawn as decoded, with its Cineon Settings
//! ([`crate::cineon_frame`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use effectcraft_project::{Comp, Footage, FootageKind, Item, ItemId, ItemKind, LayerSource, Project, ProjectSettings, build};
use effectcraft_time::Tick;

use crate::{CancellableFootage, FootageSource, Image, RenderOpts, Renderer, color, disk_cache, is_vector_footage};

/// Footage as the one layer of a composition of its size, pixel aspect, frame rate and duration,
/// in a project of its own with the project's settings. Vector footage is continuously
/// rasterised there.
pub struct FootageView {
    project: Project,
    comp: ItemId,
}

impl FootageView {
    /// The view of footage `item` (`f`) in a project with `settings`, where compositions convert
    /// its HLG for SDR. `None` for footage views draw as decoded: footage the conversion doesn't
    /// reach, and missing footage, which has no frame to draw.
    pub fn of(settings: &ProjectSettings, item: ItemId, f: &Footage) -> Option<FootageView> {
        if f.missing {
            return None;
        }
        color::Pipe::of(settings).hlg_to_sdr(f)?;
        let mut project = Project { settings: settings.clone(), ..Project::default() };
        // The footage keeps its id, which footage sources may cache by. Views show the footage
        // itself, as they show other footage, not its proxy.
        let footage = Item {
            id: item,
            name: String::new(),
            label: Default::default(),
            comment: String::new(),
            parent: None,
            kind: ItemKind::Footage(f.clone()),
            proxy: None,
        };
        project.items.insert(item, footage);
        // Ids that depend only on the footage's, so the view's key changes only with what it shows.
        if project.next_id == item.0 {
            project.next_id += 1;
        }
        // (a still is one frame long: the comp's duration is at least one frame)
        let duration = if f.kind == FootageKind::Still { Tick::ZERO } else { f.looped_duration() };
        let comp = Comp { pixel_aspect: f.pixel_aspect, ..Comp::new(f.width, f.height, f.frame_rate, duration) };
        let id = project.add_item("", Default::default(), None, ItemKind::Comp(comp.into()));
        let comp = project.comp(id)?.clone();
        let mut layer = build::layer(&mut project, &comp, "", LayerSource::Footage { item }, (f.width, f.height), None);
        // Vector footage is drawn at the view's scale, as Continuously Rasterize draws it and as
        // views draw other vector footage: its declared size can be a 16384² canvas, gigabytes of
        // pixels to rasterise for a thumbnail.
        layer.switches.collapse = is_vector_footage(f);
        project.comp_mut(id)?.layers.push(layer);
        Some(FootageView { project, comp: id })
    }

    /// What the view's pixels depend on, as a key: the composition's content as the disk cache
    /// keys its frames ([`disk_cache::comp_content_key`]), which holds the project's settings and
    /// the footage.
    pub fn key(&self) -> u128 {
        disk_cache::comp_content_key(&self.project, self.comp)
    }

    /// The view at source time `t` (premultiplied): the composition rendered at `scale` (1 = the
    /// footage's size) on the CPU, from `footage`. `None` when no picture of the footage was read,
    /// as for footage drawn as decoded, so callers keep nothing and read it again.
    pub fn frame(&self, footage: &dyn FootageSource, t: Tick, scale: f64) -> Option<Arc<Image>> {
        // Held to the comp's last frame, where its layer still draws: a still's comp is one frame
        // long and the Footage panel's time can run past it, and a movie whose duration ends off
        // the frame grid has a final partial frame, which views of footage drawn as decoded show.
        let end = self.project.comp(self.comp).map_or(Tick::ZERO, Comp::last_frame_time);
        let t = t.clamp(Tick::ZERO, end);
        // A failed read leaves the footage's layer out, so the comp's frame alone would be the
        // empty frame of transparent footage: the compositor's own reads say whether it read.
        // (never called off here: a caller that calls its reads off gives a source that does)
        let pictured = AtomicBool::new(false);
        let read = CancellableFootage { inner: footage, cancel: Arc::default(), pictured: Some(&pictured) };
        let img = Renderer::new(&self.project, &read, RenderOpts { scale, ..RenderOpts::default() }).comp_frame(self.comp, t);
        pictured.load(Ordering::Relaxed).then(|| Arc::new(img))
    }
}
