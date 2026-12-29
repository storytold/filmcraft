//! Insta360 file naming: recognising a 360 recording and its companions.
//!
//! An Insta360 camera writes one recording as several files sharing a timestamp and a counter:
//! the 360 video itself (`.insv`), the camera's second lens when it records the two fisheyes as
//! separate files (the `_00_` marker is the front lens, `_10_` the rear), and a low-resolution
//! sidecar (`.lrv`, marker `_11_`) that previews the whole recording. These are the names
//! FilmCraft reads them by; nothing here touches file contents, and no file is opened: a
//! companion that does not exist on disk is simply not there.

use std::path::{Path, PathBuf};

use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};

/// The marker of the front lens, and of the rear one: an Insta360 name carries a two-digit
/// stream marker between the timestamp and the counter.
const FRONT_LENS: &str = "00";
const REAR_LENS: &str = "10";
/// The marker the camera gives its low-resolution sidecar.
const SIDECAR_LENS: &str = "11";

/// Whether `name` (a file name or a path) names an Insta360 360 recording: the `.insv`
/// extension, whichever lens layout the camera wrote.
pub fn is_360(name: &str) -> bool {
    Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("insv"))
}

/// The pieces of an Insta360 file name: `VID_20260730_084643_00_004` is the prefix `VID`, the
/// middle `20260730_084643` (the camera's date and time), the two-digit stream marker `00` and
/// the counter `004`. `None` for a name that is not shaped like one: no marker, a marker that is
/// not two digits, or a counter that is not digits.
fn parts(stem: &str) -> Option<(&str, String, &str, &str)> {
    let mut segs = stem.split('_');
    let prefix = segs.next()?;
    let counter = segs.next_back()?;
    let marker = segs.next_back()?;
    let mid: Vec<&str> = segs.collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // the camera's own prefixes only: an ordinary file that happens to carry `_00_` is not a
    // recording, and pairing it would invent a lens the camera never wrote
    let insta360 = prefix.eq_ignore_ascii_case("VID") || prefix.eq_ignore_ascii_case("LRV");
    let mid = mid.join("_");
    (insta360 && !mid.is_empty() && marker.len() == 2 && digits(marker) && digits(counter)).then_some((prefix, mid, marker, counter))
}

/// Whether `name` (a file name or a path) is the front lens of a dual-fisheye recording: the
/// `_00_` marker. `false` for the rear lens, the sidecar, and a name that is not an Insta360
/// one. The fused layout the view reprojects through puts the front lens first.
pub fn is_front(name: &str) -> bool {
    Path::new(name).file_stem().and_then(|s| s.to_str()).and_then(parts).is_some_and(|(_, _, marker, _)| marker == FRONT_LENS)
}

/// The other lens of a dual-fisheye recording: the sibling file of the same recording carrying
/// the `_10_` marker where this one carries `_00_`, and the other way round. Pure — the caller
/// asks the file system whether the returned path exists. `None` for a name that is not an
/// Insta360 one, or whose lens has no partner marker.
pub fn lens_pair(path: &Path) -> Option<PathBuf> {
    let (prefix, mid, marker, counter) = parts(path.file_stem()?.to_str()?)?;
    let other = match marker {
        FRONT_LENS => REAR_LENS,
        REAR_LENS => FRONT_LENS,
        _ => return None,
    };
    let name = format!("{prefix}_{mid}_{other}_{counter}.{}", path.extension()?.to_str()?);
    Some(path.with_file_name(name))
}

/// The low-resolution sidecar that previews a recording: the camera's `.lrv` of the same date,
/// time and counter (`LRV_20260730_084643_11_004.lrv` for either lens of
/// `VID_20260730_084643_00_004.insv`). Pure — the caller asks the file system whether the
/// returned path exists. `None` for a name that is not an Insta360 one.
pub fn lrv_sidecar(path: &Path) -> Option<PathBuf> {
    let (_prefix, mid, _marker, counter) = parts(path.file_stem()?.to_str()?)?;
    let name = format!("LRV_{mid}_{SIDECAR_LENS}_{counter}.lrv");
    Some(path.with_file_name(name))
}

// ---- the view model: how a recording is reprojected (the item's interpretation)

/// How a 360 recording's dual fisheyes become one picture: a flat perspective view looking
/// out of the sphere, the sphere itself unwrapped (the recording's own 2:1 layout), or the
/// sphere wrapped onto a disc — the planet views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewMode {
    /// A perspective camera looking out of the sphere.
    #[default]
    Flat,
    /// The whole sphere unwrapped equirectangularly, filling the frame.
    Equirect,
    /// The sphere's top half wrapped onto a disc: the zenith at the centre, the horizon at
    /// the rim, the field of view the angle from the centre to the rim (the tiny planet).
    TinyPlanet,
    /// The whole sphere wrapped onto a disc: the zenith at the centre, the horizon at half
    /// the radius, the nadir at the rim (the crystal ball).
    CrystalBall,
}

impl ViewMode {
    /// The mode id the GPU shader's uniform carries (0 flat, 1 equirect, 2 tiny planet,
    /// 3 crystal ball) — [`crate::insta360`] and `fx.wgsl`'s `view_dir` agree on it.
    pub fn shader_id(self) -> u32 {
        match self {
            ViewMode::Flat => 0,
            ViewMode::Equirect => 1,
            ViewMode::TinyPlanet => 2,
            ViewMode::CrystalBall => 3,
        }
    }
}

/// The seam treatment a clip's stitch type asks of the live reproject — the display-side
/// mirror of the SDK's stitch algorithms: the SDK orders them template (fastest, the fixed
/// calibration match) through optical flow, dynamic stitching and AI stitching (best,
/// slowest), and the live warp mirrors that order by how wide the two lenses' overlap band
/// dissolves — the template the calibration overlap itself, each better stitch a wider,
/// softer dissolve of the seam ([`SeamMode::band`]). The serde names are the commands' and
/// the CLI's spellings, as the project crate's own stitch type's are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SeamMode {
    /// Template stitching: the fixed calibration match — the overlap band is the
    /// calibration overlap itself.
    #[default]
    Template,
    /// Optical flow stitching.
    OptFlow,
    /// Dynamic stitching.
    DynamicStitch,
    /// AI stitching — the SDK's best, so the widest dissolve here.
    AiStitch,
}

