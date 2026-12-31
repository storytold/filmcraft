use super::common::{bd, fd, h};
use super::engine::{Floor, Look, MERCURY, PS2, PState, PW_EFFECT_CAMERA, Particle, Phys, SPS, norm3, pw_state, steps_at, type_sprite};
use super::light::SimLight;
use super::look::{Spin, custom_color_at, custom_stops};
use super::sprites::{Acc, Post, Sprite, SpritePlan, aa, raster, splat, sprite_bbox};
use super::{Buf, EffectCtx, Image, IntoParallelRefIterator, IntoParallelRefMutIterator, ParallelIterator, SimCache, Value, unpremul};

/// Physics ▸ Floor ▸ Particle Visibility: which particles are drawn.
pub(crate) const FLOOR_VISIBILITY: [&str; 3] = ["All", "Above Floor", "Below Floor"];
/// Physics ▸ Floor ▸ Floor Action: what a particle reaching the floor does.
pub(crate) const FLOOR_ACTIONS: [&str; 3] = ["None", "Bounce", "Stick"];
/// Extras ▸ Depth Cue ▸ Type: distant particles fade out, or into the fog colour.
pub(crate) const DEPTH_CUES: [&str; 3] = ["None", "Fade", "Fog"];
/// Liquid Particles' Influence Map: how a blob's influence changes over its life.
pub(crate) const INFLUENCE_MAPS: [&str; 4] = ["Constant Blobs", "Blob In", "Blob Out", "Blob In & Out"];
/// Particle Emitter 3D's Rotation Speed default (degrees per second): the 2 radians per second
/// the particles always spun at.
pub(crate) const PW_ROTATION_SPEED: f64 = 360.0 / std::f64::consts::PI;

// CC Particle World

pub(super) static PW_CACHE: SimCache<PState> = SimCache::new(6);

/// Particles per second per unit of CC Particle World's Birth Rate.
pub(super) const PW_RATE: f64 = 120.0;

const PW_SPEED: &str = "particle/rotation/speed";
const PW_VARIATION: &str = "particle/rotation/speedVariation";

fn spin_radians(degrees: f64) -> f64 {
    degrees.clamp(-3600.0, 3600.0).to_radians()
}

/// Cumulative rotation over the last N simulation steps. Sample the live particles'
/// shared interval once, so changing a keyframed speed doesn't reset existing angles.
fn spin_history(ctx: &EffectCtx, particles: &[Particle], end: u64, speed: f64, variation: f64) -> Option<Vec<[f64; 2]>> {
    let host = ctx.env.host?;
    let index = ctx.env.effect_index;
    let speed_static = host.param_is_static(index, PW_SPEED);
    let variation_static = host.param_is_static(index, PW_VARIATION);
    if speed_static && variation_static {
        return None;
    }
    let first = u64::from(particles.iter().map(|q| q.birth_step).min()?);
    let count = end - first;
    let sample = |id, time| host.param_at(index, id, time).map(|v| v.as_f64()).filter(|v| v.is_finite());
    let mut total = [0.0; 2];
    let mut varies = false;
    let mut angles = Vec::with_capacity(count as usize + 1);
    angles.push(total);
    for step in (first..end).rev() {
        let t = step as f64 / SPS;
        let rate = if speed_static { speed } else { sample(PW_SPEED, t).map_or(speed, spin_radians) };
        let spread = if variation_static { variation } else { sample(PW_VARIATION, t).map_or(variation, |v| v.clamp(0.0, 100.0) / 100.0) };
        varies |= rate != speed || spread != variation;
        total[0] += rate / SPS;
        total[1] += rate * spread / SPS;
        angles.push(total);
    }
    // With no varying samples, preserve the original age-based angle and its rounding.
    varies.then_some(angles)
}

/// CC Particle World's physics.
pub(super) fn pw_phys(ctx: &EffectCtx) -> Phys {
    let pr = ctx.params;
    Phys {
        rate: pr.f("birthRate").max(0.0) * PW_RATE,
        life: pr.f("longevity").max(0.0) as f32,
        radius: [pr.f("producer/radiusX").max(0.0) as f32, pr.f("producer/radiusY").max(0.0) as f32, pr.f("producer/radiusZ").max(0.0) as f32],
        anim: pr.e("physics/animation"),
        speed: pr.f("physics/velocity") as f32 * 0.5,
        gravity: {
            let g = pr.f("physics/gravity") as f32;
            let gv =
                [pr.f("physics/gravityVector/gravityX") as f32, pr.f("physics/gravityVector/gravityY") as f32, pr.f("physics/gravityVector/gravityZ") as f32];
            [gv[0] * g, gv[1] * g, gv[2] * g]
        },
        resistance: pr.f("physics/resistance").max(0.0) as f32,
        axis: [pr.f("physics/directionAxis/axisX") as f32, pr.f("physics/directionAxis/axisY") as f32, pr.f("physics/directionAxis/axisZ") as f32],
        extra: pr.f("physics/extra") as f32,
        extra_angle: pr.f("physics/extraAngle") as f32,
        seed: (pr.f("extras/randomSeed") as u32).wrapping_mul(0x9e3779b9) ^ ctx.seed,
        max: 40_000,
        flat: false,
        floor: pw_floor(pr).filter(|_| pr.e("physics/floor/floorAction") != 0).map(|(f, _)| f),
        hold: bd(pr, "extras/holdParticleRelease", false),
    }
}

/// Particle Emitter 3D's floor (when Render Animation is on) and its Particle Visibility.
fn pw_floor(pr: &crate::Params) -> Option<(Floor, u32)> {
    if !bd(pr, "physics/floor/renderAnimation", true) {
        return None;
    }
    let pc = |id: &str, d: f64, hi: f64| (fd(pr, &format!("physics/floor/{id}"), d) / 100.0).clamp(0.0, hi) as f32;
    let floor = Floor {
        y: fd(pr, "physics/floor/floorPosition", 0.5).clamp(-1.0e6, 1.0e6) as f32,
        stick: pr.e("physics/floor/floorAction") == 2,
        bounce: pc("bounciness", 50.0, 2.0),
        random: pc("randomBounciness", 0.0, 1.0),
        spread: pc("bounceSpread", 0.0, 1.0),
    };
    Some((floor, pr.e("physics/floor/particleVisibility")))
}

