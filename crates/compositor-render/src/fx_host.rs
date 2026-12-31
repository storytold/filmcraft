use std::sync::OnceLock;

use super::frames::frame_blend_mode;
use super::pipeline::Placement;
use super::{Arc, Buf, EffectHost, EvalCtx, FrameBlend, GroupKind, ItemKind, Layer, LayerPixels, LayerSource, Params, Renderer, Tick, three_d};
use effectcraft_geom::{Mat3, Vec2, vec2};

/// Layer parameters and audio for effects (see [`effectcraft_effects::EffectHost`]). What it
/// hands out is in effect space (see [`effect_bounds`]): the other layer's for its pixels, the
/// running layer's for its own frames and the comp scene. Set Channels aligns continuously
/// rasterized text or shape pixels with the receiving layer through composition space, at the
/// scale of the receiving layer's buffer and, in perspective, over the part of it the effect
/// reads. With Stretch Layers to Fit, it gets them placed on a comp-sized canvas instead, which
/// it scales into the receiving layer.
pub(crate) struct FxHost<'r, 'a, 'c> {
    pub(crate) r: &'r Renderer<'a>,
    pub(crate) ctx: &'c EvalCtx<'a>,
    pub(crate) layer: &'c Layer,
    /// Where the stack's effect space starts in layer coordinates (zero on adjustment layers,
    /// whose effects run on the comp below).
    pub(crate) origin: [f64; 2],
    /// Index of the effect being rendered (bounds `self_at` to effects before it).
    pub(crate) index: usize,
    pub(crate) original: Option<&'c Buf>,
    /// All effects in this layer stack read the same channels at the same source time.
    pub(crate) aux: &'c OnceLock<Option<Arc<effectcraft_raster::AuxChannels>>>,
}