impl SeamMode {
    /// How many times the calibration overlap the seam's feather band is: the smoothstep
    /// runs over `[k·cos(max), −k·cos(max)]` of the ray's z, `k` this. The ladder is the
    /// SDK's own quality order (template fastest, AI best) read as the dissolve's width —
    /// a better stitch dissolves the seam further, never cuts it. The numbers are this
    /// port's proxy for the SDK's seam work, tunable here alone as the stabilization
    /// windows are.
    pub fn band(self) -> f32 {
        match self {
            Self::Template => 1.0,
            Self::OptFlow => 1.5,
            Self::DynamicStitch => 2.5,
            Self::AiStitch => 4.0,
        }
    }
}

/// One frame's view: a mode plus the camera pose aiming it. Angles are degrees: yaw turns the
/// camera right, pitch looks up, roll turns the horizon; `fov_deg` is the vertical field of
/// view of a Flat view, the planet views' centre-to-rim span (Equirect fills the sphere and
/// ignores it).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewPose {
    pub mode: ViewMode,
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
    pub fov_deg: f32,
    /// The equidistant projection's half-angle the lenses are calibrated through (the
    /// distortion control): the camera model's own ([`MODEL_CALIB`]) or the generic
    /// constant, clamped by the warp.
    #[serde(default = "default_max_angle")]
    pub max_angle_deg: f32,
    /// The canvas a Flat view is reprojected into, `0` in either half following the fused
    /// frame's own size.
    #[serde(default)]
    pub out_w: u32,
    #[serde(default)]
    pub out_h: u32,
    /// The stabilization correction: the reference orientation the clip's stabilization
    /// flags build from its gyro track, minus the live one — `C = S·q⁻¹` (a Hamilton
    /// `(w, x, y, z)` quaternion), applied as the outermost turn of the view, after the
    /// Euler pose ([`posed`]). `None` when no flag asks for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stab: Option<[f32; 4]>,
    /// The stabilization zoom (Studio's `SetGyroFilterRenderFovAdjust`): the correction
    /// `stab` rotates the view by swings the smooth reference still leaves at the frame
    /// edges, and the crop this factor asks for hides them — the source sample moves
    /// inward, never out past the lens circle. `u' = 0.5 + (u − 0.5)/zoom` narrows every
    /// pixel ray's cone about its centre before the mode branch. `1.0` — no crop —
    /// unless a stabilization caller sets it ([`Insta360Interpret::stab_zoom`]); a stored
    /// pose never carries one.
    #[serde(default = "default_zoom")]
    pub zoom: f32,
    /// The working image is an equirect panorama — a baked master — rather than the
    /// camera's fused dual-fisheye layout: the warp then samples it by the ray's own
    /// longitude and latitude (the inverse of [`equirect_ray`], the seam wrapping) instead
    /// of the equidistant circles. A Flat view over a baked master re-frames the picture
    /// through it.
    #[serde(default)]
    pub src_equirect: bool,
    /// The seam treatment the clip's stitch type asks of the live reproject ([`SeamMode`]):
    /// how wide the two lenses' overlap band dissolves. A stored pose never carries one
    /// beyond its default — the clip's bake settings answer through the interpretation's
    /// [`pose_at`](filmcraft_project::Insta360Interpret::pose_at).
    #[serde(default)]
    pub seam: SeamMode,
}

fn default_max_angle() -> f32 {
    MAX_ANGLE_DEG
}

fn default_zoom() -> f32 {
    1.0
}

/// The generic equidistant half-angle in degrees — the calibration a model the per-model
/// table ([`MODEL_CALIB`]) does not carry keeps — and the limits the warp clamps it to.
pub const MAX_ANGLE_DEG: f32 = 95.0;
pub const MAX_ANGLE_DEG_MIN: f32 = 50.0;
pub const MAX_ANGLE_DEG_MAX: f32 = 120.0;

/// The equidistant half-angle each Insta360 model's lenses are calibrated through, in degrees —
/// Studio's per-model lens calibration, reproduced clean-room from its compiled table: the
/// calibration-angle column of Studio's per-model profile table runs 91° (the first 360
/// cameras) to 100° (the newest) down the model list, and these are that column beside the
/// names the camera's metadata reports — the canonical model names, the EXIF spellings the
/// camera's own files carry included. The row-to-name pairing is Studio's own list order; a
/// model the table does not carry — the PanoClip lens accessory, a file whose metadata names
/// no camera — keeps [`MAX_ANGLE_DEG`].
pub const MODEL_CALIB: &[(&str, f32)] = &[
    ("Insta360 4K", 91.0),
    ("air", 92.0),
    ("Insta360 Ace", 92.0),
    ("Insta360 Ace Pro", 92.5),
    ("Insta360 Nano", 92.5),
    ("Insta360 Air", 92.5),
    ("Insta360 ONE", 92.5),
    ("Insta360 Lite", 92.8),
    ("Insta360 Nano S", 93.0),
    ("Insta360 One2", 93.0),
    ("Insta360 ONE X", 93.0),
    ("Insta360 EVO", 93.5),
    ("Insta360 Go", 93.5),
    ("Insta360 OneR", 93.5),
    ("Insta360 ONE R", 93.5),
    ("Insta360 ONE X2", 93.5),
    ("Insta360 ONE H", 93.5),
    ("Insta360 GO 2", 93.8),
    ("Insta360 OneRS", 94.0),
    ("Insta360 ONE RS", 94.0),
    ("Insta360 Sphere", 94.0),
    ("Insta360 X3", 94.0),
    ("Insta360 GO 3", 94.2),
    ("Insta360 PC", 94.5),
    ("Insta360 X4", 94.5),
    ("Insta360 DM", 95.0),
    ("Insta360 GO 3S", 95.0),
    ("Insta360 Ace Pro 2", 95.0),
    ("Insta360 X5", 95.0),
    ("Insta360 X4 Air", 95.0),
    ("Insta360 GO Ultra", 96.0),
    ("Insta360 DFP", 96.0),
    ("Insta360 GTR", 98.0),
    ("Antigravity A1", 100.0),
    ("Insta360 Antigravity A1", 100.0),
    ("Insta360 X6", 100.0),
    ("Insta360 Luna Ultra", 100.0),
    ("Insta360 Luna Pro", 100.0),
    ("Insta360 Ace Pro 3", 100.0),
];

/// The equidistant calibration half-angle the camera `camera` (a recording's metadata
/// `camera_type`) calibrates its lenses through, in degrees: the per-model table's entry for
/// the name, case aside, else [`MAX_ANGLE_DEG`] — a model the table does not carry.
pub fn model_max_angle(camera: &str) -> f32 {
    MODEL_CALIB.iter().find(|(name, _)| name.eq_ignore_ascii_case(camera)).map_or(MAX_ANGLE_DEG, |(_, angle)| *angle)
}