/// CC Particle World's Particle Type ▸ Textured Square.
const PW_TEXTURED_SQUARE: u32 = 8;
/// CC Particle World's Particle ▸ Texture ▸ Texture Layer.
pub(super) const PW_TEXTURE_LAYER: &str = "particle/texture/textureLayer";

/// Whether CC Particle World draws its Texture Layer on the particles (Textured Square with a
/// layer chosen). Only the CPU does: `catalog::gpu_supported` keeps this case off the GPU.
pub(crate) fn particle_world_textured(ctx: &EffectCtx) -> bool {
    ctx.params.e("particle/particleType") == PW_TEXTURED_SQUARE && ctx.params.get(PW_TEXTURE_LAYER).and_then(Value::as_layer).is_some()
}

pub(super) fn particle_world(ctx: &EffectCtx, b: Buf) -> Buf {
    // The texture at the current comp time, shared by every shutter sample. A layer the host
    // can't give (the effect's own layer with its effects, a reference cycle) leaves the
    // squares in the particle colour. Authored buffers (text, shapes) span only their content:
    // covering the whole layer keeps the clamped sampling from stretching their edge pixels.
    let tex = particle_world_textured(ctx).then(|| ctx.layer_param(PW_TEXTURE_LAYER, true)).flatten().map(|mut t| {
        t.buf.cover(t.size);
        t
    });
    let scatter = (fd(ctx.params, "particle/texture/scatter", 0.0) / 100.0).clamp(0.0, 1.0) as f32;
    // Only a drawn texture needs the particles' birth frames.
    let at_birth = tex.is_some() && ctx.params.e("particle/texture/textureTime") == 1;
    let (w, h) = (b.img.width, b.img.height);
    let draw = |at: &EffectCtx, plan: &PwPlan| match &tex {
        Some(t) => {
            let frames = if at_birth { birth_textures(at, &plan.extra, BIRTH_TEXTURE_BYTES) } else { Vec::new() };
            splat_textured(w, h, &plan.plan.sprites, &plan.extra, plan.plan.acc, &TexSet { current: t, frames, scatter })
        }
        None => splat(w, h, &plan.plan.sprites, plan.plan.acc),
    };
    // #1195: with the comp's motion-blur shutter open, particles draw as motion trails: the
    // sprite fields of samples across the shutter are averaged, as Transform averages its
    // matrix samples. (The GPU compositor runs this case on the CPU: catalog::gpu_supported.)
    if let Some((angle, phase, n)) = ctx.env.shutter.filter(|(a, _, _)| *a > 0.0) {
        let n = (n.clamp(2, 64) as usize).max(2);
        let frame = 1.0 / ctx.fps().max(0.001);
        let mut acc = Image::new(w, h);
        let mut post: Option<Post> = None;
        for k in 0..n {
            let (t, sample_comp_time) = shutter_sample(ctx, (phase + angle * k as f64 / (n - 1) as f64) / 360.0 * frame);
            let env = crate::EffectEnv { comp_time: sample_comp_time, ..ctx.env };
            let sub = EffectCtx { params: ctx.params, time: t, layer_size: ctx.layer_size, seed: ctx.seed, adjustment: ctx.adjustment, env };
            if let Some(plan) = particle_world_build(&sub, &b, at_birth) {
                let fx = draw(&sub, &plan);
                acc.data.iter_mut().zip(&fx.data).for_each(|(a, o)| (0..4).for_each(|c| a[c] += o[c]));
                post.get_or_insert(plan.plan.post);
            }
        }
        acc.data.iter_mut().for_each(|p| p.iter_mut().for_each(|v| *v /= n as f32));
        return match post {
            Some(p) => p.apply(b, acc),
            None => b,
        };
    }
    match particle_world_build(ctx, &b, at_birth) {
        Some(plan) => {
            let fx = draw(ctx, &plan);
            plan.plan.finish_with(b, fx)
        }
        None => b,
    }
}

/// The emitter's layer time and the comp time of a shutter sample `offset` seconds of comp time
/// from the current frame. The shutter spans composition time: the sample is placed there first,
/// then the emitter's own time found at it (a stretched emitter's layer time runs at another
/// rate).
fn shutter_sample(ctx: &EffectCtx, offset: f64) -> (f64, f64) {
    let comp_time = ctx.env.comp_time + offset;
    let layer_time = ctx.env.host.and_then(|host| host.layer_time_at_comp(comp_time)).unwrap_or(ctx.time + offset);
    (layer_time, comp_time)
}

/// What a textured square shows: the Texture Layer now (`current`) or, with Texture Time ▸
/// Birth, at the frame each particle was born (`frames`, by comp frame number), a random part
/// of it with Scatter.
struct TexSet<'a> {
    current: &'a crate::LayerPixels,
    frames: Vec<(i64, crate::LayerPixels)>,
    /// The share of the texture a square does not show (0 = all of it).
    scatter: f32,
}

/// The comp frame (at the comp's frame rate) a particle `age` seconds old was born at.
fn birth_frame(ctx: &EffectCtx, age: f32) -> i64 {
    let fps = ctx.fps();
    // The simulation advances in whole steps: time past the last one has not aged anything.
    let unsimulated = (ctx.time - steps_at(ctx.time) as f64 / SPS).max(0.0);
    let birth_layer_time = ctx.time - unsimulated - age as f64;
    let birth_comp_time = ctx.env.host.and_then(|host| host.comp_time_at_layer(birth_layer_time)).unwrap_or(ctx.env.comp_time + birth_layer_time - ctx.time);
    let t = birth_comp_time * fps;
    if t.is_finite() { t.round().clamp(-1.0e12, 1.0e12) as i64 } else { 0 }
}

/// The most distinct birth frames Texture Time ▸ Birth fetches.
const BIRTH_TEXTURE_FRAMES: usize = 120;