impl FxHost<'_, '_, '_> {
    /// Another layer's pixels in source, effect or composition space. `within` is the rectangle
    /// of the running layer's effect space the effect reads them in, when it says (see
    /// [`EffectHost::layer_within`]).
    fn pixels(&self, renderer: &Renderer, ctx: &EvalCtx, other: &Layer, mut buf: Buf, layer_space: bool, within: Option<kurbo::Rect>) -> LayerPixels {
        let (size, origin) = if layer_space { ctx.source_effect_bounds(other) } else { ctx.effect_bounds(other) };
        if other.id != self.layer.id
            && self.layer.effects().and_then(|effects| effects.groups().nth(self.index)).is_some_and(|fx| channels_in_comp_space(&fx.kind, other))
        {
            let source_to_comp = if !layer_space && ctx.effects_in_comp(other) {
                Mat3::IDENTITY
            } else if layer_space {
                ctx.layer_to_comp(other).0
            } else {
                ctx.layer_to_comp(other).0 * Mat3::translate(vec2(origin[0], origin[1]))
            };
            // An adjustment layer's stack buffer is the comp below at origin 0: comp coordinates,
            // with no offset. It still reports its own effect size, so `fit_layer` (which
            // compares it with the layer size) adds no shift or scale, stretched or not.
            let own = ctx.effect_bounds(self.layer).0;
            // Stretched into any other receiver, the source is a comp-sized canvas (the source
            // placed in the comp) that `fit_layer` scales into the receiver's effect domain, as
            // it does any comp-sized layer. Unstretched, it lands where the receiver covers it.
            let stretched = !self.layer.switches.adjustment && self.stretches_layers();
            let size = if stretched { [f64::from(ctx.comp.width), f64::from(ctx.comp.height)] } else { own };
            // Canvas units per receiver unit when stretched (`fit_layer` leaves an empty receiver as is).
            let fit = stretched.then(|| if own[0] > 0.0 && own[1] > 0.0 { [size[0] / own[0], size[1] / own[1]] } else { [1.0; 2] });
            let effect_to_comp = if self.layer.switches.adjustment || stretched { Mat3::IDENTITY } else { ctx.effect_to_comp(self.layer) };
            let source_to_effect = effect_to_comp.inverse().map(|comp_to_effect| comp_to_effect * source_to_comp);
            // Finer where a stretch enlarges the canvas into the receiver.
            let enlarged = fit.map_or(1.0, |[sx, sy]| 1.0 / sx.min(sy).min(1.0));
            // A placement that only shifts the source needs no resample: its offset moves.
            // (Equal matrices are one too, even when they can't be inverted.) An enlarging
            // stretch still resamples, so the source is as fine as the receiver reads it.
            let shift = if effect_to_comp == source_to_comp { Some(vec2(0.0, 0.0)) } else { source_to_effect.and_then(translation) };
            if let Some(shift) = shift.filter(|_| enlarged == 1.0) {
                buf.offset = [buf.offset[0] - shift.x * buf.scale, buf.offset[1] - shift.y * buf.scale];
                return LayerPixels { buf, size };
            }
            let perspective = (!source_to_comp.is_affine() || source_to_effect.is_some_and(|m| !m.is_affine())).then(|| {
                // What the effect reads: its buffer, which on text and shape layers (and after
                // effects that grow it) reaches past the effect domain. A reader that doesn't
                // say gets the domain (the comp below, for an adjustment layer) with a margin.
                // Stretched, it reads its rectangle of the canvas scaled as `fit_layer` scales it.
                let keep = match within {
                    Some(r) => fit.map_or(r, |[sx, sy]| kurbo::Rect::new(r.x0 * sx, r.y0 * sy, r.x1 * sx, r.y1 * sy)),
                    None => {
                        let [w, h] = if self.layer.switches.adjustment { [f64::from(ctx.comp.width), f64::from(ctx.comp.height)] } else { size };
                        kurbo::Rect::new(0.0, 0.0, w, h).inflate(w / 8.0, h / 8.0)
                    }
                };
                (source_to_comp.0[2], keep)
            });
            // As fine as the buffer that reads it (`self.r`: the nested renderer drops the
            // scale of a collapsed parent precomp).
            let to = Placement { scale: self.r.effect_buffer_scale(self.ctx, self.layer) * enlarged, cover: None, perspective };
            let placed = renderer.warp_effect_source(other, &buf, source_to_effect.as_slice(), &to);
            return LayerPixels { buf: placed, size };
        }
        if layer_space {
            buf.rebase(origin);
        }
        LayerPixels { buf, size }
    }

    /// [`EffectHost::layer`], for a reader of `within` (see [`FxHost::pixels`]).
    fn current(&self, id: u64, masks_and_effects: bool, within: Option<kurbo::Rect>) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if (other.id == self.layer.id && masks_and_effects) || self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let sub = self.r.nested();
        // A 3D model or primitive layer has no 2D source of its own: an effect referencing one
        // reads it as After Effects does — the layer rendered on its own through the comp's
        // camera (Create 3D Layer Instance's effect), in the layer's effect space (the
        // comp, centred on the layer's anchor).
        if other.source.is_model() {
            let buf = sub.solo_3d(self.ctx, other);
            return Some(self.pixels(&sub, self.ctx, other, buf, false, within));
        }
        // The cached layer buffer is shared; effects get their own copy.
        let buf = if masks_and_effects { (*sub.content_buf(self.ctx, other)?).clone() } else { sub.source(self.ctx, other)? };
        Some(self.pixels(&sub, self.ctx, other, buf, !masks_and_effects || !self.ctx.effects_in_comp(other), within))
    }

    /// [`EffectHost::layer_masks`], for a reader of `within`.
    fn current_masks(&self, id: u64, within: Option<kurbo::Rect>) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let sub = self.r.nested();
        if other.source.is_model() {
            return Some(self.pixels(&sub, self.ctx, other, sub.solo_3d(self.ctx, other), false, within));
        }
        let buf = (*sub.layer_input(self.ctx, other, 0)?).clone();
        Some(self.pixels(&sub, self.ctx, other, buf, false, within))
    }

    /// Whether the running effect's Stretch Layers to Fit (Set Channels, see
    /// [`channels_in_comp_space`]) is on, as the effect reads it now.
    fn stretches_layers(&self) -> bool {
        effect_param(self.layer, self.index, "stretchLayersToFit").is_some_and(|p| self.ctx.value(self.layer, p).as_bool())
    }
}

