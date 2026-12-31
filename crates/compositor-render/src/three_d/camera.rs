//! Cameras: the comp's active camera (camera layers or the default 50 mm comp camera), the 3D
//! views of the viewer (Front/Left/Top/Back/Right/Bottom orthographic views and three custom
//! perspective views) and the camera-tool math (orbit, pan, dolly) shared by the engine commands.
//!
//! Conventions: world space is comp space (x right, y down, z into the screen). Camera space has
//! x right, y down and z forward (depth). The perspective projection maps camera space to comp
//! pixels as `x' = zoom·x/z + w/2`; orthographic views use `x' = zoom·x + w/2`.

use std::collections::BTreeMap;

use effectcraft_geom::{Mat4, Vec2, Vec3, vec2, vec3};
use effectcraft_project::{AutoOrient, Comp, Layer, LayerId};
use effectcraft_time::Tick;
use serde::{Deserialize, Serialize};

use crate::EvalCtx;

/// Closest a perspective camera renders (camera-space z, pixels).
pub const NEAR: f64 = 1.0;

/// Depth of field settings of a camera.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dof {
    /// Distance from the eye to the plane in focus (pixels).
    pub focus: f64,
    /// Aperture diameter (pixels).
    pub aperture: f64,
    /// Blur Level (1.0 = 100%).
    pub blur_level: f64,
    /// Iris Shape, Rotation, Roundness, Aspect Ratio and Diffraction Fringe.
    #[serde(default)]
    pub iris: super::bokeh::Iris,
    /// Highlight Gain, Threshold and Saturation.
    #[serde(default)]
    pub highlight: super::bokeh::Highlight,
}

impl Dof {
    /// Circle-of-confusion diameter (comp pixels) for a point at camera depth `z`.
    pub fn coc(&self, z: f64) -> f64 {
        // No defocus can be measured against a non-finite focus or depth, so it counts as in focus.
        if !z.is_finite() || z <= NEAR || !self.focus.is_finite() || self.focus <= 0.0 {
            return 0.0;
        }
        self.aperture * (z - self.focus).abs() / z * self.blur_level
    }
}

/// An evaluated camera.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CameraState {
    /// World → camera space (rigid).
    pub view: Mat4,
    /// Eye position in world space.
    pub eye: Vec3,
    /// Perspective: distance from the eye to the image plane (pixels). Orthographic: pixels per
    /// world unit.
    pub zoom: f64,
    pub ortho: bool,
    pub dof: Option<Dof>,
}

impl CameraState {
    /// World → comp pixels (homogeneous: divide by `w` for perspective cameras).
    pub fn projection(&self, comp_w: f64, comp_h: f64) -> Mat4 {
        if self.ortho {
            let z = self.zoom;
            Mat4([[z, 0.0, 0.0, comp_w * 0.5], [0.0, z, 0.0, comp_h * 0.5], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]) * self.view
        } else {
            effectcraft_geom::camera_matrix(comp_w, comp_h, self.eye, self.view, self.zoom)
        }
    }
    /// Camera-space depth of a world point.
    pub fn depth(&self, p: Vec3) -> f64 {
        self.view.apply(p).z
    }
    /// Unit view direction (world).
    pub fn forward(&self) -> Vec3 {
        let m = &self.view.0;
        vec3(m[2][0], m[2][1], m[2][2])
    }
    pub fn right(&self) -> Vec3 {
        let m = &self.view.0;
        vec3(m[0][0], m[0][1], m[0][2])
    }
    pub fn down(&self) -> Vec3 {
        let m = &self.view.0;
        vec3(m[1][0], m[1][1], m[1][2])
    }
    /// Project a world point to comp pixels; None when behind a perspective camera.
    pub fn project(&self, comp_w: f64, comp_h: f64, p: Vec3) -> Option<Vec2> {
        let c = self.view.apply(p);
        if self.ortho {
            return Some(vec2(self.zoom * c.x + comp_w * 0.5, self.zoom * c.y + comp_h * 0.5));
        }
        if c.z < NEAR {
            return None;
        }
        Some(vec2(self.zoom * c.x / c.z + comp_w * 0.5, self.zoom * c.y / c.z + comp_h * 0.5))
    }
    /// Direction from a shaded point towards the viewer.
    pub fn to_viewer(&self, p: Vec3) -> Vec3 {
        if self.ortho { -self.forward() } else { (self.eye - p).normalize() }
    }
}

/// View matrix from an eye, a forward direction and a screen-down hint.
pub fn basis_view(eye: Vec3, forward: Vec3, down_hint: Vec3) -> Mat4 {
    let f = forward.normalize();
    let f = if f.length() == 0.0 { vec3(0.0, 0.0, 1.0) } else { f };
    let mut d = down_hint - f * down_hint.dot(f);
    if d.length() < 1e-9 {
        d = if f.y.abs() < 0.99 { vec3(0.0, 1.0, 0.0) } else { vec3(0.0, 0.0, -1.0) };
        d = d - f * d.dot(f);
    }
    let d = d.normalize();
    let r = d.cross(f).normalize();
    Mat4([[r.x, r.y, r.z, 0.0], [d.x, d.y, d.z, 0.0], [f.x, f.y, f.z, 0.0], [0.0, 0.0, 0.0, 1.0]]) * Mat4::translate(-eye)
}

/// Orientation angles (degrees, [`Mat4::orientation`]'s order) that point +z along `dir` with
/// the layer's x axis kept level (no roll): the pitch about x, then the turn about the world's
/// vertical axis, written as Orientation.
pub fn orientation_for(dir: Vec3) -> [f64; 3] {
    let d = dir.normalize();
    let pitch = (-d.y).clamp(-1.0, 1.0).asin().to_degrees();
    let yaw = d.x.atan2(d.z).to_degrees();
    let o = (Mat4::rotate_y(yaw) * Mat4::rotate_x(pitch)).orientation_angles();
    [norm360(o.x), norm360(o.y), norm360(o.z)]
}

fn norm360(a: f64) -> f64 {
    let r = a.rem_euclid(360.0);
    if (r - 360.0).abs() < 1e-9 { 0.0 } else { r }
}