/// How much a dive case's water side narrows the live lens's field of view: the flat port
/// refracts with the water's index, magnifying the view by the classic underwater 4/3 — the
/// lens's half-angle scales by its reciprocal. This port's display-side proxy for the SDK's
/// per-accessory correction profile (the bake asks the stitcher for it the way Studio's
/// export does); tunable here alone, as the stabilization windows and the seam's band are.
pub const DIVE_CASE_FOV_SCALE: f32 = 0.75;

/// The field-of-view scale the recording's camera accessory asks of the live lens, by the
/// SDK's `CameraAccessoryType` raw value: a dive case's **water** side magnifies (the flat
/// port refracts through water — [`DIVE_CASE_FOV_SCALE`]); its air side, the lens guards and
/// the ND filters leave the geometry alone (the air side refracts through air, the guards
/// are flat glass, the filters only darken — the bake carries those), and so does everything
/// else, auto-detect and undetermined included.
pub fn accessory_fov_scale(raw: i32) -> f32 {
    match raw {
        // kWaterproof, kDiveCaseWater, kInvisibleDiveCaseWater, kOnex4AirDiveCaseWater
        1 | 8 | 10 | 20 => DIVE_CASE_FOV_SCALE,
        _ => 1.0,
    }
}

impl Default for ViewPose {
    fn default() -> Self {
        Self {
            mode: ViewMode::default(),
            yaw: 0.0,
            pitch: 0.0,
            roll: 0.0,
            fov_deg: 90.0,
            max_angle_deg: MAX_ANGLE_DEG,
            out_w: 0,
            out_h: 0,
            stab: None,
            zoom: 1.0,
            src_equirect: false,
            seam: SeamMode::default(),
        }
    }
}

/// A 360 recording's interpretation: the view its dual fisheyes are reprojected through.
/// Phase 4 replaces the single pose with keyframes over time; [`pose_at`](Insta360View::pose_at)
/// is the seam both sides go through meanwhile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Insta360View {
    pub pose: ViewPose,
}

impl Insta360View {
    /// The pose at media time `time`: the one static pose for now.
    pub fn pose_at(&self, _time: Tick) -> ViewPose {
        self.pose
    }
}

/// The equidistant projection's half-angle each fisheye covers: the lenses see 190° apiece
/// (95° either side of the lens axis) — the generic calibration, in radians, that a model
/// [`MODEL_CALIB`]'s table does not carry keeps.
pub const MAX_ANGLE: f32 = 95.0_f32.to_radians();

/// The sphere direction a Flat view's pixel looks along, camera space:
/// `normalize((2u−1)·tan_h, (1−2v)·tan_v, 1)` — `u`, `v` fractions across the frame (v down),
/// the vertical field of view `pose.fov_deg`, aspect `w / h`. Unit length, +Z out of the front
/// lens.
pub fn flat_ray(u: f32, v: f32, w: f32, h: f32, pose: &ViewPose) -> [f32; 3] {
    let tan_v = (0.5 * pose.fov_deg.to_radians()).tan();
    let tan_h = tan_v * (w / h);
    let x = (2.0 * u - 1.0) * tan_h;
    let y = (1.0 - 2.0 * v) * tan_v;
    let len = (x * x + y * y + 1.0).sqrt();
    [x / len, y / len, 1.0 / len]
}

/// The sphere direction an Equirect view's pixel shows: longitude `2π·(u − ¼)` — the front
/// lens at u ¼, the seam wrapping at the frame's edges — and latitude `90° − 180°·v`.
/// Unit length.
pub fn equirect_ray(u: f32, v: f32) -> [f32; 3] {
    let lon = std::f32::consts::TAU * (u - 0.25);
    let lat = (0.5 - v) * std::f32::consts::PI;
    let (sl, cl) = (lon.sin(), lon.cos());
    let (sp, cp) = (lat.sin(), lat.cos());
    [sl * cp, sp, cl * cp]
}

/// The sphere direction a planet view's pixel shows — the polar mapping of [`ViewMode::TinyPlanet`]
/// and [`ViewMode::CrystalBall`]: the pixel's distance from the canvas centre, in half-heights,
/// is the angle from the sphere's up axis, and its column the azimuth around it. The centre pixel
/// is the zenith `(0, 1, 0)`; the azimuth runs `2π·(u − ¼)`, the front lens at u ¼ as the
/// equirect's seam. The span from the centre to the rim is the field of view for a tiny planet
/// (90° puts the horizon exactly at the rim) and twice it for a crystal ball (90° wrapping the
/// whole sphere, nadir at the rim); pixels past the rim sample the rim's own angle. Unit length.
pub fn polar_ray(u: f32, v: f32, w: f32, h: f32, pose: &ViewPose) -> [f32; 3] {
    let rx = (2.0 * u - 1.0) * (w / h);
    let ry = 2.0 * v - 1.0;
    let r = (rx * rx + ry * ry).sqrt().min(1.0);
    let span = match pose.mode {
        ViewMode::CrystalBall => (2.0 * pose.fov_deg).min(180.0),
        _ => pose.fov_deg.min(180.0),
    };
    let theta = r * span.to_radians();
    let phi = std::f32::consts::TAU * (u - 0.25);
    let (st, ct) = (theta.sin(), theta.cos());
    let (sp, cp) = (phi.sin(), phi.cos());
    [st * sp, ct, st * cp]
}

/// Rotate a sphere direction by the pose — roll, then pitch, then yaw
/// (`R = Ry(yaw)·Rx(pitch)·Rz(roll)`, the same convention as the immersive viewer), and
/// last by the stabilization correction: the reference turn `C` is the outermost one, so
/// a ray the user aims is displayed where the stabilized reference would have it.
pub fn posed(dir: [f32; 3], pose: &ViewPose) -> [f32; 3] {
    let (y, p, r) = (pose.yaw.to_radians(), pose.pitch.to_radians(), pose.roll.to_radians());
    let (sr, cr) = (r.sin(), r.cos());
    let d = [dir[0] * cr - dir[1] * sr, dir[0] * sr + dir[1] * cr, dir[2]];
    let (sp, cp) = (p.sin(), p.cos());
    let d = [d[0], d[1] * cp + d[2] * sp, d[2] * cp - d[1] * sp];
    let (sy, cy) = (y.sin(), y.cos());
    let d = [d[0] * cy + d[2] * sy, d[1], d[2] * cy - d[0] * sy];
    match pose.stab {
        Some(q) => crate::gyro::quat_rotate_f32(q, d),
        None => d,
    }
}