/// The shift `m` makes when it only translates (a homography is the same at any positive factor).
fn translation(m: Mat3) -> Option<Vec2> {
    let w = m.0[2][2];
    if w.is_nan() || w <= 0.0 {
        return None;
    }
    let near = |i: usize, j: usize, to: f64, within: f64| (m.0[i][j] / w - to).abs() < within;
    let only_shifts =
        near(0, 0, 1.0, 1e-9) && near(1, 1, 1.0, 1e-9) && near(0, 1, 0.0, 1e-9) && near(1, 0, 0.0, 1e-9) && near(2, 0, 0.0, 1e-12) && near(2, 1, 0.0, 1e-12);
    only_shifts.then(|| vec2(m.0[0][2] / w, m.0[1][2] / w))
}

pub(crate) fn channels_in_comp_space(effect: &GroupKind, source: &Layer) -> bool {
    matches!(effect, GroupKind::Effect { effect } if effect == "ec.channel.setchannels") && matches!(source.source, LayerSource::Shape | LayerSource::Text)
}

/// The comp's camera and first light relative to `layer`, in its layer pixels (see
/// [`EffectHost::comp_scene`]): the comp camera's view of the layer (as if 3D at its transform),
/// brought back into the layer's own pixel grid through the inverse of how the layer itself
/// composites.
pub(crate) fn comp_scene(ctx: &EvalCtx, layer: &Layer) -> Option<effectcraft_effects::CompScene> {
    let world = if ctx.effects_in_comp(layer) { effectcraft_geom::Mat4::IDENTITY } else { ctx.world_matrix(layer) };
    let (cam, _, _) = ctx.camera();
    let p = (cam * world).0;
    let back = if ctx.effects_in_comp(layer) { effectcraft_geom::Mat3::IDENTITY } else { ctx.layer_to_comp(layer).0.inverse()? }.0;
    let rows = [p[0], p[1], p[3]];
    let camera: [[f64; 4]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| back[i][k] * rows[k][j]).sum()));
    let inv = world.inverse();
    let light = three_d::light::lights_at(ctx).first().and_then(|l| {
        let inv = inv.as_ref()?;
        let pos = inv.apply(l.pos);
        let dir = inv.apply_vec(l.dir);
        let len = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt().max(1e-12);
        let kind = match l.kind {
            effectcraft_project::LightKind::Parallel => 0,
            effectcraft_project::LightKind::Ambient => 2,
            _ => 1,
        };
        Some(effectcraft_effects::CompLight { pos: [pos.x, pos.y, pos.z], dir: [dir.x / len, dir.y / len, dir.z / len], color: l.color, kind })
    });
    let camera_layer = ctx.comp.active_camera(ctx.time).is_some();
    Some(effectcraft_effects::CompScene { camera: Some(camera), camera_layer, light })
}

/// Nesting limit for effects that render layers (other layers, other times).
pub(crate) const MAX_FX_DEPTH: usize = 8;

