//! Refresh a docked Program image between editor updates. Only eframe owns
//! the window. egui replays the last paint, hit regions and AccessKit nodes,
//! while Program rebinds its existing native texture to the due GPU view.
use super::FilmcraftApp;
use crate::frames::Target;
use crate::panels::{monitor, monitor_view};
use crate::state::{DisplayMode, Mode};
use egui::{Context, Rect, Shape, TextureId, Ui};
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

// A slow full pass counts towards the interval; never skip input to meet it.
const EDITOR_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);

pub(crate) struct Docked {
    enabled: bool,
    interrupted: bool,
    saved: Option<Saved>,
}

struct Saved {
    start: Instant,
    records: egui::PassRecords,
    textures: HashSet<TextureId>,
    key: Key,
}

#[derive(PartialEq)]
struct Key {
    rect: Rect,
    scale: f32,
    texture: TextureId,
    target: Target,
    revision: u64,
    size: (u32, u32),
    focused: bool,
    access: bool,
}

impl Docked {
    pub(super) fn new() -> Self {
        Self { enabled: std::env::var_os("FILMCRAFT_FULL_EDITOR_PLAYBACK").is_none(), interrupted: false, saved: None }
    }

    pub(super) fn invalidate(&mut self) {
        self.interrupted = true;
        self.saved = None;
    }

    pub(super) fn input(&mut self, input: &egui::RawInput) {
        self.interrupted = false;
        if !input.events.is_empty() || !input.dropped_files.is_empty() || !input.hovered_files.is_empty() || input.viewports.len() != 1 {
            self.invalidate();
        }
    }
}

fn collect(shape: &Shape, textures: &mut HashSet<TextureId>) {
    match shape {
        Shape::Vec(group) => group.iter().for_each(|s| collect(s, textures)),
        Shape::PaintChunk(group) => group.iter().for_each(|s| collect(&s.shape, textures)),
        _ => {
            let id = shape.texture_id();
            if id != TextureId::default() {
                textures.insert(id);
            }
        }
    }
}

impl Saved {
    fn capture(ctx: &Context, start: Instant, mark: egui::PassMark, key: Key) -> Option<Self> {
        let records = ctx.pass_records_since(&mark);
        if records.paints_callback() {
            return None;
        }
        let layers = records.layers().collect::<HashSet<_>>();
        let mut textures = HashSet::new();
        ctx.graphics(|g| {
            for layer in layers {
                if let Some(list) = g.get(layer) {
                    for shape in list.all_entries() {
                        collect(&shape.shape, &mut textures);
                    }
                }
            }
        });
        // A hidden or occluded Program tab leaves the last binding in the
        // renderer. Only a picture actually painted in this pass can opt in.
        textures.contains(&key.texture).then_some(Self { start, records, textures, key })
    }

    fn valid(&self, app: &FilmcraftApp, ctx: &Context, now: Instant, key: &Key) -> bool {
        if self.key != *key || now.saturating_duration_since(self.start) >= EDITOR_INTERVAL {
            return false;
        }
        let Some(gpu) = &app.gpu else { return false };
        let manager = ctx.tex_manager();
        let textures = manager.read();
        let renderer = gpu.render_state.renderer.read();
        self.textures.iter().all(|id| match id {
            TextureId::Managed(_) => textures.meta(*id).is_some(),
            TextureId::User(_) => renderer.texture(id).is_some(),
        })
    }
}