/// AE's camera presets (35 mm film width 36 mm): (name, focal length mm).
pub const PRESETS: [(&str, f64); 9] =
    [("15mm", 15.0), ("20mm", 20.0), ("24mm", 24.0), ("28mm", 28.0), ("35mm", 35.0), ("50mm", 50.0), ("80mm", 80.0), ("135mm", 135.0), ("200mm", 200.0)];

/// Film width the presets assume (mm, measured horizontally).
pub const FILM_SIZE_MM: f64 = 36.0;

/// Zoom (pixels) for a focal length on a comp `comp_w` pixels wide.
pub fn zoom_for_focal(comp_w: f64, focal_mm: f64) -> f64 {
    comp_w * focal_mm / FILM_SIZE_MM
}

/// Focal length (mm) of a zoom value.
pub fn focal_for_zoom(comp_w: f64, zoom: f64) -> f64 {
    zoom * FILM_SIZE_MM / comp_w.max(1.0)
}

/// Horizontal angle of view (degrees) of a zoom value.
pub fn angle_of_view(comp_w: f64, zoom: f64) -> f64 {
    2.0 * (comp_w * 0.5 / zoom.max(1e-9)).atan().to_degrees()
}

/// Default aperture (pixels) of the presets: 25.3 mm at a 1920-pixel-wide comp, proportional.
pub fn default_aperture(comp_w: f64) -> f64 {
    25.3 * comp_w / 1920.0
}

/// The comp camera used when there is no camera layer: the 50 mm preset at (w/2, h/2, −zoom)
/// looking at the comp centre, which shows the z = 0 plane at 100%.
pub fn default_camera(comp_w: f64, comp_h: f64) -> CameraState {
    let zoom = effectcraft_geom::default_camera_zoom(comp_w);
    let eye = vec3(comp_w / 2.0, comp_h / 2.0, -zoom);
    CameraState { view: basis_view(eye, vec3(0.0, 0.0, 1.0), vec3(0.0, 1.0, 0.0)), eye, zoom, ortho: false, dof: None }
}

/// Whether a camera layer is two-node (auto-orients towards its Point of Interest).
pub fn is_two_node(layer: &Layer) -> bool {
    layer.auto_orient == AutoOrient::TowardsPointOfInterest && layer.transform().is_some_and(|t| t.get("poi").is_some())
}

/// Rotation of a camera/light layer from its Orientation and X/Y/Z Rotation (layer → parent).
pub fn layer_rotation(ctx: &EvalCtx, layer: &Layer) -> Mat4 {
    let Some(tr) = layer.transform() else { return Mat4::IDENTITY };
    let o = ctx.v3(layer, tr, "orientation", [0.0; 3]);
    let rx = ctx.f(layer, tr, "rotationX", 0.0);
    let ry = ctx.f(layer, tr, "rotationY", 0.0);
    let rz = ctx.f(layer, tr, "rotation", 0.0);
    Mat4::orientation(Vec3::from(o)) * Mat4::rotation_xyz(rx, ry, rz)
}

/// World matrix of a layer's parent chain (identity when unparented).
pub fn parent_world(ctx: &EvalCtx, layer: &Layer) -> Mat4 {
    match layer.parent.and_then(|p| ctx.comp.layer(p)) {
        Some(p) => ctx.world_matrix(p),
        None => Mat4::IDENTITY,
    }
}

/// Rotation (local → parent) of a frame whose +z is `fwd` and whose +y is as close to
/// `down_hint` as possible.
pub fn basis_rotation(fwd: Vec3, down_hint: Vec3) -> Mat4 {
    let m = basis_view(Vec3::ZERO, fwd, down_hint).0;
    Mat4([[m[0][0], m[1][0], m[2][0], 0.0], [m[0][1], m[1][1], m[2][1], 0.0], [m[0][2], m[1][2], m[2][2], 0.0], [0.0, 0.0, 0.0, 1.0]])
}

/// Local rotation (layer → parent) of a camera or light: auto-orient towards the Point of
/// Interest (two-node), then Orientation and X/Y/Z Rotation.
pub fn rig_rotation(ctx: &EvalCtx, layer: &Layer) -> Mat4 {
    let rot = layer_rotation(ctx, layer);
    match layer.transform().filter(|_| is_two_node(layer)) {
        Some(tr) => {
            let (w, h) = (ctx.comp.width as f64, ctx.comp.height as f64);
            let pos = Vec3::from(ctx.v3(layer, tr, "position", [w / 2.0, h / 2.0, -1000.0]));
            let poi = Vec3::from(ctx.v3(layer, tr, "poi", [w / 2.0, h / 2.0, 0.0]));
            basis_rotation(poi - pos, vec3(0.0, 1.0, 0.0)) * rot
        }
        None => rot,
    }
}

// auto-orient

/// Direction of travel of a layer's position (parent space) at the context time.
///
/// Where the position is not moving (at and after the last keyframe, before the first, or while
/// holding) the last valid direction of travel is kept, so the layer does not snap back to its
/// unrotated pose at the end of a path.
fn path_tangent(ctx: &EvalCtx, layer: &Layer) -> Option<Vec3> {
    let tr = layer.transform()?;
    // Position (or its separated X/Y/Z dimensions) must be animated.
    let dims = ["position", "positionX", "positionY", "positionZ"];
    let moving = dims.iter().any(|m| tr.get(m).is_some_and(|p| p.keys.len() > 1 || p.has_expression()));
    if !moving {
        return None;
    }
    let dt = effectcraft_time::Tick::from_seconds_f64(0.005);
    let pos = |t| Vec3::from(ctx.at(t).v3(layer, tr, "position", [0.0; 3]));
    let dir = |d: Vec3| (d.length() > 1e-9 && d.length().is_finite()).then(|| d.normalize());
    if let Some(d) = dir(pos(ctx.time + dt) - pos(ctx.time - dt)) {
        return Some(d);
    }
    // No motion here: fall back on the nearest motion before this time (a backward difference at
    // each earlier key, latest first), then on the first motion after it.
    let mut keys: Vec<effectcraft_time::Tick> = dims.iter().filter_map(|m| tr.get(m)).flat_map(|p| p.keys.iter().map(|k| layer.comp_time(k.time))).collect();

    keys.sort();
    keys.dedup();
    keys.iter()
        .rev()
        .filter(|k| **k <= ctx.time)
        .find_map(|&k| dir(pos(k) - pos(k - dt)))
        .or_else(|| keys.iter().filter(|k| **k > ctx.time).find_map(|&k| dir(pos(k + dt) - pos(k))))
        .or_else(|| {
            // An expression has no keys to fall back on: sample it instead.
            let expr = dims.iter().any(|m| tr.get(m).is_some_and(|p| p.has_expression()));
            expr.then(|| sampled_tangent(ctx, layer, &pos, dt, true).or_else(|| sampled_tangent(ctx, layer, &pos, dt, false))).flatten()
        })
}