impl EffectHost for FxHost<'_, '_, '_> {
    fn note_object_matte_mismatch(&self) {
        self.r.note_object_matte_mismatch();
    }

    fn original(&self) -> Option<&Buf> {
        self.original
    }

    fn particles(&self) -> Option<&dyn effectcraft_effects::psim::ParticleSim> {
        self.r.active_accel().and_then(|a| a.particles())
    }
    fn layer(&self, id: u64, masks_and_effects: bool) -> Option<LayerPixels> {
        self.current(id, masks_and_effects, None)
    }

    fn layer_masks(&self, id: u64) -> Option<LayerPixels> {
        self.current_masks(id, None)
    }

    fn layer_within(&self, id: u64, mode: u32, within: [f64; 4]) -> Option<LayerPixels> {
        let [x0, y0, x1, y1] = within;
        let within = Some(kurbo::Rect::new(x0, y0, x1, y1));
        match mode {
            0 => self.current(id, false, within),
            1 => self.current_masks(id, within),
            _ => self.current(id, true, within),
        }
    }

    /// The audio of footage layer `id` from `start`, or `None` when the layer is not footage.
    fn audio(&self, id: u64, start: f64, frames: usize, rate: u32) -> Option<Vec<f32>> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        let LayerSource::Footage { item } = &other.source else { return None };
        let item = self.ctx.media_item(other, *item);
        let ItemKind::Footage(f) = &self.r.project.item(item)?.kind else { return None };
        if !f.has_audio {
            return None;
        }
        let st = other.layer_time(Tick::from_seconds_f64(start));
        self.r.read(|| self.r.footage.audio(item, f, st, frames, rate))
    }

    fn self_at(&self, layer_time: f64, effects: usize) -> Option<Buf> {
        if self.r.depth > MAX_FX_DEPTH || self.layer.switches.adjustment {
            return None;
        }
        let n = effects.min(self.index);
        let t = self.layer.comp_time(Tick::from_seconds_f64(layer_time));
        let sub = self.r.nested();
        sub.layer_input(&self.ctx.at(t), self.layer, n).map(|b| (*b).clone())
    }

    fn aux(&self) -> Option<Arc<effectcraft_raster::AuxChannels>> {
        self.aux.get_or_init(|| self.r.layer_aux(self.ctx, self.layer)).clone()
    }

    fn params_at(&self, layer_time: f64) -> Option<Params> {
        let g = self.layer.effects()?.groups().nth(self.index)?;
        let ctx = self.ctx.at(self.layer.comp_time(Tick::from_seconds_f64(layer_time)));
        Some(effectcraft_effects::flatten_params(g, &mut |pr| ctx.value(self.layer, pr)))
    }

    fn param_key_times(&self, id: &str) -> Vec<f64> {
        let Some(p) = effect_param(self.layer, self.index, id) else { return Vec::new() };
        let keys = self
            .ctx
            .property_overrides
            .iter()
            .rev()
            .find(|o| o.layer == self.layer.id && o.prop == p.uid)
            .filter(|o| !o.font)
            .map_or(p.keys.as_slice(), |o| o.keys.as_slice());
        let mut times: Vec<_> = keys.iter().map(|key| key.time.seconds()).collect();
        times.sort_unstable_by(f64::total_cmp);
        times
    }

    fn param_at(&self, effect_index: usize, id: &str, layer_time: f64) -> Option<effectcraft_keyframe::Value> {
        // Only the one property: a simulation samples it at every step. Its keyframes are read
        // at the requested layer time exactly (mapping it to comp time and back rounds under a
        // fractional stretch, so a Hold key there could read its previous value).
        let p = effect_param(self.layer, effect_index, id)?;
        let lt = Tick::from_seconds_f64(layer_time);
        Some(self.ctx.at(self.layer.comp_time(lt)).value_at_layer_time(self.layer, p, lt))
    }

    fn param_is_static(&self, effect_index: usize, id: &str) -> bool {
        let Some(p) = effect_param(self.layer, effect_index, id) else { return false };
        let Some(o) = self.ctx.property_overrides.iter().rev().find(|o| o.layer == self.layer.id && o.prop == p.uid) else {
            return p.keys.is_empty() && !p.has_expression();
        };
        // A whole-value override replaces the target property's keys. A Font override leaves them
        // in place, so those keys still make the value vary over time.
        o.keys.is_empty() && !p.has_expression() && (!o.font || p.keys.is_empty())
    }

    fn comp_scene(&self) -> Option<effectcraft_effects::CompScene> {
        Some(comp_scene(self.ctx, self.layer)?.rebased(self.origin))
    }

    fn layer_at(&self, id: u64, comp_time: f64, masks_and_effects: bool) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if (other.id == self.layer.id && masks_and_effects) || !comp_time.is_finite() || self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let ctx = self.ctx.at(Tick::from_seconds_f64(comp_time));
        let sub = self.r.nested();
        if other.source.is_model() {
            return Some(self.pixels(&sub, &ctx, other, sub.solo_3d(&ctx, other), false, None));
        }
        Some(if masks_and_effects {
            self.pixels(&sub, &ctx, other, (*sub.content_buf(&ctx, other)?).clone(), !ctx.effects_in_comp(other), None)
        } else if other.id == self.layer.id {
            self.pixels(&sub, &ctx, other, sub.source(&ctx, other)?, true, None)
        } else {
            // Preserve other-layer reads: time effects historically see source + masks.
            self.pixels(&sub, &ctx, other, (*sub.layer_input(&ctx, other, 0)?).clone(), false, None)
        })
    }

    fn layer_source_at(&self, id: u64, comp_time: f64) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if !comp_time.is_finite() || self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let ctx = self.ctx.at(Tick::from_seconds_f64(comp_time));
        let sub = self.r.nested();
        if other.source.is_model() {
            return Some(self.pixels(&sub, &ctx, other, sub.solo_3d(&ctx, other), false, None));
        }
        Some(self.pixels(&sub, &ctx, other, sub.source(&ctx, other)?, true, None))
    }

    fn comp_time_at_layer(&self, layer_time: f64) -> Option<f64> {
        layer_time.is_finite().then(|| self.layer.comp_time(Tick::from_seconds_f64(layer_time)).seconds())
    }

    fn layer_time_at_comp(&self, comp_time: f64) -> Option<f64> {
        comp_time.is_finite().then(|| self.layer.layer_time(Tick::from_seconds_f64(comp_time)).seconds())
    }

    fn layer_masks_at(&self, id: u64, comp_time: f64) -> Option<LayerPixels> {
        let other = self.ctx.layer(effectcraft_project::LayerId(id))?;
        if !comp_time.is_finite() || self.r.depth > MAX_FX_DEPTH {
            return None;
        }
        let ctx = self.ctx.at(Tick::from_seconds_f64(comp_time));
        let sub = self.r.nested();
        if other.source.is_model() {
            return Some(self.pixels(&sub, &ctx, other, sub.solo_3d(&ctx, other), false, None));
        }
        // Source and masks without effects, as `layer_masks`: a self-reference can't recurse.
        Some(self.pixels(&sub, &ctx, other, (*sub.layer_input(&ctx, other, 0)?).clone(), false, None))
    }
}