/// The Texture Layer at the birth frames of the particles in `extra` (at most
/// [`BIRTH_TEXTURE_FRAMES`] distinct frames, newest first, within `budget` bytes; older ones show
/// the nearest fetched frame).
fn birth_textures(ctx: &EffectCtx, extra: &[PwExtra], budget: usize) -> Vec<(i64, crate::LayerPixels)> {
    let (Some(host), Some(id)) = (ctx.env.host, ctx.params.get(PW_TEXTURE_LAYER).and_then(Value::as_layer)) else { return Vec::new() };
    let source = ctx.params.get(&crate::layer_source_id(PW_TEXTURE_LAYER)).map(Value::as_enum).unwrap_or(2);
    // The youngest particles are the most recent simulation births. Composition frame order can
    // run the other way on a negatively stretched emitter, so rank by age before mapping frames.
    let mut by_age: Vec<(f32, i64)> = extra.iter().map(|e| (e.age, e.birth_frame)).collect();
    by_age.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut seen = std::collections::HashSet::new();
    let frames: Vec<i64> = by_age.into_iter().map(|(_, frame)| frame).filter(|frame| seen.insert(*frame)).take(BIRTH_TEXTURE_FRAMES).collect();
    let fps = ctx.fps();
    // The fetched frames stay in memory while the squares draw: past the budget the older
    // births show the nearest frame already fetched (and the current texture if none fit).
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for f in frames {
        let time = f as f64 / fps;
        let texture = match source {
            0 => host.layer_source_at(id, time),
            1 => host.layer_masks_at(id, time),
            _ => host.layer_at(id, time, true),
        };
        let Some(mut t) = texture else { continue };
        t.buf.cover(t.size);
        let size = std::mem::size_of_val(t.buf.img.data.as_slice());
        if bytes.saturating_add(size) > budget {
            break;
        }
        bytes = bytes.saturating_add(size);
        out.push((f, t));
    }
    out
}

/// The memory Texture Time ▸ Birth may hold in fetched texture frames.
const BIRTH_TEXTURE_BYTES: usize = 512 << 20;

/// Draw square sprites into a new transparent image of `w`×`h`, each showing the texture (`tex`)
/// stretched over the square (turned with it) at the sprite's opacity.
fn splat_textured(w: u32, hgt: u32, sprites: &[Sprite], extra: &[PwExtra], acc: Acc, tex: &TexSet) -> Image {
    let mut img = Image::new(w, hgt);
    let items: Vec<(Sprite, &crate::LayerPixels, [f64; 4], PwExtra)> = sprites
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let e = extra.get(i).copied().unwrap_or_default();
            let t = if tex.frames.is_empty() {
                tex.current
            } else {
                let f = birth_frame_of(&tex.frames, e.birth_frame);
                f.unwrap_or(tex.current)
            };
            // Scatter: a random window of the texture, (1 - 0.9 scatter) of its size.
            let span = (1.0 - 0.9 * tex.scatter) as f64;
            let (u0, v0) = ((1.0 - span) * e.rnd[0] as f64, (1.0 - span) * e.rnd[1] as f64);
            (*s, t, [u0 * t.size[0], v0 * t.size[1], span * t.size[0], span * t.size[1]], e)
        })
        .collect();
    let shade = |it: &(Sprite, &crate::LayerPixels, [f64; 4], PwExtra), x: f32, y: f32| {
        let (s, tex, win, ex) = (&it.0, it.1, it.2, &it.3);
        // As [`sprite_shade`]'s Square, sub-pixel sprites included.
        let (r, fade) = if s.r < 0.5 { (0.5, s.r / 0.5) } else { (s.r, 1.0) };
        let (sn, cs) = s.rot.sin_cos();
        let (dx, dy) = (x - s.x, y - s.y);
        let (ux, uy) = (dx * cs + dy * sn, -dx * sn + dy * cs);
        let e = r * 0.75;
        let a = aa(e - ux.abs()) * aa(e - uy.abs()) * s.c[3] * fade;
        if a <= 1e-6 {
            return None;
        }
        let (u, v) = (((ux / e + 1.0) * 0.5).clamp(0.0, 1.0) as f64, ((uy / e + 1.0) * 0.5).clamp(0.0, 1.0) as f64);
        let (px, py) = tex.buf.to_px([win[0] + u * win[2], win[1] + v * win[3]]);
        let t = tex.buf.img.sample_bilinear_clamped(px, py);
        // Volume Shade dims and Fog Depth Cue blends the texture's colour (premultiplied by its
        // own alpha), as they do a plain particle's.
        let (keep, mix) = (1.0 - ex.dim, ex.fog_mix);
        let rgb = |i: usize| t[i] * keep * (1.0 - mix) + ex.fog[i] * t[3] * mix;
        Some([rgb(0) * a, rgb(1) * a, rgb(2) * a, t[3] * a])
    };
    raster(&mut img, &items, |it| sprite_bbox(&it.0), shade, acc);
    img
}

/// The fetched texture frame nearest to `frame` (frames newest first).
fn birth_frame_of(frames: &[(i64, crate::LayerPixels)], frame: i64) -> Option<&crate::LayerPixels> {
    frames.iter().min_by_key(|(f, _)| f.abs_diff(frame)).map(|(_, t)| t)
}

/// Effect Camera ▸ FOV's default (degrees).
pub(super) const PW_FOV: f64 = 50.0;

/// What CC Particle World sees its particles through.
enum PwCamera {
    /// Extras ▸ Effect Camera, in world units (layer widths): `dist` from the world origin (the
    /// layer centre) along −z, the world turned by `rot` (`None` = not turned) about the origin,
    /// `focal` the scale at unit depth; particles nearer than `near` aren't drawn.
    Effect { rot: Option<[[f32; 3]; 3]>, dist: f32, focal: f32, near: f32 },
    /// The comp's active camera layer, on buffer-world points (After Effects then ignores the
    /// Effect Camera).
    Comp(crate::card3d::Proj),
}

/// A particle as the camera sees it: depth (larger is farther), buffer pixel, size scale `k`
/// (buffer pixels per world unit = `k · layer width · buffer scale`) and velocity in world units
/// on screen (× the same factor for buffer pixels).
struct PwSeen {
    depth: f32,
    /// Distance in front of the camera in world units (layer widths), for Depth Cue.
    world_depth: f32,
    x: f32,
    y: f32,
    k: f32,
    v: [f32; 2],
}