/// Samples spent on each phase of [`sampled_tangent`]: it runs per layer per frame.
const MOTION_SEARCH_STEPS: u32 = 12;

/// Direction of the motion nearest to the context time, before it (`earlier`) or after it, for a
/// position with no keyframes to fall back on (an expression). Steps 1, 2, 4, ... frames away
/// (within the layer's in/out points) until the position differs from the current one, then
/// bisects down to `dt` the moment the motion stopped (or started), so the heading kept is the
/// one at the end of the motion whichever frame is shown.
fn sampled_tangent(ctx: &EvalCtx, layer: &Layer, pos: &dyn Fn(effectcraft_time::Tick) -> Vec3, dt: effectcraft_time::Tick, earlier: bool) -> Option<Vec3> {
    let here = pos(ctx.time);
    let moved = |t| (pos(t) - here).length() > 1e-9;
    let limit = if earlier { layer.in_point.min(ctx.time) } else { layer.out_point.max(ctx.time) };
    let mut step = ctx.comp.frame_duration().max(dt);
    let (mut still, mut away) = (ctx.time, None);
    for _ in 0..MOTION_SEARCH_STEPS {
        let t = if earlier { (ctx.time - step).max(limit) } else { (ctx.time + step).min(limit) };
        if moved(t) {
            away = Some(t);
            break;
        }
        still = t;
        if t == limit {
            break;
        }
        step = step + step;
    }
    let mut away = away?;
    for _ in 0..MOTION_SEARCH_STEPS {
        if (still - away).abs() <= dt {
            break;
        }
        let mid = away + (still - away).mul_ratio(1, 2);
        if moved(mid) {
            away = mid;
        } else {
            still = mid;
        }
    }
    let d = if earlier { here - pos(away) } else { pos(away) - here };
    (d.length() > 1e-9 && d.length().is_finite()).then(|| d.normalize())
}

/// Auto-Orient ▸ Orient Along Path for 2D layers: extra Z rotation in degrees.
pub fn auto_orient_2d(ctx: &EvalCtx, layer: &Layer) -> f64 {
    if layer.auto_orient != AutoOrient::AlongPath {
        return 0.0;
    }
    path_tangent(ctx, layer).map(|t| t.y.atan2(t.x).to_degrees()).unwrap_or(0.0)
}

/// The most camera-facing layers whose parents are evaluated inside one another.
const MAX_ORIENT_NESTING: usize = 8;