/// Parameter `id` (a flattened id: match ids joined by `/`) of effect `effect_index` in
/// `layer`'s stack.
fn effect_param<'a>(layer: &'a Layer, effect_index: usize, id: &str) -> Option<&'a effectcraft_project::Property> {
    let mut g = layer.effects()?.groups().nth(effect_index)?;
    let mut path = id.split('/').peekable();
    while let Some(m) = path.next() {
        if path.peek().is_none() {
            return g.children.iter().find_map(|c| match c {
                effectcraft_project::Node::Prop(p) if p.match_id == m => Some(p),
                _ => None,
            });
        }
        g = g.children.iter().find_map(|c| match c {
            effectcraft_project::Node::Group(sg) if sg.match_id == m => Some(sg),
            _ => None,
        })?;
    }
    None
}

/// Whether an instance's keys are in the nested comp's time, so they can go into the comp as they
/// are: not with Time Remap, Responsive Design - Time (a stretched precomp with protected
/// regions), a nested comp that preserves its frame rate (its time is floored to its own frames)
/// or a layer with Frame Blending (it renders the nested comp at two other times and mixes them,
/// so keys would pull the next frame's value in early).
fn keys_in_nested_time(ctx: &EvalCtx, layer: &Layer) -> bool {
    if layer.props.get("timeRemap").is_some() || frame_blend_mode(ctx, layer) != FrameBlend::Off {
        return false;
    }
    let LayerSource::Comp { item } = layer.source else { return true };
    let Some(nc) = ctx.project.comp(item) else { return true };
    let responsive = (layer.stretch - 100.0).abs() > 1e-9 && !super::eval::protected_regions(nc).is_empty();
    !responsive && !nc.preserve_frame_rate
}