/// The sphere direction a pixel looks along: the stabilization zoom's crop about the frame
/// centre (`u' = 0.5 + (u − 0.5)/zoom` — the crop that hides the shake the correction leaves
/// at the edges, applied before the mode branch so every projection pays it the same), the
/// mode's own ray, the pose rotation and the stabilization correction — the shared first half
/// of [`fused_uv`] and [`fused_uv_blend`].
fn pixel_ray(u: f32, v: f32, w: f32, h: f32, pose: &ViewPose) -> [f32; 3] {
    let u = 0.5 + (u - 0.5) / pose.zoom.max(1e-4);
    let v = 0.5 + (v - 0.5) / pose.zoom.max(1e-4);
    let dir = match pose.mode {
        ViewMode::Flat => flat_ray(u, v, w, h, pose),
        ViewMode::Equirect => equirect_ray(u, v),
        ViewMode::TinyPlanet | ViewMode::CrystalBall => polar_ray(u, v, w, h, pose),
    };
    posed(dir, pose)
}

/// The equidistant mapping of a ray into one lens's circle of the fused working image: the
/// front lens fills the frame's left circle and the rear the right one, both of radius
/// `h / 2` centred `(h/2, h/2)` and `(3h/2, h/2)`. The 190° lenses overlap at the seam, so
/// every ray lands inside a circle (a ray past its lens's calibration angle lands past the
/// circle — the caller's calibration, not the mapping's, decides that).
fn circle_uv(dir: &[f32; 3], front: bool, h: f32, pose: &ViewPose) -> (f32, f32) {
    let (cx, lx) = if front { (0.5 * h, dir[0]) } else { (1.5 * h, -dir[0]) };
    let theta = if front { dir[2] } else { -dir[2] };
    let max = pose.max_angle_deg.clamp(MAX_ANGLE_DEG_MIN, MAX_ANGLE_DEG_MAX).to_radians();
    let r = theta.clamp(-1.0, 1.0).acos() / max;
    let phi = lx.atan2(dir[1]);
    (cx + 0.5 * h * r * phi.sin(), 0.5 * h * (1.0 - r * phi.cos()))
}

/// The pixel an equirect source's own picture names for a ray: its longitude and latitude
/// (the inverse of [`equirect_ray`] — x = sin(lon)·cos(lat), z = cos(lon)·cos(lat),
/// y = sin(lat)), the longitude wrapping at the seam as the ray's does.
fn equirect_uv(dir: &[f32; 3], w: f32, h: f32) -> (f32, f32) {
    let lon = dir[0].atan2(dir[2]);
    let lat = dir[1].clamp(-1.0, 1.0).asin();
    let u = (lon / std::f32::consts::TAU + 0.25).rem_euclid(1.0);
    let v = 0.5 - lat / std::f32::consts::PI;
    (u * w, v * h)
}

/// Where a reprojected frame's pixel samples its source picture.
///
/// The pixel at `(u, v)` (fractions across the source frame, v down) traces its ray through
/// `pose` onto the sphere. On a fused dual-fisheye working image — the camera's own layout —
/// it then lands in the lens that sees it: the front lens fills the frame's left circle and
/// the rear the right one; the 190° lenses overlap at the seam, so every ray lands inside a
/// circle. On an equirect panorama — a baked master, `pose.src_equirect` — the ray's own
/// longitude and latitude name the pixel instead, so a Flat view re-frames the picture. The
/// result is pixel coordinates for a bilinear sample of the source (`w × h`). Pure: the
/// caller does the sampling.
///
/// The hard lens switch this makes is the sharp seam; [`fused_uv_blend`] is the feathered
/// one the render samples through.
pub fn fused_uv(u: f32, v: f32, w: f32, h: f32, pose: &ViewPose) -> (f32, f32) {
    let dir = pixel_ray(u, v, w, h, pose);
    if pose.src_equirect {
        return equirect_uv(&dir, w, h);
    }
    // z >= 0 (within rounding at the seam): the front lens. The 190° lenses overlap by 5° at
    // the seam, so the epsilon costs nothing — without it, `cos(90°)` in f32 lands a hair
    // below zero and the exact side view would jump to the rear lens.
    let front = dir[2] >= -1e-6;
    circle_uv(&dir, front, h, pose)
}