thread_local! {
    static ORIENT_NESTING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `id` is `layer` or one of its parents.
fn in_parent_chain(ctx: &EvalCtx, layer: &Layer, id: effectcraft_project::LayerId) -> bool {
    let mut cur = Some(layer);
    let mut guard = 0;
    while let Some(l) = cur {
        if l.id == id || guard > 64 {
            return true;
        }
        guard += 1;
        cur = l.parent.and_then(|p| ctx.comp.layer(p));
    }
    false
}

/// Auto-orient for 3D layers: the rotation that replaces Orientation (Along Path: the layer's x
/// axis follows the motion path; Towards Camera: the layer faces the active camera).
pub fn auto_orient_3d(ctx: &EvalCtx, layer: &Layer, pos: Vec3) -> Option<Mat4> {
    match layer.auto_orient {
        AutoOrient::AlongPath => {
            let t = path_tangent(ctx, layer)?;
            // x = tangent, y ≈ down, z = x × y.
            let mut y = vec3(0.0, 1.0, 0.0) - t * t.y;
            if y.length() < 1e-9 {
                y = vec3(0.0, 0.0, 1.0) - t * t.z;
            }
            let y = y.normalize();
            let z = t.cross(y);
            Some(Mat4([[t.x, y.x, z.x, 0.0], [t.y, y.y, z.y, 0.0], [t.z, y.z, z.z, 0.0], [0.0, 0.0, 0.0, 1.0]]))
        }
        AutoOrient::TowardsCamera => {
            // A camera parented (through any chain) to this layer would recurse.
            if ctx.comp.active_camera(ctx.time).is_some_and(|c| in_parent_chain(ctx, c, layer.id)) {
                return None;
            }
            // The parent's world matrix evaluates the parent's own orientation: a parent cycle
            // of camera-facing layers would recurse without end, and a chain of them is walked
            // again from every link. Past MAX_ORIENT_NESTING the layer keeps its Orientation.
            let nesting = ORIENT_NESTING.with(|n| n.get());
            if nesting >= MAX_ORIENT_NESTING {
                return None;
            }
            // Restored when this scope ends, a panic unwinding through it included (the CPU retry
            // after one must not start with a raised count).
            struct Restore(usize);
            impl Drop for Restore {
                fn drop(&mut self) {
                    ORIENT_NESTING.with(|n| n.set(self.0));
                }
            }
            ORIENT_NESTING.with(|n| n.set(nesting + 1));
            let restore = Restore(nesting);
            let parent = parent_world(ctx, layer);
            drop(restore);
            let eye = active_camera(ctx).eye;
            let e = parent.inverse().unwrap_or(Mat4::IDENTITY).apply(eye);
            let d = pos - e;
            (d.length() > 1e-9).then(|| basis_rotation(d, vec3(0.0, 1.0, 0.0)))
        }
        _ => None,
    }
}

/// (eye, forward, down) in world space of a camera or light layer.
pub fn layer_frame(ctx: &EvalCtx, layer: &Layer) -> (Vec3, Vec3, Vec3) {
    let (w, h) = (ctx.comp.width as f64, ctx.comp.height as f64);
    let Some(tr) = layer.transform() else { return (vec3(w / 2.0, h / 2.0, -1000.0), vec3(0.0, 0.0, 1.0), vec3(0.0, 1.0, 0.0)) };
    let parent = parent_world(ctx, layer);
    let pos = Vec3::from(ctx.v3(layer, tr, "position", [w / 2.0, h / 2.0, -1000.0]));
    let local = rig_rotation(ctx, layer);
    let eye = parent.apply(pos);
    let fwd = parent.apply_vec(local.apply_vec(vec3(0.0, 0.0, 1.0))).normalize();
    let down = parent.apply_vec(local.apply_vec(vec3(0.0, 1.0, 0.0))).normalize();
    (eye, fwd, down)
}

/// Evaluate a camera layer.
pub fn layer_camera(ctx: &EvalCtx, cam: &Layer) -> CameraState {
    let w = ctx.comp.width as f64;
    let (eye, fwd, down) = layer_frame(ctx, cam);
    let opts = cam.props.sub("cameraOptions");
    let zoom = opts.map(|g| ctx.f(cam, g, "zoom", 1000.0)).unwrap_or(1000.0).max(1e-3);
    let dof = opts.filter(|g| ctx.b(cam, g, "dof")).map(|g| {
        // A non-finite Focus Distance would make every blur radius non-finite; use the value the
        // property defaults to (the zoom plane) instead.
        let focus = ctx.f(cam, g, "focusDistance", zoom);
        Dof {
            focus: if focus.is_finite() { focus } else { zoom },
            aperture: ctx.f(cam, g, "aperture", default_aperture(w)).max(0.0),
            blur_level: ctx.f(cam, g, "blurLevel", 100.0).max(0.0) / 100.0,
            iris: super::bokeh::Iris {
                sides: super::bokeh::Iris::sides_of_shape(ctx.e(cam, g, "irisShape")),
                rotation: ctx.f(cam, g, "irisRotation", 0.0),
                roundness: ctx.f(cam, g, "irisRoundness", 0.0) / 100.0,
                aspect: ctx.f(cam, g, "irisAspectRatio", 1.0).max(0.01),
                fringe: ctx.f(cam, g, "irisDiffractionFringe", 0.0).max(0.0) / 100.0,
            },
            highlight: super::bokeh::Highlight {
                gain: ctx.f(cam, g, "highlightGain", 0.0).clamp(0.0, 100.0) / 100.0,
                threshold: ctx.f(cam, g, "highlightThreshold", 255.0).clamp(0.0, 255.0) / 255.0,
                saturation: ctx.f(cam, g, "highlightSaturation", 0.0).clamp(0.0, 100.0) / 100.0,
            },
        }
    });
    CameraState { view: basis_view(eye, fwd, down), eye, zoom, ortho: false, dof }
}

/// The comp's active camera at the context time (topmost active camera layer, else the default).
pub fn active_camera(ctx: &EvalCtx) -> CameraState {
    match ctx.comp.active_camera(ctx.time) {
        Some(cam) => layer_camera(ctx, cam),
        None => default_camera(ctx.comp.width as f64, ctx.comp.height as f64),
    }
}

/// The viewer's 3D views (View ▸ Switch 3D View).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum View3D {
    #[default]
    ActiveCamera,
    Front,
    Left,
    Top,
    Back,
    Right,
    Bottom,
    Custom1,
    Custom2,
    Custom3,
    /// The comp's default camera (50 mm, looking at the comp centre), ignoring camera layers;
    /// orbitable like the custom views.
    Default,
}

impl View3D {
    pub const ALL: [View3D; 11] = [
        View3D::ActiveCamera,
        View3D::Default,
        View3D::Front,
        View3D::Left,
        View3D::Top,
        View3D::Back,
        View3D::Right,
        View3D::Bottom,
        View3D::Custom1,
        View3D::Custom2,
        View3D::Custom3,
    ];
    pub fn label(self) -> &'static str {
        match self {
            View3D::ActiveCamera => "Active Camera",
            View3D::Front => "Front",
            View3D::Left => "Left",
            View3D::Top => "Top",
            View3D::Back => "Back",
            View3D::Right => "Right",
            View3D::Bottom => "Bottom",
            View3D::Custom1 => "Custom View 1",
            View3D::Custom2 => "Custom View 2",
            View3D::Custom3 => "Custom View 3",
            View3D::Default => "Default",
        }
    }
    /// Stable id used by commands (`activeCamera`, `front`, `custom1`…).
    pub fn id(self) -> &'static str {
        match self {
            View3D::ActiveCamera => "activeCamera",
            View3D::Front => "front",
            View3D::Left => "left",
            View3D::Top => "top",
            View3D::Back => "back",
            View3D::Right => "right",
            View3D::Bottom => "bottom",
            View3D::Custom1 => "custom1",
            View3D::Custom2 => "custom2",
            View3D::Custom3 => "custom3",
            View3D::Default => "default",
        }
    }
    pub fn from_id(s: &str) -> Option<View3D> {
        let k: String = s.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
        View3D::ALL.into_iter().find(|v| v.id().eq_ignore_ascii_case(&k) || v.label().replace(' ', "").eq_ignore_ascii_case(&k))
    }
}

/// A view camera: eye, point of interest, screen-down hint, zoom (perspective) or scale (ortho).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewCam {
    pub eye: [f64; 3],
    pub poi: [f64; 3],
    pub down: [f64; 3],
    pub zoom: f64,
    pub ortho: bool,
}

/// The largest perspective zoom of a [`ViewCam`] that is kept as it is.
pub const MAX_VIEW_CAM: f64 = 1e6;