/// The Essential Properties overrides of a precomp layer, evaluated at the context time.
pub fn essential_overrides(ctx: &EvalCtx, layer: &Layer) -> Vec<effectcraft_project::essential::Override> {
    use effectcraft_project::essential;
    let over = essential::overridden(layer);
    let Some(g) = essential::group(layer).filter(|_| !over.is_empty()) else { return vec![] };
    let same_time = keys_in_nested_time(ctx, layer);
    let mut out = vec![];
    g.walk("", &mut |_, p| {
        if over.contains(&p.uid)
            && let Some(control) = essential::control_of(&p.match_id)
        {
            // An expression on the instance property replaces its keys. A whole-value override
            // from a collapsed parent replaces the instance's own keys with the parent's; a Font
            // override leaves them in place, so the font merges into their history.
            let parent = ctx.property_overrides.iter().rev().find(|o| o.layer == layer.id && o.prop == p.uid);
            let keys = if !same_time || p.has_expression() {
                vec![]
            } else if let Some(parent) = parent {
                if parent.font {
                    let mut keys = p.keys.clone();
                    for key in &mut keys {
                        effectcraft_project::essential::merge_font(&mut key.value, &parent.value);
                    }
                    keys
                } else {
                    parent.keys.clone()
                }
            } else {
                p.keys.clone()
            };
            out.push(essential::Override { control, value: ctx.value(layer, p), keys });
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Comp, NoFootage, RenderOpts, Renderer};
    use effectcraft_color::Label;
    use effectcraft_project::build::{self, Ids};
    use effectcraft_project::essential::{self, EgControl, EgKind, EgLink, EssentialGraphics};
    use effectcraft_project::{GroupKind, Keyframe, Project, Value};
    use effectcraft_time::FrameRate;

    #[test]
    fn helper_key_times_are_ascending_on_a_reversed_link_target() {
        let second = Tick::from_seconds_f64(1.0);
        let mut project = Project::default();
        let mut comp = Comp::new(16, 16, FrameRate::FPS_30, second + second);
        let mut source = build::layer(&mut project, &comp, "Source", LayerSource::Null, (16, 16), None);
        let mut reversed = build::layer(&mut project, &comp, "Reversed", LayerSource::Null, (16, 16), None);
        reversed.start_time = second;
        reversed.stretch = -100.0;
        let opacity = source.props.prop_mut("transform/opacity").unwrap();
        opacity.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(10.0)), Keyframe::new(Tick::from_seconds_f64(0.75), Value::Scalar(20.0))];

        let mut ids = Ids(&mut project.next_id);
        let amount = ids.prop("amount", "Amount", Value::Scalar(0.0));
        let target = EgLink { layer: reversed.id, prop: amount.uid };
        let mut effect = ids.group("helper", "Helper").with(amount);
        effect.kind = GroupKind::Effect { effect: "org.test.helper".into() };
        reversed.props.sub_mut("effects").unwrap().children.push(effect.into());
        comp.essential = Some(EssentialGraphics {
            name: "Template".into(),
            controls: vec![EgControl {
                id: 1,
                name: "Amount".into(),
                kind: EgKind::Property { layer: source.id, prop: opacity.uid, links: vec![target] },
                as_type: None,
            }],
        });
        comp.layers.extend([source, reversed]);
        let cid = project.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        essential::sync_project(&project.clone(), &mut project);

        let comp = project.comp(cid).unwrap();
        let layer = comp.layer(target.layer).unwrap();
        let ctx = EvalCtx::new(&project, cid, comp, Tick::ZERO);
        let renderer = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let host = FxHost { r: &renderer, ctx: &ctx, layer, origin: [0.0; 2], index: 0, original: None, aux: &Default::default() };
        assert_eq!(host.param_key_times("amount"), [0.25, 1.0]);
        assert!(host.param_key_times("missing").is_empty());
    }
}