impl PwCamera {
    fn new(ctx: &EffectCtx, b: &Buf) -> PwCamera {
        let [lw, lh] = ctx.layer_size;
        if let Some(cam) = ctx.env.host.and_then(|h| h.comp_scene()).filter(|sc| sc.camera_layer).and_then(|sc| sc.camera) {
            let c = [b.offset[0] + lw * 0.5 * b.scale, b.offset[1] + lh * 0.5 * b.scale];
            return PwCamera::Comp(crate::card3d::comp_proj(&cam, c, b));
        }
        let f = |id: &str, d: f64| ctx.params.get(&format!("{PW_EFFECT_CAMERA}{id}")).map(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(d);
        // The camera keeps the origin's plane at the scale Distance gives it as FOV changes
        // (moving in for a wider view), so FOV sets how strong the perspective is. Distance 2
        // shows the origin's plane at the layer's own scale.
        let half = |fov: f64| (fov.clamp(1.0, 179.0).to_radians() * 0.5).tan();
        let zoom = half(PW_FOV) / half(f("fov", PW_FOV));
        let dist = f("distance", 2.0).max(0.01) * zoom;
        let a = [f("rotationX", 0.0), f("rotationY", 0.0), f("rotationZ", 0.0)];
        let rot = (a != [0.0; 3]).then(|| {
            let r = crate::card3d::rot_ordered(a[0].to_radians(), a[1].to_radians(), a[2].to_radians(), 0);
            r.map(|row| row.map(|v| v as f32))
        });
        PwCamera::Effect { rot, dist: dist as f32, focal: (2.0 * zoom) as f32, near: (0.025 * dist) as f32 }
    }

    /// How the camera sees world point `p` moving at `v`; `None` behind or too close to it.
    fn see(&self, p: [f32; 3], v: [f32; 3], lw: f32, lh: f32, b: &Buf) -> Option<PwSeen> {
        match self {
            PwCamera::Effect { rot, dist, focal, near } => {
                let turn = |r: &[[f32; 3]; 3], q: [f32; 3]| r.map(|row| row[0] * q[0] + row[1] * q[1] + row[2] * q[2]);
                let (p, v) = match rot {
                    Some(r) => (turn(r, p), turn(r, v)),
                    None => (p, v),
                };
                let zc = dist + p[2];
                if zc.is_nan() || zc <= *near {
                    return None;
                }
                let k = focal / zc;
                let (x, y) = b.to_px([(lw * 0.5 + p[0] * lw * k) as f64, (lh * 0.5 + p[1] * lw * k) as f64]);
                Some(PwSeen { depth: zc, world_depth: zc, x: x as f32, y: y as f32, k, v: [v[0], v[1]] })
            }
            PwCamera::Comp(proj) => {
                let (s, lw, lh) = (b.scale, lw as f64, lh as f64);
                let u = lw * s;
                let at = [b.offset[0] + lw * 0.5 * s + p[0] as f64 * u, b.offset[1] + lh * 0.5 * s + p[1] as f64 * u, p[2] as f64 * u];
                let seen = proj.view(at, [v[0] as f64, v[1] as f64, v[2] as f64])?;
                let k = seen.scale;
                Some(PwSeen {
                    depth: seen.depth as f32,
                    world_depth: (seen.depth / u.max(1e-9)) as f32,
                    x: seen.at[0] as f32,
                    y: seen.at[1] as f32,
                    k: k as f32,
                    v: [(seen.vel[0] / k) as f32, (seen.vel[1] / k) as f32],
                })
            }
        }
    }
}

/// What a textured square needs of its particle besides the sprite.
#[derive(Clone, Copy, Debug, Default)]
struct PwExtra {
    /// Random texture window origin (Texture ▸ Scatter), each in [0, 1).
    rnd: [f32; 2],
    /// Age in seconds (Texture Time ▸ Birth).
    age: f32,
    /// The comp frame it was born at (Texture Time ▸ Birth).
    birth_frame: i64,
    /// Volume Shade's darkening (0 = none), applied to a textured square's colour.
    dim: f32,
    /// Fog Depth Cue's blend toward `fog` (0 = none), applied to a textured square's colour.
    fog_mix: f32,
    fog: [f32; 3],
}

/// Particle Emitter 3D's sprites with what textured squares need of each.
struct PwPlan {
    plan: SpritePlan,
    extra: Vec<PwExtra>,
}

/// CC Particle World's sprites (far to near), `None` before anything is born.
pub(super) fn particle_world_plan(ctx: &EffectCtx, b: &Buf) -> Option<SpritePlan> {
    particle_world_build(ctx, b, false).map(|p| p.plan)
}

/// Extras ▸ Depth Cue: how much of a particle `world_depth` units from the camera remains
/// (1 nearer than Distance, then falling off as Distance / depth).
fn depth_cue(distance: f32, world_depth: f32) -> f32 {
    if world_depth <= distance { 1.0 } else { (distance / world_depth).clamp(0.0, 1.0) }
}

/// [`particle_world_plan`] with the textured squares' extras. `birth`: find each particle's
/// birth frame (only Texture Time ▸ Birth reads it, and the host call is not free).
fn particle_world_build(ctx: &EffectCtx, b: &Buf, birth: bool) -> Option<PwPlan> {
    let pr = ctx.params;
    let (lw, lh) = (ctx.layer_size[0] as f32, ctx.layer_size[1] as f32);
    let phys = pw_phys(ctx);
    if phys.rate <= 0.0 && ctx.time <= 0.0 {
        return None;
    }
    let st = pw_state(ctx, &phys);
    let kind = pr.e("particle/particleType");
    let look = Look::from(pr);
    let custom = (pr.e("particle/colorMap") == 1).then(|| custom_stops(pr));
    let spin = Spin::from(pr);
    let visible = pw_floor(pr).map(|(f, v)| (f.y, v)).filter(|(_, v)| *v != 0);
    let cue = pr.e("extras/depthCue/type");
    let cue_distance = fd(pr, "extras/depthCue/distance", 4.0).max(1e-3) as f32;
    let fog = pr.color("extras/depthCue/fogColor");
    // Volume Shade: particles on the side of the cloud away from the light are darker.
    let volume = (fd(pr, "particle/volumeShade", 0.0) / 100.0).clamp(0.0, 1.0) as f32;
    let light = norm3([
        fd(pr, "extras/lightDirection/lightX", -0.5) as f32,
        fd(pr, "extras/lightDirection/lightY", -0.5) as f32,
        fd(pr, "extras/lightDirection/lightZ", -1.0) as f32,
    ]);
    let centre = if volume > 0.0 && !st.parts.is_empty() {
        let n = st.parts.len() as f32;
        let sum = st.parts.iter().fold([0.0f32; 3], |a, q| [a[0] + q.p[0], a[1] + q.p[1], a[2] + q.p[2]]);
        Some(sum.map(|v| v / n))
    } else {
        None
    };
    let s = b.scale as f32;
    let cam = PwCamera::new(ctx, b);
    let shade = |q: &Particle, c: &mut [f32; 4], world_depth: f32| -> (f32, f32) {
        let (mut dim, mut mix) = (0.0f32, 0.0f32);
        if let Some(stops) = &custom {
            let u = (q.age / q.life.max(1e-4)).clamp(0.0, 1.0);
            let cc = custom_color_at(stops, u);
            c[..3].copy_from_slice(&cc);
        }
        if let Some(m) = centre {
            let d = [q.p[0] - m[0], q.p[1] - m[1], q.p[2] - m[2]];
            let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            let lit = if len > 1e-6 { 0.5 + 0.5 * (d[0] * light[0] + d[1] * light[1] + d[2] * light[2]) / len } else { 1.0 };
            let k = 1.0 - volume * (1.0 - lit);
            (0..3).for_each(|i| c[i] *= k);
            dim = 1.0 - k;
        }
        match cue {
            1 => c[3] *= depth_cue(cue_distance, world_depth),
            2 => {
                let a = depth_cue(cue_distance, world_depth);
                (0..3).for_each(|i| c[i] = fog[i] + (c[i] - fog[i]) * a);
                mix = 1.0 - a;
            }
            _ => {}
        }
        (dim, mix)
    };
    let setting = |id, default| pr.get(id).map(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(default);
    let initial = setting("particle/rotation/initial", 0.0).rem_euclid(360.0).to_radians() as f32;
    let spin_rate = spin_radians(setting(PW_SPEED, PW_ROTATION_SPEED));
    let spread = (setting("particle/rotation/initialVariation", 360.0).clamp(0.0, 360.0) / 360.0) as f32;
    let speed_variation = setting(PW_VARIATION, 0.0).clamp(0.0, 100.0) / 100.0;
    let end = steps_at(ctx.time);
    let spin_history = spin_history(ctx, &st.parts, end, spin_rate, speed_variation);
    let mut list: Vec<(f32, Sprite, PwExtra)> = st
        .parts
        .par_iter()
        .filter_map(|q| {
            if let Some((fy, vis)) = visible
                && ((vis == 1 && q.p[1] > fy) || (vis == 2 && q.p[1] < fy))
            {
                return None;
            }
            let PwSeen { depth, world_depth, x, y, k, v } = cam.see(q.p, q.v, lw, lh, b)?;
            let (mut c, size) = look.at(q);
            let (dim, fog_mix) = shade(q, &mut c, world_depth);
            let vel = [v[0] * lw * k * s, v[1] * lw * k * s];
            // Keep the original phase distribution at the default 360° spread.
            let phase = (q.id % 628) as f32 * 0.01 * spread;
            let history = spin_history.as_ref().and_then(|history| {
                // Exactly the whole simulation steps after birth, plus the same deterministic
                // fraction of the birth step that was used to start the particle's motion.
                let whole = usize::try_from(end.checked_sub(u64::from(q.birth_step))?.checked_sub(1)?).ok()?;
                let frac = f64::from(h(q.id, 12, phys.seed));
                let (a, b) = (history.get(whole)?, history.get(whole + 1)?);
                Some(std::array::from_fn(|i| (a[i] + (b[i] - a[i]) * frac) as f32))
            });
            let [angle, random_angle] = history.unwrap_or_else(|| {
                let angle = q.age * spin_rate as f32;
                [angle, angle * speed_variation as f32]
            });
            let jitter = if random_angle == 0.0 { 0.0 } else { random_angle * (2.0 * crate::util::hash1(q.id, 0, phys.seed) - 1.0) };
            let (rot, narrow) = spin.orient(q.id, initial + phase, angle + jitter, vel);
            let r = size * 0.5 * lw * k * s * 0.25 * narrow;
            let sp = type_sprite(kind, x, y, r, c, vel, rot);
            let extra = PwExtra {
                rnd: [q.rnd, h(q.id, 22, 0x7e57)],
                age: q.age,
                birth_frame: if birth { birth_frame(ctx, q.age) } else { 0 },
                dim,
                fog_mix,
                fog: [fog[0], fog[1], fog[2]],
            };
            Some((depth, sp, extra))
        })
        .collect();
    list.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (sprites, extra): (Vec<Sprite>, Vec<PwExtra>) = list.into_iter().map(|(_, s, e)| (s, e)).unzip();
    let mut plan = particle_sprites(sprites, pr.e("particle/transferMode"));
    // Composite With Original: the particles over the layer instead of replacing it.
    if bd(pr, "extras/compositeWithOriginal", false) {
        plan.post = Post::Combine(0);
    }
    Some(PwPlan { plan, extra })
}

/// The CC particle systems' sprites with their Transfer Mode (Composite, Screen, Add, Black
/// Background).
fn particle_sprites(sprites: Vec<Sprite>, mode: u32) -> SpritePlan {
    // The particles replace the layer (After Effects shows no trace of the source in any
    // Transfer Mode, which sets how the particles meet each other).
    SpritePlan { sprites, tints: vec![], acc: if mode == 2 { Acc::Add } else { Acc::Over }, post: Post::Replace }
}

// CC Particle Systems II

pub(super) static PS2_CACHE: SimCache<PState> = SimCache::new(6);

/// Particles per second per unit of CC Particle Systems II's Birth Rate.
pub(super) const PS2_RATE: f64 = 60.0;

/// CC Particle Systems II's physics.
pub(super) fn ps2_phys(ctx: &EffectCtx) -> Phys {
    let pr = ctx.params;
    let lh = ctx.layer_size[1] as f32;
    let unit = lh.max(1.0);
    let dir = (pr.f("physics/direction") as f32).to_radians();
    Phys {
        rate: pr.f("birthRate").max(0.0) * PS2_RATE,
        life: pr.f("longevity").max(0.0) as f32,
        radius: [pr.f("producer/radiusX").max(0.0) as f32 / unit, pr.f("producer/radiusY").max(0.0) as f32 / unit, 0.0],
        anim: [0u32, 1, 2, 3, 4, 5, 6, 7, 8, 9][pr.e("physics/animation").min(9) as usize],
        speed: pr.f("physics/velocity") as f32 * 0.25,
        gravity: [0.0, pr.f("physics/gravity") as f32 * 0.5, 0.0],
        resistance: pr.f("physics/resistance").max(0.0) as f32,
        // AE angles: 0° = up, clockwise.
        axis: [dir.sin(), -dir.cos(), 0.0],
        extra: pr.f("physics/extra") as f32,
        extra_angle: 45.0 * pr.f("physics/extra") as f32,
        seed: (pr.f("randomSeed") as u32).wrapping_mul(0x85ebca6b) ^ ctx.seed,
        max: 40_000,
        flat: true,
        floor: None,
        hold: false,
    }
}

pub(super) fn particle_systems2(ctx: &EffectCtx, b: Buf) -> Buf {
    let pr = ctx.params;
    // Color Map ▸ Origin…: the layer's colour under the producer replaces Birth Color (and
    // Death Color with Origin Constant). The layer is read on the CPU only
    // (`catalog::CPU_ONLY_CONTROLS`), as for Source Alpha Inheritance.
    let origin = match pr.e("particle/colorMap") {
        m @ (1 | 2) => {
            let at = pr.get("producer/position").map(Value::as_vec2).unwrap_or([ctx.layer_size[0] * 0.5, ctx.layer_size[1] * 0.5]);
            let (x, y) = b.to_px(at);
            let (c, a) = unpremul(b.img.sample_bilinear_clamped(x, y));
            // Below unpremul's alpha floor the colour is unknown (black): keep Birth Color.
            (a > 1e-6).then_some((c, m == 2))
        }
        _ => None,
    };
    let mut plan = ps2_build(ctx, &b, origin);
    if bd(pr, "particle/sourceAlphaInheritance", false) {
        // Each particle is as opaque as the layer under it.
        let src = &b.img;
        plan.sprites.par_iter_mut().for_each(|sp| sp.c[3] *= src.sample_bilinear(sp.x as f64, sp.y as f64)[3].clamp(0.0, 1.0));
    }
    plan.finish(b)
}

/// CC Particle Systems II's sprites.
pub(super) fn particle_systems2_plan(ctx: &EffectCtx, b: &Buf) -> SpritePlan {
    ps2_build(ctx, b, None)
}

/// CC Particle Systems II's sprites; `origin`: the colour that replaces Birth Color (and Death
/// Color when the flag is set).
fn ps2_build(ctx: &EffectCtx, b: &Buf, origin: Option<([f32; 3], bool)>) -> SpritePlan {
    let pr = ctx.params;
    let lh = ctx.layer_size[1] as f32;
    let unit = lh.max(1.0);
    let st = PS2.state(ctx, &ps2_phys(ctx));
    let kind = pr.e("particle/particleType");
    let mut look = Look::from(pr);
    if let Some((c, constant)) = origin {
        look.birth = [c[0], c[1], c[2], look.birth[3]];
        if constant {
            look.death = [c[0], c[1], c[2], look.death[3]];
        }
    }
    let s = b.scale as f32;
    let sprites: Vec<Sprite> = st
        .parts
        .iter()
        .map(|q| {
            let (bx, by) = b.to_px([(q.p[0] * unit) as f64, (q.p[1] * unit) as f64]);
            let (c, size) = look.at(q);
            let r = size * unit * 0.02 * s;
            let vel = [q.v[0] * unit * s, q.v[1] * unit * s];
            let (rot, _) = Spin::DEFAULT.at(q.id, q.age, vel);
            type_sprite(kind, bx as f32, by as f32, r, c, vel, rot)
        })
        .collect();
    particle_sprites(sprites, pr.e("particle/transferMode"))
}

// CC Mr. Mercury

pub(super) static MERCURY_CACHE: SimCache<PState> = SimCache::new(6);

/// Blobs per second per unit of CC Mr. Mercury's Birth Rate.
pub(super) const MERCURY_RATE: f64 = 10.0;

/// A CC Mr. Mercury blob (buffer px).
#[derive(Clone, Copy, Debug)]
pub struct Blob {
    pub x: f32,
    pub y: f32,
    pub r: f32,
}

/// CC Mr. Mercury's physics.
pub(super) fn mercury_phys(ctx: &EffectCtx) -> Phys {
    let pr = ctx.params;
    let unit = (ctx.layer_size[1] as f32).max(1.0);
    let dir = (pr.f("direction") as f32).to_radians();
    Phys {
        rate: pr.f("birthRate").max(0.0) * MERCURY_RATE,
        life: pr.f("longevity").max(0.0) as f32,
        radius: [pr.f("radiusX").max(0.0) as f32 / unit, pr.f("radiusY").max(0.0) as f32 / unit, 0.0],
        anim: [0u32, 1, 2, 3, 4, 5, 6, 7, 8, 9][pr.e("animation").min(9) as usize],
        speed: pr.f("velocity") as f32 * 0.3,
        gravity: [0.0, pr.f("gravity") as f32 * 0.5, 0.0],
        resistance: pr.f("resistance").max(0.0) as f32,
        axis: [dir.sin(), -dir.cos(), 0.0],
        extra: pr.f("extra") as f32,
        extra_angle: 45.0 * pr.f("extra") as f32,
        seed: ctx.seed.wrapping_mul(0xc2b2ae35),
        max: 4_000,
        flat: true,
        floor: None,
        hold: false,
    }
}

/// CC Mr. Mercury's blobs this frame, from its particle simulation (for buffer geometry `b`).
pub fn mercury_blobs(ctx: &EffectCtx, b: &Buf) -> Vec<Blob> {
    let pr = ctx.params;
    let unit = (ctx.layer_size[1] as f32).max(1.0);
    let phys = mercury_phys(ctx);
    let st = MERCURY.state(ctx, &phys);
    let (bs, ds) = (pr.f("blobBirthSize") as f32, pr.f("blobDeathSize") as f32);
    let s = b.scale as f32;
    // Influence Map: a blob's reach is Blob Influence scaled over its life (folded into its
    // radius, so the field's reach stays radius × 2 × (1 + Blob Influence)).
    let influence = (pr.f("blobInfluence") as f32 / 100.0).max(0.0);
    let map = pr.e("influenceMap");
    st.parts
        .iter()
        .map(|q| {
            let u = (q.age / q.life.max(1e-4)).clamp(0.0, 1.0);
            let size = bs + (ds - bs) * u;
            let (bx, by) = b.to_px([(q.p[0] * unit) as f64, (q.p[1] * unit) as f64]);
            let mut r = (size * unit * 0.08 * s).max(0.0);
            if map != 0 {
                let m = match map {
                    1 => u,
                    2 => 1.0 - u,
                    _ => (4.0 * u * (1.0 - u)).min(1.0),
                };
                r *= (1.0 + influence * m) / (1.0 + influence);
            }
            Blob { x: bx as f32, y: by as f32, r }
        })
        .filter(|q| q.r > 0.1)
        .collect()
}

pub(super) fn mr_mercury(ctx: &EffectCtx, mut b: Buf) -> Buf {
    let pr = ctx.params;
    let blobs = mercury_blobs(ctx, &b);
    let influence = pr.f("blobInfluence") as f32 / 100.0;
    let s = b.scale as f32;
    let (w, hh) = (b.img.width, b.img.height);
    // Field and gradient accumulate additively: [f, gx, gy, _].
    let mut field = Image::new(w, hh);
    let infl = 1.0 + influence;
    raster(
        &mut field,
        &blobs,
        |q| {
            let e = q.r * 2.0 * infl;
            Some([q.x - e, q.y - e, q.x + e, q.y + e])
        },
        |q, x, y| {
            let (dx, dy) = (x - q.x, y - q.y);
            let rr = q.r * 2.0 * infl;
            let d2 = (dx * dx + dy * dy) / (rr * rr);
            if d2 >= 1.0 {
                return None;
            }
            let k = 1.0 - d2;
            let f = k * k * k;
            let g = -6.0 * k * k / (rr * rr);
            Some([f, g * dx, g * dy, 0.0])
        },
        Acc::Add,
    );
    let thr = 0.35f32;
    let ambient = pr.f("shading/ambient") as f32 / 100.0;
    let diffuse = pr.f("shading/diffuse") as f32 / 100.0;
    let specular = pr.f("shading/specular") as f32 / 100.0;
    let rough = pr.f("shading/roughness").max(0.001) as f32;
    let metal = pr.f("shading/metal") as f32 / 100.0;
    let li = pr.f("light/lightIntensity") as f32 / 100.0;
    let lc = pr.color("light/lightColor");
    let ldir = (pr.f("light/lightDirection") as f32).to_radians();
    let lheight = pr.f("light/lightHeight") as f32 / 100.0;
    let l = norm3([ldir.sin(), -ldir.cos(), lheight.max(0.05)]);
    // Light: Using / Light Type / Light Position and Material Opacity (the CPU only:
    // `catalog::CPU_ONLY_CONTROLS`).
    let (light, used) = SimLight::from(ctx, &b, l);
    let lc = if pr.e("light/using") == 1 { [used[0], used[1], used[2], 1.0] } else { lc };
    let opacity = (fd(pr, "shading/materialOpacity", 100.0) / 100.0).clamp(0.0, 1.0) as f32;
    let src = b.img.clone();
    let mut out = Image::new(w, hh);
    out.rows_mut().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let fv = field.data[y * w as usize + x];
            let f = fv[0];
            if f <= thr * 0.8 {
                continue;
            }
            let cov = ((f - thr * 0.8) / (thr * 0.4)).clamp(0.0, 1.0);
            let n = norm3([fv[1] * 3.0, fv[2] * 3.0, 1.0 / (1.0 + f)]);
            // Refract the layer through the blob.
            let sp = src.sample_bilinear_clamped(x as f64 + 0.5 - n[0] as f64 * 12.0 * s as f64, y as f64 + 0.5 - n[1] as f64 * 12.0 * s as f64);
            let (c, sa) = unpremul(sp);
            let base = if sa > 0.0 { c } else { [0.7, 0.7, 0.75] };
            let (nl, spec) = match light.towards(x as f32 + 0.5, y as f32 + 0.5) {
                Some(l) => {
                    let nl = (n[0] * l[0] + n[1] * l[1] + n[2] * l[2]).max(0.0);
                    let hv = norm3([l[0], l[1], l[2] + 1.0]);
                    (nl, (n[0] * hv[0] + n[1] * hv[1] + n[2] * hv[2]).max(0.0).powf(1.0 / rough) * specular * li)
                }
                None => (0.0, 0.0),
            };
            let shade = ambient + diffuse * nl * li;
            let cc: [f32; 3] = std::array::from_fn(|k| base[k] * shade + spec * (lc[k] * (1.0 - metal) + base[k] * metal));
            let cov = if opacity < 1.0 { cov * opacity } else { cov };
            *px = [cc[0] * cov, cc[1] * cov, cc[2] * cov, cov];
        }
    });
    b.img = out;
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EffectEnv, Params};

    fn ctx<'a>(params: &'a Params, time: f64, env: EffectEnv<'a>) -> EffectCtx<'a> {
        EffectCtx { params, time, layer_size: [100.0, 100.0], seed: 1, adjustment: false, env }
    }

    /// At 120 fps two renders a comp frame apart can run the same number of simulation steps:
    /// the particles are the same age, so their birth frame must not move.
    #[test]
    fn birth_frame_follows_simulation_time() {
        let params = Params::default();
        let at = |t: f64| {
            let env = EffectEnv { frame_rate: 120.0, comp_time: t, ..Default::default() };
            birth_frame(&ctx(&params, t, env), 0.5)
        };
        assert_eq!(steps_at(1.0), steps_at(1.0 + 1.0 / 120.0));
        assert_eq!(at(1.0), at(1.0 + 1.0 / 120.0));
        // On a step boundary the birth frame is the plain comp frame the particle's age gives.
        assert_eq!(at(1.0), 60);
        // A whole step later the particle is a step older in comp time too.
        assert_eq!(at(1.0 + 1.0 / 60.0), 62);
    }

    /// A stretched emitter's shutter samples stay inside the comp-time shutter: their layer times
    /// are the emitter's own times at those comp times, not comp-frame offsets added to layer time.
    #[test]
    fn shutter_samples_follow_comp_time_on_a_stretched_emitter() {
        use crate::EffectHost;
        struct Stretched;
        impl crate::EffectHost for Stretched {
            fn layer(&self, _: u64, _: bool) -> Option<crate::LayerPixels> {
                None
            }
            fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
                None
            }
            fn comp_time_at_layer(&self, t: f64) -> Option<f64> {
                Some(t * 8.0)
            }
            fn layer_time_at_comp(&self, t: f64) -> Option<f64> {
                Some(t / 8.0)
            }
        }
        let params = Params::default();
        let (comp_time, fps) = (8.1, 30.0);
        let env = EffectEnv { host: Some(&Stretched), frame_rate: fps, comp_time, ..Default::default() };
        let effect = ctx(&params, comp_time / 8.0, env);
        // A 180 degree shutter at -90 degrees phase: a quarter of a comp frame either side.
        let half = 0.25 / fps;
        for offset in [-half, 0.0, half] {
            let (layer_time, sample_comp) = shutter_sample(&effect, offset);
            assert!((sample_comp - (comp_time + offset)).abs() < 1e-9);
            assert!((Stretched.comp_time_at_layer(layer_time).unwrap_or(f64::NAN) - sample_comp).abs() < 1e-9, "the layer time maps back to the sample");
        }
    }

    #[test]
    fn birth_texture_uses_source_choice_and_stretched_comp_time() {
        use std::sync::Mutex;
        struct Host(Mutex<Vec<(u8, f64)>>);
        impl crate::EffectHost for Host {
            fn layer(&self, _: u64, _: bool) -> Option<crate::LayerPixels> {
                None
            }
            fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
                None
            }
            fn comp_time_at_layer(&self, t: f64) -> Option<f64> {
                Some(t * 2.0)
            }
            fn layer_source_at(&self, _: u64, t: f64) -> Option<crate::LayerPixels> {
                self.0.lock().unwrap().push((0, t));
                Some(crate::LayerPixels::default())
            }
            fn layer_masks_at(&self, _: u64, t: f64) -> Option<crate::LayerPixels> {
                self.0.lock().unwrap().push((1, t));
                Some(crate::LayerPixels::default())
            }
            fn layer_at(&self, _: u64, t: f64, effects: bool) -> Option<crate::LayerPixels> {
                assert!(effects);
                self.0.lock().unwrap().push((2, t));
                Some(crate::LayerPixels::default())
            }
        }
        let host = Host(Mutex::new(Vec::new()));
        let mut params = Params::default();
        params.values.insert(PW_TEXTURE_LAYER.into(), Value::Layer(Some(7)));
        let env = EffectEnv { host: Some(&host), frame_rate: 30.0, comp_time: 4.0, ..Default::default() };
        for choice in 0..=2 {
            params.values.insert(crate::layer_source_id(PW_TEXTURE_LAYER), Value::Enum(choice));
            let effect = ctx(&params, 2.0, env);
            let extra = PwExtra { age: 1.0, birth_frame: birth_frame(&effect, 1.0), ..Default::default() };
            assert_eq!(extra.birth_frame, 60);
            assert_eq!(birth_textures(&effect, &[extra], BIRTH_TEXTURE_BYTES).len(), 1);
        }
        assert_eq!(*host.0.lock().unwrap(), [(0, 2.0), (1, 2.0), (2, 2.0)]);
    }

    #[test]
    fn birth_texture_limit_keeps_newest_particles_with_negative_stretch() {
        use std::sync::Mutex;
        struct Reverse(Mutex<Vec<f64>>);
        impl crate::EffectHost for Reverse {
            fn layer(&self, _: u64, _: bool) -> Option<crate::LayerPixels> {
                None
            }
            fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
                None
            }
            fn comp_time_at_layer(&self, t: f64) -> Option<f64> {
                Some(-t)
            }
            fn layer_at(&self, _: u64, t: f64, _: bool) -> Option<crate::LayerPixels> {
                self.0.lock().unwrap().push(t);
                Some(crate::LayerPixels::default())
            }
        }
        let host = Reverse(Mutex::new(Vec::new()));
        let mut params = Params::default();
        params.values.insert(PW_TEXTURE_LAYER.into(), Value::Layer(Some(7)));
        let env = EffectEnv { host: Some(&host), frame_rate: 30.0, comp_time: -200.0, ..Default::default() };
        let effect = ctx(&params, 200.0, env);
        let ages = 0..=BIRTH_TEXTURE_FRAMES;
        let extra: Vec<_> = ages.clone().rev().map(|n| PwExtra { age: n as f32, birth_frame: birth_frame(&effect, n as f32), ..Default::default() }).collect();
        let fetched = birth_textures(&effect, &extra, BIRTH_TEXTURE_BYTES);
        assert_eq!(fetched.len(), BIRTH_TEXTURE_FRAMES);
        // The youngest births are kept, the oldest one is the one dropped (the stretch runs
        // comp time backwards, so the oldest has the newest comp frame).
        let time_of = |age: usize| birth_frame(&effect, age as f32) as f64 / 30.0;
        let times = host.0.lock().unwrap();
        assert_eq!(times.first(), Some(&time_of(0)));
        assert!(!times.contains(&time_of(BIRTH_TEXTURE_FRAMES)), "the oldest simulation birth is dropped");
    }

    /// The memory budget holds back frames, the first one too: the particles then show the
    /// current texture.
    #[test]
    fn birth_textures_stay_within_the_memory_budget() {
        struct Big;
        impl crate::EffectHost for Big {
            fn layer(&self, _: u64, _: bool) -> Option<crate::LayerPixels> {
                None
            }
            fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
                None
            }
            fn layer_at(&self, _: u64, _: f64, _: bool) -> Option<crate::LayerPixels> {
                Some(crate::LayerPixels { buf: Buf { img: Image::new(32, 32), offset: [0.0; 2], scale: 1.0 }, size: [32.0, 32.0] })
            }
        }
        let mut params = Params::default();
        params.values.insert(PW_TEXTURE_LAYER.into(), Value::Layer(Some(7)));
        let env = EffectEnv { host: Some(&Big), frame_rate: 30.0, ..Default::default() };
        let effect = ctx(&params, 2.0, env);
        let extra: Vec<_> = (0..4).map(|n| PwExtra { age: n as f32 * 0.5, birth_frame: birth_frame(&effect, n as f32 * 0.5), ..Default::default() }).collect();
        let frame_bytes = 32 * 32 * std::mem::size_of::<[f32; 4]>();
        assert_eq!(birth_textures(&effect, &extra, usize::MAX).len(), extra.len());
        for fit in 0..extra.len() {
            let held = birth_textures(&effect, &extra, fit * frame_bytes + frame_bytes / 2);
            assert_eq!(held.len(), fit, "a budget for {fit} frames holds {fit}");
        }
    }
}