/// The largest coordinate and screen-down component of a [`ViewCam`] that is kept as it is. In a
/// perspective view Look At backs the eye away by zoom · radius · 2.2 / the comp's shorter side,
/// some 1.4e9 for a 30,000 × 1 comp at its default zoom, so the limit is past that; it is still
/// small enough that the view matrix and the projection stay finite.
pub const MAX_VIEW_COORD: f64 = 1e10;

/// The largest orthographic scale of a [`ViewCam`] that is kept as it is: twice the scale at which
/// Look At frames the smallest layer (1 px) of the largest comp (30,000 px: 30,000 / 2.2, about
/// 13,600), so a view the app framed reopens as it was. The compositor skips a layer whose plane
/// homography is edge-on within 1e-10, which for an orthographic view happens once the scale times
/// the layer origin's distance from the view's centre (in comp pixels) nears 1e10; for a layer
/// within a comp's size, this scale keeps that product some ten times short of it.
pub const MAX_ORTHO_SCALE: f64 = 3e4;

impl ViewCam {
    pub fn state(&self) -> CameraState {
        let eye = Vec3::from(self.eye);
        let poi = Vec3::from(self.poi);
        CameraState { view: basis_view(eye, poi - eye, Vec3::from(self.down)), eye, zoom: self.zoom, ortho: self.ortho, dof: None }
    }

    /// This camera brought within [`MAX_VIEW_COORD`], [`MAX_VIEW_CAM`] and, for an orthographic
    /// one, [`MAX_ORTHO_SCALE`], so that it can be drawn. A zoom past its limit becomes the limit.
    /// An eye or point of interest past the coordinate limit does not turn the view: the point of
    /// interest is brought within half the limit, and the eye's distance from it is cut along the
    /// direction it had (the screen-down hint is shortened the same way). `None` when it can't be
    /// brought there: a number that isn't finite, or a zoom of 0 or less. Every place that writes
    /// a view camera uses this, so the camera a session shows is the one a saved project reopens
    /// with.
    pub fn limited(self) -> Option<ViewCam> {
        let numbers = [self.eye, self.poi, self.down];
        if !numbers.iter().flatten().chain([&self.zoom]).all(|x| x.is_finite()) || self.zoom <= 0.0 {
            return None;
        }
        let coord = |v: [f64; 3], max: f64| v.map(|x| x.clamp(-max, max));
        // `v` shortened, in its own direction, until no component is past `max`
        let shorten = |v: [f64; 3], max: f64| {
            let big = v.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
            if big > max { v.map(|x| x * (max / big)) } else { v }
        };
        let (mut eye, mut poi) = (self.eye, self.poi);
        if eye.iter().chain(&poi).any(|x| x.abs() > MAX_VIEW_COORD) {
            // Half the offset: the difference of two huge numbers need not be finite.
            let [ex, ey, ez] = eye;
            let [px, py, pz] = poi;
            let off = shorten([ex / 2.0 - px / 2.0, ey / 2.0 - py / 2.0, ez / 2.0 - pz / 2.0], MAX_VIEW_COORD / 4.0);
            poi = coord(poi, MAX_VIEW_COORD / 2.0);
            let [px, py, pz] = poi;
            let [ox, oy, oz] = off;
            eye = coord([px + 2.0 * ox, py + 2.0 * oy, pz + 2.0 * oz], MAX_VIEW_COORD);
        }
        let down = coord(shorten(self.down, MAX_VIEW_COORD), MAX_VIEW_COORD);
        let zoom = self.zoom.min(if self.ortho { MAX_ORTHO_SCALE } else { MAX_VIEW_CAM });
        Some(ViewCam { eye, poi, down, zoom, ortho: self.ortho })
    }
}

/// Default camera of a view for a `w`×`h` comp.
pub fn default_view_cam(v: View3D, w: f64, h: f64) -> ViewCam {
    let c = vec3(w / 2.0, h / 2.0, 0.0);
    let zoom = effectcraft_geom::default_camera_zoom(w);
    let far = 10_000.0;
    let ortho = |fwd: Vec3, down: Vec3| ViewCam { eye: arr(c - fwd * far), poi: arr(c), down: arr(down), zoom: 0.5, ortho: true };
    let custom = |yaw: f64, pitch: f64| {
        // Orbit the default camera around the comp centre (yaw about y, then pitch).
        let off = Mat4::rotate_y(yaw).apply_vec(Mat4::rotate_x(pitch).apply_vec(vec3(0.0, 0.0, -zoom * 1.6)));
        ViewCam { eye: arr(c + off), poi: arr(c), down: [0.0, 1.0, 0.0], zoom, ortho: false }
    };
    match v {
        View3D::ActiveCamera | View3D::Front => ortho(vec3(0.0, 0.0, 1.0), vec3(0.0, 1.0, 0.0)),
        View3D::Back => ortho(vec3(0.0, 0.0, -1.0), vec3(0.0, 1.0, 0.0)),
        View3D::Left => ortho(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)),
        View3D::Right => ortho(vec3(-1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)),
        View3D::Top => ortho(vec3(0.0, 1.0, 0.0), vec3(0.0, 0.0, -1.0)),
        View3D::Bottom => ortho(vec3(0.0, -1.0, 0.0), vec3(0.0, 0.0, 1.0)),
        // Custom views look down at the comp from above-left, above and above-right.
        View3D::Custom1 => custom(30.0, -20.0),
        View3D::Custom2 => custom(0.0, -35.0),
        View3D::Custom3 => custom(-30.0, -20.0),
        View3D::Default => ViewCam { eye: arr(vec3(w / 2.0, h / 2.0, -zoom)), poi: arr(c), down: [0.0, 1.0, 0.0], zoom, ortho: false },
    }
}