/// The seam-feathered sampling pair: where each lens alone would put the pixel, and how
/// much of the picture is the front lens's.
///
/// The two 190° lenses overlap at the seam — the front lens alone sees a ray down to
/// `cos(180° − max)` of its axis, the rear alone takes it back over `cos(max)` — and
/// Insta360 Studio feathers the switch across that whole overlap instead of cutting at
/// `z = 0`: the front weight is 1 where the front lens alone sees the ray, 0 where the rear
/// alone does, and a smoothstep between, so neither lens's distorted outer ring ends the
/// picture on its own. An equirect source has no seam to feather: both pixels are the one
/// the ray names and the weight is 1. Pure: the caller does the sampling (mix the two
/// pixels by the weight, taking one alone at the weight's ends).
///
/// The band's width is the clip's stitch type's ([`SeamMode::band`]): the template the
/// calibration overlap itself, each better stitch a wider dissolve of the seam — the
/// display mirrors the choice the bake asks of the SDK's stitcher, so switching the type
/// changes the picture the monitor shows at once.
pub fn fused_uv_blend(u: f32, v: f32, w: f32, h: f32, pose: &ViewPose) -> ((f32, f32), (f32, f32), f32) {
    let dir = pixel_ray(u, v, w, h, pose);
    if pose.src_equirect {
        let q = equirect_uv(&dir, w, h);
        return (q, q, 1.0);
    }
    let front = circle_uv(&dir, true, h, pose);
    let rear = circle_uv(&dir, false, h, pose);
    // the overlap band, symmetric about the seam plane: the front lens alone at
    // `z >= −cos(max)`, the rear alone at `z <= cos(max)`, a smoothstep between — the
    // same curve WGSL's `smoothstep` is, so the GPU's seam matches this byte for byte.
    // The stitch type widens or narrows that band ([`SeamMode::band`]).
    let max = pose.max_angle_deg.clamp(MAX_ANGLE_DEG_MIN, MAX_ANGLE_DEG_MAX).to_radians();
    let e0 = max.cos() * pose.seam.band();
    let e1 = -e0;
    let t = ((dir[2] - e0) / (e1 - e0)).clamp(0.0, 1.0);
    (front, rear, t * t * (3.0 - 2.0 * t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_insv_is_a_360_recording() {
        assert!(is_360("VID_20260730_084643_00_004.insv"));
        assert!(is_360(r"C:\media\VID_20260730_084643_10_004.INSV"));
        assert!(!is_360("LRV_20260730_084643_11_004.lrv"));
        assert!(!is_360("clip.mp4"));
        assert!(!is_360("insv"));
    }

    #[test]
    fn the_front_lens_is_the_00_marker() {
        assert!(is_front(r"C:\media\VID_20260730_084643_00_004.insv"));
        assert!(!is_front(r"C:\media\VID_20260730_084643_10_004.insv"));
        assert!(!is_front("LRV_20260730_084643_11_004.lrv"));
        assert!(!is_front("clip.mp4"));
    }

    #[test]
    fn the_lenses_of_one_recording_pair() {
        let front = Path::new(r"C:\media\VID_20260730_084643_00_004.insv");
        assert_eq!(lens_pair(front).as_deref(), Some(Path::new(r"C:\media\VID_20260730_084643_10_004.insv")));
        let rear = Path::new(r"C:\media\VID_20260730_084643_10_004.insv");
        assert_eq!(lens_pair(rear).as_deref(), Some(Path::new(r"C:\media\VID_20260730_084643_00_004.insv")));
    }

    #[test]
    fn a_name_that_is_not_insta360_has_no_pair() {
        // an ordinary file carrying `_00_` is not a recording: no invented lens for it
        assert_eq!(lens_pair(Path::new("clip_00_004.mp4")), None);
        assert_eq!(lens_pair(Path::new("Scene 01.insv")), None);
        // the sidecar's own marker has no partner lens
        assert_eq!(lens_pair(Path::new("VID_20260730_084643_11_004.lrv")), None);
    }

    #[test]
    fn one_sidecar_previews_either_lens() {
        let front = Path::new(r"C:\media\VID_20260730_084643_00_004.insv");
        let rear = Path::new(r"C:\media\VID_20260730_084643_10_004.insv");
        let sidecar = Path::new(r"C:\media\LRV_20260730_084643_11_004.lrv");
        assert_eq!(lrv_sidecar(front).as_deref(), Some(sidecar));
        assert_eq!(lrv_sidecar(rear).as_deref(), Some(sidecar));
        assert_eq!(lrv_sidecar(Path::new("Scene 01.insv")), None);
    }

    // ---- the per-model lens calibration

    /// A model the table carries resolves to its angle — case aside, and through the EXIF
    /// spellings the camera's files carry — and a model it does not keeps the generic one.
    #[test]
    fn the_model_calibration_resolves_the_cameras() {
        assert_eq!(model_max_angle("Insta360 X3"), 94.0);
        assert_eq!(model_max_angle("Insta360 X4"), 94.5);
        assert_eq!(model_max_angle("insta360 x4"), 94.5, "the case is aside");
        assert_eq!(model_max_angle("Insta360 One2"), 93.0, "the ONE X's EXIF spelling");
        assert_eq!(model_max_angle("Insta360 ONE X"), 93.0);
        assert_eq!(model_max_angle("Insta360 GO 2"), 93.8);
        assert_eq!(model_max_angle("Antigravity A1"), 100.0);
        assert_eq!(model_max_angle("Insta360 X6"), 100.0);
        assert_eq!(model_max_angle("Insta360 PanoClip"), MAX_ANGLE_DEG, "a model the table does not carry");
        assert_eq!(model_max_angle(""), MAX_ANGLE_DEG);
        assert_eq!(model_max_angle("GoPro"), MAX_ANGLE_DEG);
        // every entry stays inside the warp's clamp
        for (name, angle) in MODEL_CALIB {
            assert!((*angle).clamp(MAX_ANGLE_DEG_MIN, MAX_ANGLE_DEG_MAX) == *angle, "{name}: {angle}");
        }
    }

    /// The accessory's glass bends the live lens's field of view: a dive case's water side
    /// magnifies (the flat port refracts through water), every other accessory leaves the
    /// geometry to the bake — the air side refracts through air, the guards are flat glass,
    /// the filters only darken.
    #[test]
    fn the_accessory_bends_the_live_field_of_view() {
        // the SDK's raw values, its order's own: the water-side dive cases
        for raw in [1, 8, 10, 20] {
            assert_eq!(accessory_fov_scale(raw), DIVE_CASE_FOV_SCALE, "raw {raw}");
            assert!(accessory_fov_scale(raw) > 0.0 && accessory_fov_scale(raw) < 1.0, "the water side narrows");
        }
        // the air-side cases, the guards, the filters, auto-detect and the rest: untouched
        for raw in [-1, 0, 2, 3, 4, 5, 6, 7, 9, 11, 12, 13, 14, 15, 16, 17, 18, 19, 21, 100, 7777] {
            assert_eq!(accessory_fov_scale(raw), 1.0, "raw {raw}");
        }
        // a scaled calibration stays inside the warp's clamp for every model the table carries
        for (_, angle) in MODEL_CALIB {
            assert!((*angle * DIVE_CASE_FOV_SCALE) > MAX_ANGLE_DEG_MIN, "{angle}");
        }
    }

    // The warp math on a fused 64×32 frame: the front circle is centred (16, 16) and the
    // rear one (48, 16), both radius 16.

    /// The default view — flat, 90° field, no pose — looks straight out of the front lens:
    /// the centre pixel samples the front circle's centre.
    #[test]
    fn the_default_view_looks_straight_at_the_front_lens() {
        let pose = ViewPose::default();
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pose);
        assert!((x - 16.0).abs() < 1e-3, "x = {x}");
        assert!((y - 16.0).abs() < 1e-3, "y = {y}");
    }

    /// Yaw turns right: the centre pixel now looks along +X — the seam, the front circle's
    /// right edge at 90°/95° of its radius — and a half-turn looks straight behind, into the
    /// rear circle's centre.
    #[test]
    fn yaw_turns_the_view_right() {
        let mut pose = ViewPose { yaw: 90.0, ..Default::default() };
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pose);
        assert!(x > 16.0 && x < 32.0, "x = {x}");
        assert!((y - 16.0).abs() < 1e-3, "y = {y}");
        pose.yaw = 180.0;
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pose);
        assert!((x - 48.0).abs() < 1e-3, "x = {x}");
        assert!((y - 16.0).abs() < 1e-3, "y = {y}");
    }

    /// Pitch looks up: the centre pixel samples above the front circle's centre, on its axis.
    #[test]
    fn pitch_looks_up() {
        let pose = ViewPose { pitch: 90.0, ..ViewPose::default() };
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pose);
        assert!((x - 16.0).abs() < 1e-3, "x = {x}");
        assert!(y < 16.0, "y = {y}");
    }

    /// Roll turns the horizon: a pixel right of centre samples above the circle's centre.
    #[test]
    fn roll_turns_the_horizon() {
        let pose = ViewPose { roll: 90.0, ..ViewPose::default() };
        let (x, y) = fused_uv(0.75, 0.5, 64.0, 32.0, &pose);
        assert!((x - 16.0).abs() < 1e-2, "x = {x}");
        assert!(y < 16.0, "y = {y}");
    }

    // ---- the stabilization correction: the outermost turn of the view

    /// The identity correction changes nothing: a pose carrying it poses exactly like the
    /// same pose without one.
    #[test]
    fn the_identity_correction_changes_nothing() {
        let bare = ViewPose { yaw: 30.0, pitch: -15.0, roll: 10.0, fov_deg: 110.0, ..Default::default() };
        let fixed = ViewPose { stab: Some([1.0, 0.0, 0.0, 0.0]), ..bare };
        for dir in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.3, -0.8, 0.5]] {
            let a = posed(dir, &bare);
            let b = posed(dir, &fixed);
            for i in 0..3 {
                assert!((a[i] - b[i]).abs() < 1e-6, "{dir:?}: {a:?} vs {b:?}");
            }
            let (x1, y1) = fused_uv(0.4, 0.6, 64.0, 32.0, &bare);
            let (x2, y2) = fused_uv(0.4, 0.6, 64.0, 32.0, &fixed);
            assert!((x1 - x2).abs() < 1e-4 && (y1 - y2).abs() < 1e-4, "({x1},{y1}) vs ({x2},{y2})");
        }
    }

    /// A quarter-turn about the view's own axis is the same roll by either name: the
    /// correction and the Euler angles turn the horizon together.
    #[test]
    fn a_roll_correction_is_the_same_roll() {
        let q = crate::gyro::quat_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2).map(|x| x as f32);
        let euler = ViewPose { roll: 90.0, ..Default::default() };
        let stab = ViewPose { stab: Some(q), ..Default::default() };
        for dir in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [-0.4, 0.9, 0.2]] {
            let a = posed(dir, &euler);
            let b = posed(dir, &stab);
            for i in 0..3 {
                assert!((a[i] - b[i]).abs() < 1e-5, "{dir:?}: {a:?} vs {b:?}");
            }
        }
    }

    /// The stabilization zoom narrows every pixel's ray about the frame centre: the centre
    /// pixel's own sample does not move at all, and an off-centre pixel's sample walks
    /// toward the lens circle's centre — the crop that hides the shake the correction
    /// leaves, in every mode's ray branch alike.
    #[test]
    fn the_stabilization_zoom_crops_toward_the_centre() {
        let bare = ViewPose::default();
        let (cx, cy) = fused_uv(0.5, 0.5, 64.0, 32.0, &bare);
        let (zx, zy) = fused_uv(0.5, 0.5, 64.0, 32.0, &ViewPose { zoom: 1.5, ..bare });
        assert!((cx - zx).abs() < 1e-6 && (cy - zy).abs() < 1e-6, "the centre moved: ({cx},{cy}) vs ({zx},{zy})");
        let dist = |(x, y): (f32, f32)| ((x - 0.5 * 32.0).powi(2) + (y - 0.5 * 32.0).powi(2)).sqrt();
        for (u, v) in [(0.3f32, 0.7f32), (0.8, 0.2), (0.45, 0.9)] {
            let plain = fused_uv(u, v, 64.0, 32.0, &bare);
            let zoomed = fused_uv(u, v, 64.0, 32.0, &ViewPose { zoom: 1.5, ..bare });
            assert!(dist(zoomed) < dist(plain), "({u},{v}): {zoomed:?} is no closer than {plain:?}");
        }
        // a zoom of 1.0 changes nothing
        let plain = fused_uv(0.3, 0.7, 64.0, 32.0, &bare);
        let one = fused_uv(0.3, 0.7, 64.0, 32.0, &ViewPose { zoom: 1.0, ..bare });
        assert!((plain.0 - one.0).abs() < 1e-6 && (plain.1 - one.1).abs() < 1e-6);
    }

    /// The correction is the outermost turn: `C·(pose·dir)`, not `pose·(C·dir)`. The
    /// pitch swings +Y to −Z; a correction about +Y applied last carries that to −X,
    /// while the other order would leave it at −Z.
    #[test]
    fn the_correction_comes_last() {
        let qy = crate::gyro::quat_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2).map(|x| x as f32);
        let pose = ViewPose { pitch: 90.0, stab: Some(qy), ..Default::default() };
        let d = posed([0.0, 1.0, 0.0], &pose);
        assert!((d[0] + 1.0).abs() < 1e-5 && d[1].abs() < 1e-5 && d[2].abs() < 1e-5, "{d:?}");
        let before = posed(crate::gyro::quat_rotate_f32(qy, [0.0, 1.0, 0.0]), &ViewPose { pitch: 90.0, ..Default::default() });
        assert!(before[0].abs() < 1e-5 && before[1].abs() < 1e-5 && (before[2] + 1.0).abs() < 1e-5, "{before:?}");
    }

    /// The equirectangular view wraps the sphere onto the frame: u ¼ is the front lens's
    /// centre, u ¾ the rear one's, and the frame's top is straight up.
    #[test]
    fn the_equirect_view_wraps_the_whole_sphere() {
        let pose = ViewPose { mode: ViewMode::Equirect, ..ViewPose::default() };
        let (x, y) = fused_uv(0.25, 0.5, 64.0, 32.0, &pose);
        assert!((x - 16.0).abs() < 1e-3 && (y - 16.0).abs() < 1e-3, "({x}, {y})");
        let (x, y) = fused_uv(0.75, 0.5, 64.0, 32.0, &pose);
        assert!((x - 48.0).abs() < 1e-3 && (y - 16.0).abs() < 1e-3, "({x}, {y})");
        let (x, y) = fused_uv(0.25, 0.0, 64.0, 32.0, &pose);
        assert!((x - 16.0).abs() < 1e-3, "x = {x}");
        assert!(y < 16.0, "y = {y}");
    }

    // ---- the baked master: an equirect source picture

    /// On an equirect source (a baked master) the view samples the picture by the ray's own
    /// longitude and latitude: the straight-ahead Flat view looks at u ¼ — the front lens's
    /// column of the picture — and the pose turns the panorama like any view.
    #[test]
    fn an_equirect_source_samples_by_longitude_and_latitude() {
        let pose = ViewPose { src_equirect: true, ..Default::default() };
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pose);
        assert!((x - 16.0).abs() < 1e-3 && (y - 16.0).abs() < 1e-3, "({x}, {y})");
        let yawed = ViewPose { yaw: 90.0, src_equirect: true, ..Default::default() };
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &yawed);
        assert!((x - 32.0).abs() < 1e-2 && (y - 16.0).abs() < 1e-2, "({x}, {y})");
        // pitched 60° the centre looks 60° up: the picture's latitude 60° — v 1/6 of the frame
        let pitched = ViewPose { pitch: 60.0, src_equirect: true, ..Default::default() };
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pitched);
        assert!((x - 16.0).abs() < 1e-2 && (y - 32.0 / 6.0).abs() < 1e-2, "({x}, {y})");
    }

    /// An equirect view over an equirect source is the picture itself: every pixel samples
    /// its own place.
    #[test]
    fn an_equirect_view_over_an_equirect_source_is_the_picture() {
        let pose = ViewPose { mode: ViewMode::Equirect, src_equirect: true, ..Default::default() };
        for i in 0..8 {
            for j in 0..4 {
                let (u, v) = ((i as f32 + 0.5) / 8.0, (j as f32 + 0.5) / 4.0);
                let (x, y) = fused_uv(u, v, 64.0, 32.0, &pose);
                assert!((x - u * 64.0).abs() < 1e-3 && (y - v * 32.0).abs() < 1e-3, "({x}, {y}) at ({u}, {v})");
            }
        }
    }

    // ---- the planet views: the polar mapping onto the sphere

    /// A planet view's centre pixel is the zenith: with no pose it looks straight up, which
    /// the front lens sees at 90° of its radius — on its axis, above its centre.
    #[test]
    fn the_planet_view_centre_is_the_zenith() {
        for mode in [ViewMode::TinyPlanet, ViewMode::CrystalBall] {
            let pose = ViewPose { mode, ..ViewPose::default() };
            let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pose);
            assert!((x - 16.0).abs() < 1e-3, "x = {x}");
            assert!(y < 16.0, "y = {y}");
        }
    }

    /// The pose turns the planet like any view: pitching up 90° carries the zenith behind
    /// the camera, and the centre pixel now samples the rear lens's centre.
    #[test]
    fn pitch_tilts_the_planet() {
        let pose = ViewPose { mode: ViewMode::TinyPlanet, pitch: 90.0, ..ViewPose::default() };
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pose);
        assert!((x - 48.0).abs() < 1e-3, "x = {x}");
        assert!((y - 16.0).abs() < 1e-3, "y = {y}");
    }

    /// A tiny planet's rim is its field of view from the zenith: on a 2:1 fused frame the
    /// pixel at u ¼ sits exactly one half-height left of centre — the rim at the front
    /// lens's azimuth — and at a 90° field that rim pixel is the equator point the front
    /// lens's axis sees, so the lens centre samples it.
    #[test]
    fn the_tiny_planet_rim_is_the_field_of_view() {
        let pose = ViewPose { mode: ViewMode::TinyPlanet, ..ViewPose::default() };
        let (x, y) = fused_uv(0.25, 0.5, 64.0, 32.0, &pose);
        assert!((x - 16.0).abs() < 1e-3, "x = {x}");
        assert!((y - 16.0).abs() < 1e-3, "y = {y}");
    }

    /// A crystal ball wraps the whole sphere: the same rim pixel wraps 180° to the nadir,
    /// which the front lens sees at 90° of its radius on the far side of its axis — below
    /// its centre, still inside the circle.
    #[test]
    fn the_crystal_ball_rim_is_the_nadir() {
        let pose = ViewPose { mode: ViewMode::CrystalBall, ..ViewPose::default() };
        let (x, y) = fused_uv(0.25, 0.5, 64.0, 32.0, &pose);
        assert!((x - 16.0).abs() < 1e-3, "x = {x}");
        assert!(y > 16.0 && y < 32.0, "y = {y}");
    }

    /// Every pixel of a planet view lands inside a lens circle too: the sphere's every
    /// direction is within 95° of one lens's axis, whatever the pose.
    #[test]
    fn every_ray_lands_inside_a_lens() {
        for mode in [ViewMode::Flat, ViewMode::Equirect, ViewMode::TinyPlanet, ViewMode::CrystalBall] {
            for yaw in [0.0, 45.0, 90.0, 180.0, 270.0] {
                let pose = ViewPose { mode, yaw, pitch: 20.0, roll: 10.0, fov_deg: 120.0, ..Default::default() };
                for i in 0..16 {
                    for j in 0..8 {
                        let (x, y) = fused_uv((i as f32 + 0.5) / 16.0, (j as f32 + 0.5) / 8.0, 64.0, 32.0, &pose);
                        assert!((0.0..64.0).contains(&x) && (0.0..32.0).contains(&y), "({x}, {y}) at yaw {yaw}");
                    }
                }
            }
        }
    }

    // ---- the seam's feather: the blend across the lenses' overlap

    /// A ray either lens alone sees takes that lens's own pixel at full weight — the
    /// feathered pair's ends are the hard switch's own pixels: straight ahead the front
    /// lens's centre at 1, straight behind the rear one's at 0.
    #[test]
    fn the_blend_takes_one_lens_along_either_side() {
        let front = ViewPose::default();
        let ((fx, fy), (_rx, _ry), t) = fused_uv_blend(0.5, 0.5, 64.0, 32.0, &front);
        assert!(t > 0.999, "t = {t}");
        let (hx, hy) = fused_uv(0.5, 0.5, 64.0, 32.0, &front);
        assert!((fx - hx).abs() < 1e-4 && (fy - hy).abs() < 1e-4, "({fx},{fy}) vs ({hx},{hy})");
        let behind = ViewPose { yaw: 180.0, ..Default::default() };
        let ((_fx, _fy), (rx, ry), t) = fused_uv_blend(0.5, 0.5, 64.0, 32.0, &behind);
        assert!(t < 0.001, "t = {t}");
        let (hx, hy) = fused_uv(0.5, 0.5, 64.0, 32.0, &behind);
        assert!((rx - hx).abs() < 1e-4 && (ry - hy).abs() < 1e-4, "({rx},{ry}) vs ({hx},{hy})");
    }

    /// The seam itself carries half of each lens: a ray on the seam plane takes weight 0.5,
    /// and both lenses' own pixels sit in their circle's rim band (90° of the 94°
    /// calibration) — the two samples the feather mixes.
    #[test]
    fn the_seam_carries_half_of_each_lens() {
        let pose = ViewPose { yaw: 90.0, ..Default::default() };
        let ((fx, fy), (rx, ry), t) = fused_uv_blend(0.5, 0.5, 64.0, 32.0, &pose);
        assert!((t - 0.5).abs() < 0.02, "t = {t}");
        // the front circle is centred (16, 16), the rear one (48, 16), both radius 16.
        let in_rim_band = |(x, y, cx): (f32, f32, f32)| {
            let r = ((x - cx).powi(2) + (y - 16.0).powi(2)).sqrt() / 16.0;
            (0.8..1.0).contains(&r)
        };
        assert!(in_rim_band((fx, fy, 16.0)), "front ({fx},{fy})");
        assert!(in_rim_band((rx, ry, 48.0)), "rear ({rx},{ry})");
    }

    /// The weight feathers across the whole overlap and nowhere else: with the X3's 94°
    /// calibration the band is ±4° about the seam, so a yaw sweep is front-alone at 80°,
    /// rear-alone at 100°, and walks monotonically down through the middle.
    #[test]
    fn the_weight_feathers_across_the_overlap() {
        let weight_at = |yaw: f32| {
            let pose = ViewPose { yaw, ..Default::default() };
            fused_uv_blend(0.5, 0.5, 64.0, 32.0, &pose).2
        };
        assert!(weight_at(80.0) > 0.999, "80°: {}", weight_at(80.0));
        assert!(weight_at(100.0) < 0.001, "100°: {}", weight_at(100.0));
        let mut prev = 1.0f32;
        for i in 82..=98 {
            let w = weight_at(i as f32);
            assert!(w <= prev + 1e-6, "yaw {i}: {w} after {prev}");
            prev = w;
        }
        let mid = weight_at(90.0);
        assert!((0.3..0.7).contains(&mid), "the seam's own weight: {mid}");
    }

    /// The stitch type widens the seam's dissolve: a ray the template leaves to one lens
    /// alone gains the other lens's picture as the stitch gets better — toward an even
    /// mix, never past it, on either side of the seam plane. The live picture answers the
    /// type's switch at once, as the bake answers it.
    #[test]
    fn the_stitch_type_widens_the_seams_dissolve() {
        let weight_at = |yaw: f32, seam: SeamMode| {
            let pose = ViewPose { yaw, seam, ..Default::default() };
            fused_uv_blend(0.5, 0.5, 64.0, 32.0, &pose).2
        };
        let ladder = [SeamMode::Template, SeamMode::OptFlow, SeamMode::DynamicStitch, SeamMode::AiStitch];
        // the frame centre's own rays at 85°/95°: the central ray's z is cos(yaw), so
        // these sit on either side of the template band's edges (±5° at the 95° default
        // calibration) — rays the template itself leaves to one lens alone.
        let front_side = |seam: SeamMode| weight_at(85.0, seam);
        let rear_side = |seam: SeamMode| weight_at(95.0, seam);
        assert!(front_side(SeamMode::Template) > 0.999, "the template's own edge: {}", front_side(SeamMode::Template));
        assert!(rear_side(SeamMode::Template) < 0.001, "the template's own edge: {}", rear_side(SeamMode::Template));
        // the template itself is the edge the assertions above pin; the better stitches
        // dissolve strictly further, each one, on both sides
        let better = [SeamMode::OptFlow, SeamMode::DynamicStitch, SeamMode::AiStitch];
        let mut prev = front_side(SeamMode::Template);
        for seam in better {
            let w = front_side(seam);
            assert!(w < prev - 1e-3 && w >= 0.5 - 1e-6, "{seam:?}: {w}");
            prev = w;
        }
        let mut prev = rear_side(SeamMode::Template);
        for seam in better {
            let w = rear_side(seam);
            assert!(w > prev + 1e-3 && w <= 0.5 + 1e-6, "{seam:?}: {w}");
            prev = w;
        }
        // past every band the weight is the lens's own whatever the type
        for seam in ladder {
            assert!(weight_at(0.0, seam) > 0.999, "front pole, {seam:?}");
            assert!(weight_at(180.0, seam) < 0.001, "rear pole, {seam:?}");
        }
    }

    /// A stored pose's seam survives a round trip; a pose stored before the field keeps the
    /// template — the feather the calibration overlap gives it anyway.
    #[test]
    fn the_seam_mode_round_trips_and_defaults() {
        let pose = ViewPose { seam: SeamMode::AiStitch, ..Default::default() };
        let wire = serde_json::to_string(&pose).unwrap();
        assert!(wire.contains("\"aiStitch\""), "{wire}");
        let back: ViewPose = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.seam, SeamMode::AiStitch);
        let bare = wire.replace(",\"seam\":\"aiStitch\"", "");
        let old: ViewPose = serde_json::from_str(&bare).unwrap();
        assert_eq!(old.seam, SeamMode::Template);
    }

    /// An equirect source has no seam to feather: both pixels are the one the ray names —
    /// the picture's own — and the weight is the front lens's own.
    #[test]
    fn an_equirect_source_has_no_seam() {
        let pose = ViewPose { src_equirect: true, yaw: 90.0, ..Default::default() };
        let ((fx, fy), (rx, ry), t) = fused_uv_blend(0.5, 0.5, 64.0, 32.0, &pose);
        assert!(t > 0.999, "t = {t}");
        assert!((fx - rx).abs() < 1e-6 && (fy - ry).abs() < 1e-6, "({fx},{fy}) vs ({rx},{ry})");
        let (x, y) = fused_uv(0.5, 0.5, 64.0, 32.0, &pose);
        assert!((fx - x).abs() < 1e-4 && (fy - y).abs() < 1e-4, "({fx},{fy}) vs ({x},{y})");
    }
}