impl FilmcraftApp {
    fn docked_key(&self, ui: &Ui) -> Result<Key, &'static str> {
        let ctx = ui.ctx();
        let view = &self.ui.program;
        if !self.docked.enabled {
            return Err("dockedDisabled");
        }
        if self.docked.interrupted {
            return Err("dockedInterrupted");
        }
        if !self.playback.playing
            || self.playback.preroll.is_some()
            || self.playback.hidden
            || self.playback.speed != 1.0
            || self.source_playback.clock.playing
            || self.ui.mode != Mode::Edit
            || self.ui.fullscreen_program
            // Leave ordinary playback alone until the editor misses refreshes.
            // A missing decoded picture alone is not a reason to run faster.
            || (self.session.sequence_rate().as_f64() <= 60.0 && self.playback.meter.no_refresh < 3)
        {
            return Err("dockedTransport");
        }
        if self.ui_error.is_some()
            || self.graphics_notice.is_some()
            || self.panic_next_frame
            || self.pending_pick()
            || self.ui.eyedropper.is_some()
            || self.mask_pen.is_some()
            || self.session.state.selected_mask.is_some()
        {
            return Err("dockedOverlay");
        }
        if !self.session.state.selection.is_empty() {
            return Err("dockedSelection");
        }
        if self.session.export_queue.is_active()
            || crate::jobs::running_export(self).is_some()
            || view.multicam
            || view.display != DisplayMode::Composite
            || !monitor_view::uses_gpu_compositor(self, monitor::Which::Program, view)
        {
            return Err("dockedMode");
        }
        if ctx.viewport_id() != egui::ViewportId::ROOT || ctx.current_pass_index() != 0 || ctx.will_discard() || egui::Popup::is_any_open(ctx) {
            return Err("dockedDialog");
        }
        if ctx.input(|i| {
            i.pointer.any_down()
                || !i.events.is_empty()
                || !i.keys_down.is_empty()
                || i.modifiers.any()
                || i.raw.viewports.len() != 1
                || i.viewport().visible() == Some(false)
        }) {
            return Err("dockedInput");
        }
        let gpu = self.gpu.as_ref().ok_or("dockedNoGpu")?;
        #[cfg(feature = "linked-preview")]
        if gpu.link.active() || gpu.link.suspended() {
            return Err("dockedLinked");
        }
        let target = gpu.last_key.ok_or("dockedWaiting")?.target;
        if gpu.broken.load(Ordering::Relaxed) || !matches!(target, Target::SequencePlan(id, _) if Some(id) == self.session.state.active_sequence) {
            return Err("dockedTarget");
        }
        Ok(Key {
            rect: ctx.content_rect(),
            scale: ctx.pixels_per_point(),
            texture: gpu.texture.ok_or("dockedWaiting")?,
            target,
            revision: self.session.render_revision(),
            size: gpu.size,
            focused: ctx.input(|i| i.focused),
            access: ctx.with_accesskit_parents(|_| ()).is_some(),
        })
    }

    fn note_docked(&mut self, stage: &'static str) {
        #[cfg(windows)]
        if self.playback.playing && self.presentation.benchmark.enabled() {
            self.presentation.benchmark.count(stage);
        }
        #[cfg(not(windows))]
        let _ = stage;
    }

    pub(super) fn editor_or_picture(&mut self, ui: &mut Ui) {
        let saved = self.docked.saved.take();
        let key = match self.docked_key(ui) {
            Ok(key) => key,
            Err(reason) => {
                self.note_docked(reason);
                self.frame(ui);
                return;
            }
        };
        let start = Instant::now();
        let ctx = ui.ctx().clone();
        if let Some(saved) = saved
            && saved.valid(self, &ctx, start, &key)
            && monitor::update_program_texture(self, &ctx) == Some(key.texture)
            && self.docked_key(ui).as_ref() == Ok(&key)
        {
            ctx.replay_pass_records(&saved.records, &egui::RecordShift::none(Rect::EVERYTHING));
            self.docked.saved = Some(saved);
            #[cfg(windows)]
            if self.presentation.benchmark.enabled() {
                self.presentation.benchmark.end("dockedPicture", Some(start));
            }
            return;
        }
        let mark = ctx.pass_mark();
        self.frame(ui);
        // The layout can grow the root Ui's allocation and the monitor can
        // replace its binding. Keep the final binding in viewport coordinates.
        match self.docked_key(ui) {
            Err(reason) => self.note_docked(reason),
            Ok(_) if !self.retired_tiles.is_empty() => self.note_docked("dockedRetired"),
            Ok(painted) => {
                self.docked.saved = Saved::capture(&ctx, start, mark, painted);
                self.note_docked(if self.docked.saved.is_some() { "dockedCapture" } else { "dockedNoImage" });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_monitor_cannot_replay_an_old_binding_and_input_revokes_a_visible_one() {
        let ctx = Context::default();
        let texture = TextureId::User(3);
        let mut dock = Docked::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let key = || Key {
                rect: ui.max_rect(),
                scale: ctx.pixels_per_point(),
                texture,
                target: Target::Sequence(filmcraft_project::ItemId(1)),
                revision: 1,
                size: (320, 180),
                focused: true,
                access: false,
            };
            let mark = ctx.pass_mark();
            let image = |id| Shape::image(id, ui.max_rect(), Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)), egui::Color32::WHITE);
            ui.painter().add(image(TextureId::User(4)));
            assert!(Saved::capture(&ctx, Instant::now(), mark, key()).is_none());
            let mark = ctx.pass_mark();
            ui.painter().add(Shape::Vec(vec![image(texture)]));
            dock.saved = Saved::capture(&ctx, Instant::now(), mark, key());
        });
        // This headless check has no renderer to consume the font atlas.
        output.textures_delta.clear();
        assert!(dock.saved.is_some());
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::PointerMoved(egui::pos2(12., 17.)));
        dock.input(&input);
        assert!(dock.saved.is_none());
    }
}