pub fn arr(v: Vec3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

/// Per-comp 3D view state of the viewer (current view + edited view cameras).
///
/// The panes of View ▸ Switch View Layout are layout positions: 0 top-left, 1 top-right,
/// 2 bottom-left and 3 bottom-right (2 views show positions 0 and 3, 4 views all of them, 1 view
/// the active one). The active position's view is `current`, so every command that acts on the
/// current 3D view acts on the active pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Views3D {
    /// The view of the active position.
    pub current: View3D,
    /// The view before the last switch (View ▸ Switch to Last 3D View).
    #[serde(default)]
    pub last: View3D,
    /// Edited view cameras (views not present use their defaults).
    #[serde(default)]
    pub cams: BTreeMap<View3D, ViewCam>,
    /// The stored views of positions 0 to 3; positions not present show their default
    /// ([`Views3D::DEFAULT_PANES`]). The active position shows `current` instead.
    #[serde(default)]
    pub panes: Vec<View3D>,
    /// Camera layers picked by name in a 3D View menu, by layout position: a position whose view
    /// is Active Camera looks through its camera layer instead of the comp's topmost active
    /// camera. Positions not present use the active camera.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cameras: BTreeMap<usize, LayerId>,
    /// The layout position `current` belongs to (states saved without it: [`Views3D::HOME`]).
    #[serde(default = "Views3D::home")]
    pub active: u8,
}

/// One row of a 3D View menu: a view, and for the rows of the comp's camera layers that layer
/// (with its name).
#[derive(Clone, Debug, PartialEq)]
pub struct ViewChoice {
    pub view: View3D,
    pub camera: Option<(LayerId, String)>,
}

/// The rows of a 3D View menu for `comp`: Active Camera, then every camera layer of the comp by
/// name (top of the stack first), then the other views. The order is this app's choice.
pub fn view_choices(comp: &Comp) -> Vec<ViewChoice> {
    let mut rows = vec![ViewChoice { view: View3D::ActiveCamera, camera: None }];
    rows.extend(comp.layers.iter().filter(|l| l.is_camera()).map(|l| ViewChoice { view: View3D::ActiveCamera, camera: Some((l.id, l.name.clone())) }));
    rows.extend(View3D::ALL.into_iter().filter(|v| *v != View3D::ActiveCamera).map(|view| ViewChoice { view, camera: None }));
    rows
}

impl Default for Views3D {
    fn default() -> Self {
        Views3D {
            current: View3D::default(),
            last: View3D::default(),
            cams: BTreeMap::new(),
            panes: Vec::new(),
            active: Self::home(),
            cameras: BTreeMap::new(),
        }
    }
}

impl Views3D {
    /// Views the positions start with: Top, Front and Right beside the Active Camera, which is
    /// the bottom-right (main) pane.
    pub const DEFAULT_PANES: [View3D; 4] = [View3D::Top, View3D::Front, View3D::Right, View3D::ActiveCamera];
    /// The position that is active by default: the bottom-right pane, the main view of a 2- or
    /// 4-view layout.
    pub const HOME: usize = 3;
    fn home() -> u8 {
        Self::HOME as u8
    }
    /// The stored view of position `pos` (the active position shows `current`, see [`Self::view_at`]).
    pub fn pane(&self, pos: usize) -> View3D {
        self.panes.get(pos).or_else(|| Self::DEFAULT_PANES.get(pos)).copied().unwrap_or_default()
    }
    /// Store the view of position `pos` (ignored past the fourth).
    pub fn set_pane(&mut self, pos: usize, v: View3D) {
        if pos >= Self::DEFAULT_PANES.len() {
            return;
        }
        while self.panes.len() <= pos {
            let next = Self::DEFAULT_PANES.get(self.panes.len()).copied().unwrap_or_default();
            self.panes.push(next);
        }
        if let Some(slot) = self.panes.get_mut(pos) {
            *slot = v;
        }
    }
    /// The active layout position (a stored value past the fourth counts as [`Self::HOME`]).
    pub fn active(&self) -> usize {
        match usize::from(self.active) {
            p if p < Self::DEFAULT_PANES.len() => p,
            _ => Self::HOME,
        }
    }
    /// The view shown at position `pos`: `current` at the active position.
    pub fn view_at(&self, pos: usize) -> View3D {
        if pos == self.active() { self.current } else { self.pane(pos) }
    }
    /// Choose the view of position `pos`. At the active position this switches `current`
    /// (and remembers the view it leaves for Switch to Last 3D View).
    pub fn set_view_at(&mut self, pos: usize, v: View3D) {
        if pos == self.active() {
            self.last = self.current;
            self.current = v;
        } else {
            self.set_pane(pos, v);
        }
    }
    /// Make position `pos` the active one; every position keeps its view (ignored past the fourth).
    pub fn activate(&mut self, pos: usize) {
        if pos >= Self::DEFAULT_PANES.len() || pos == self.active() {
            return;
        }
        self.set_pane(self.active(), self.current);
        self.current = self.pane(pos);
        self.active = pos as u8;
    }
    /// The positions a layout of `views` (1, 2 or 4) shows.
    pub fn shown(&self, views: u8) -> Vec<usize> {
        match views {
            0 | 1 => vec![self.active()],
            2 => vec![0, Self::HOME],
            _ => vec![0, 1, 2, 3],
        }
    }
    pub fn cam(&self, v: View3D, w: f64, h: f64) -> ViewCam {
        self.cams.get(&v).copied().unwrap_or_else(|| default_view_cam(v, w, h))
    }
    /// Pick the camera layer position `pos` looks through in its Active Camera view (`None` = the
    /// comp's active camera).
    pub fn pick_camera(&mut self, pos: usize, camera: Option<LayerId>) {
        match camera {
            Some(id) => self.cameras.insert(pos, id),
            None => self.cameras.remove(&pos),
        };
    }
    /// The camera layer position `pos` looks through while its view is Active Camera: the one
    /// picked by name when it is still a camera layer of `comp`, else the comp's active camera at
    /// `t`. `None` in the other views, and in a comp without a camera layer.
    pub fn through_camera<'a>(&self, comp: &'a Comp, t: Tick, pos: usize) -> Option<&'a Layer> {
        if self.view_at(pos) != View3D::ActiveCamera {
            return None;
        }
        self.picked_camera(comp, pos).or_else(|| comp.active_camera(t))
    }
    /// The camera layer picked by name for `pos`, if it is still a camera layer of `comp`.
    pub fn picked_camera<'a>(&self, comp: &'a Comp, pos: usize) -> Option<&'a Layer> {
        self.cameras.get(&pos).and_then(|id| comp.layer(*id)).filter(|l| l.is_camera())
    }
    /// Whether `choice` is the view position `pos` shows now.
    pub fn is_chosen(&self, comp: &Comp, pos: usize, choice: &ViewChoice) -> bool {
        if self.view_at(pos) != choice.view {
            return false;
        }
        let picked = self.picked_camera(comp, pos).map(|l| l.id);
        choice.view != View3D::ActiveCamera || picked == choice.camera.as_ref().map(|(id, _)| *id)
    }
    /// The name of the camera layer position `pos` looks through when it was picked by name.
    pub fn picked_camera_name<'a>(&self, comp: &'a Comp, pos: usize) -> Option<&'a str> {
        if self.view_at(pos) != View3D::ActiveCamera {
            return None;
        }
        self.picked_camera(comp, pos).map(|l| l.name.as_str())
    }
    /// The name of position `pos`'s view: the picked camera layer's name, else the view's English name.
    pub fn pane_label(&self, comp: &Comp, pos: usize) -> String {
        self.picked_camera_name(comp, pos).unwrap_or_else(|| self.view_at(pos).label()).to_string()
    }
    /// Camera override for rendering: None for the active camera view.
    pub fn override_camera(&self, w: f64, h: f64) -> Option<CameraState> {
        (self.current != View3D::ActiveCamera).then(|| self.cam(self.current, w, h).state())
    }
}

/// A camera as edited by the tools: position, point of interest, zoom (two-node form).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rig {
    pub eye: Vec3,
    pub poi: Vec3,
    pub zoom: f64,
    pub ortho: bool,
}

impl Rig {
    pub fn from_view(v: &ViewCam) -> Rig {
        Rig { eye: Vec3::from(v.eye), poi: Vec3::from(v.poi), zoom: v.zoom, ortho: v.ortho }
    }
    /// The camera this rig looks through (screen-down hint world Y, as the tools use).
    pub fn state(&self) -> CameraState {
        CameraState { view: basis_view(self.eye, self.poi - self.eye, vec3(0.0, 1.0, 0.0)), eye: self.eye, zoom: self.zoom, ortho: self.ortho, dof: None }
    }
    /// Returns the camera's forward, right and down unit vectors.
    fn frame(&self) -> (Vec3, Vec3, Vec3) {
        let s = self.state();
        (s.forward(), s.right(), s.down())
    }
    /// Every coordinate and the zoom are finite numbers (a tool step that would leave NaN or
    /// infinity behind is dropped instead of written into the camera).
    pub fn is_finite(&self) -> bool {
        [self.eye, self.poi].iter().all(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite()) && self.zoom.is_finite()
    }
    /// Orbit the eye around the point of interest: `yaw` about world Y, `pitch` about the
    /// camera's right axis (degrees). Pitch is limited short of straight up/down.
    pub fn orbit(&mut self, yaw: f64, pitch: f64) {
        if self.ortho {
            return;
        }
        let off = self.eye - self.poi;
        let dist = off.length().max(1e-6);
        let cur_pitch = (off.y / dist).clamp(-1.0, 1.0).asin().to_degrees();
        let new_pitch = (cur_pitch + pitch).clamp(-89.0, 89.0);
        let horiz = vec3(off.x, 0.0, off.z);
        let hl = horiz.length();
        let az = if hl > 1e-9 { off.x.atan2(-off.z).to_degrees() } else { 0.0 } + yaw;
        let (sp, cp) = new_pitch.to_radians().sin_cos();
        let (sa, ca) = az.to_radians().sin_cos();
        self.eye = self.poi + vec3(sa * cp, sp, -ca * cp) * dist;
    }
    /// Pan in the image plane by (`dx`, `dy`) comp pixels (as seen at the point of interest).
    pub fn pan(&mut self, dx: f64, dy: f64) {
        let (_, r, d) = self.frame();
        let k = if self.ortho { 1.0 / self.zoom.max(1e-9) } else { (self.poi - self.eye).length() / self.zoom.max(1e-9) };
        let delta = r * (-dx * k) + d * (-dy * k);
        self.eye += delta;
        self.poi += delta;
    }
    /// Dolly along the view direction by `amount` pixels (positive = towards the POI). With
    /// `with_poi` the point of interest travels too (camera layers: Track Z); otherwise the
    /// eye stops short of the POI. Orthographic views scale instead.
    pub fn dolly(&mut self, amount: f64, with_poi: bool) {
        if self.ortho {
            self.zoom = (self.zoom * (amount / 500.0).exp()).clamp(0.01, 100.0);
            return;
        }
        let (f, _, _) = self.frame();
        if with_poi {
            self.eye += f * amount;
            self.poi += f * amount;
        } else {
            let dist = (self.poi - self.eye).length();
            let d = amount.min((dist - 1.0).max(0.0));
            self.eye += f * d;
        }
    }
    /// Orbit Around Cursor / Orbit Around Scene: turn the whole camera (eye and point of
    /// interest together) about `pivot`: `yaw` about world Y, `pitch` about the camera's
    /// horizontal right axis (degrees, same senses as [`Rig::orbit`]). The pivot keeps its place
    /// on screen and both distances to it; the view is limited short of straight up/down.
    pub fn orbit_about(&mut self, pivot: Vec3, yaw: f64, pitch: f64) {
        if self.ortho || !(pivot.x.is_finite() && pivot.y.is_finite() && pivot.z.is_finite()) {
            return;
        }
        let off = self.eye - self.poi;
        let dist = off.length();
        if !(dist.is_finite() && dist > 1e-9) {
            return;
        }
        let cur = (off.y / dist).clamp(-1.0, 1.0).asin().to_degrees();
        let pitch = (cur + pitch).clamp(-89.0, 89.0) - cur;
        let up = vec3(0.0, 1.0, 0.0);
        let horiz = vec3(off.x, 0.0, off.z);
        // Rotating about (horizontal offset × up) raises the eye's offset, as `orbit` does.
        let axis = if horiz.length() > 1e-9 { horiz.normalize().cross(up).normalize() } else { self.frame().1 };
        let turn = |v: Vec3| rotate_about(rotate_about(v, axis, pitch), up, -yaw);
        self.eye = pivot + turn(self.eye - pivot);
        self.poi = pivot + turn(self.poi - pivot);
    }
    /// Pan Under Cursor: move the camera in its image plane so the world point `at` (the point
    /// under the cursor) follows the drag of (`dx`, `dy`) comp pixels. Falls back to [`Rig::pan`]
    /// (the point of interest's depth) when `at` is not in front of the camera.
    pub fn pan_at(&mut self, dx: f64, dy: f64, at: Vec3) {
        let (f, r, d) = self.frame();
        let depth = (at - self.eye).dot(f);
        if self.ortho || !(depth.is_finite() && depth > 1e-6) {
            self.pan(dx, dy);
            return;
        }
        let k = depth / self.zoom.max(1e-9);
        let delta = r * (-dx * k) + d * (-dy * k);
        self.eye += delta;
        self.poi += delta;
    }
    /// Dolly Towards Cursor (`stop_short` false) / Dolly to Cursor (`stop_short` true): move the
    /// camera (eye and point of interest together, so its aim is kept) by `amount` pixels along
    /// the line from the eye through `target`, the point under the cursor, which therefore keeps
    /// its place on screen. Dolly to Cursor stops 1 px short of the target instead of passing it.
    /// Orthographic views scale, as [`Rig::dolly`].
    pub fn dolly_towards(&mut self, amount: f64, target: Vec3, stop_short: bool) {
        if self.ortho {
            self.dolly(amount, false);
            return;
        }
        let to = target - self.eye;
        let dist = to.length();
        if !(dist.is_finite() && dist > 1e-9) {
            // The eye sits on the target: nothing to approach (Towards Cursor goes straight on).
            if !stop_short {
                self.dolly(amount, true);
            }
            return;
        }
        // Once Dolly Towards Cursor has passed the point, the line through it still runs the same
        // way: keep moving along the view, never back towards the point.
        let dir = to / dist;
        let dir = if !stop_short && dir.dot(self.frame().0) < 0.0 { -dir } else { dir };
        let d = if stop_short { amount.min((dist - 1.0).max(0.0)) } else { amount };
        self.eye += dir * d;
        self.poi += dir * d;
    }
}

/// `v` turned by `deg` degrees about the unit `axis` (right-handed, Rodrigues).
fn rotate_about(v: Vec3, axis: Vec3, deg: f64) -> Vec3 {
    let (s, c) = deg.to_radians().sin_cos();
    v * c + axis.cross(v) * s + axis * (axis.dot(v) * (1.0 - c))
}

/// The ray through comp pixel `px` of a `w`×`h` comp seen by `cam`: origin and direction. The
/// direction's component along the view axis is 1, so `origin + dir * z` is the ray's point at
/// view depth `z` (perspective and orthographic alike).
pub fn pixel_ray(cam: &CameraState, w: f64, h: f64, px: [f64; 2]) -> (Vec3, Vec3) {
    let zoom = if cam.zoom.is_finite() && cam.zoom.abs() > 1e-9 { cam.zoom } else { 1e-9 };
    let (x, y) = ((px[0] - w * 0.5) / zoom, (px[1] - h * 0.5) / zoom);
    let (f, r, d) = (cam.forward(), cam.right(), cam.down());
    if cam.ortho { (cam.eye + r * x + d * y, f) } else { (cam.eye, r * x + d * y + f) }
}

/// The world point under comp pixel `px`: the nearest place the ray hits one of `quads` (planar
/// layer rectangles, four corners in order), else the ray's point at the view depth of
/// `fallback` (the point of interest), else `fallback` itself.
pub fn point_under(cam: &CameraState, w: f64, h: f64, px: [f64; 2], quads: &[[Vec3; 4]], fallback: Vec3) -> Vec3 {
    let (o, dir) = pixel_ray(cam, w, h, px);
    let finite = |v: Vec3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
    let mut best: Option<f64> = None;
    for q in quads {
        let n = (q[1] - q[0]).cross(q[3] - q[0]);
        let den = n.dot(dir);
        if !(den.is_finite() && den.abs() > 1e-12) {
            continue;
        }
        let t = n.dot(q[0] - o) / den;
        if !(t.is_finite() && t > 1e-6) || best.is_some_and(|b| b <= t) {
            continue;
        }
        // (a perspective camera sees nothing nearer than its near plane: such a layer is not under
        // the cursor; `t` is the view depth, as the direction's part along the view is 1)
        if !cam.ortho && t < NEAR {
            continue;
        }
        let hit = o + dir * t;
        let side = |i: usize| {
            let (a, b) = (q[i % 4], q[(i + 1) % 4]);
            (b - a).cross(hit - a).dot(n)
        };
        let s = [side(0), side(1), side(2), side(3)];
        if s.iter().all(|v| *v >= -1e-9) || s.iter().all(|v| *v <= 1e-9) {
            best = Some(t);
        }
    }
    let at_depth = || {
        let z = (fallback - o).dot(cam.forward());
        (z.is_finite() && z > 1e-6).then(|| o + dir * z)
    };
    best.map(|t| o + dir * t).or_else(at_depth).filter(|p| finite(*p)).unwrap_or(fallback)
}

/// The centre of the box around `points` (Orbit Around Scene's pivot); None without points.
pub fn bounds_center(points: &[Vec3]) -> Option<Vec3> {
    let first = *points.first()?;
    let (lo, hi) = points
        .iter()
        .fold((first, first), |(lo, hi), q| (vec3(lo.x.min(q.x), lo.y.min(q.y), lo.z.min(q.z)), vec3(hi.x.max(q.x), hi.y.max(q.y), hi.z.max(q.z))));
    let c = (lo + hi) * 0.5;
    (c.x.is_finite() && c.y.is_finite() && c.z.is_finite()).then_some(c)
}
