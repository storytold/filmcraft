//! A 360 clip's own view: how its dual fisheyes are reprojected into the picture, with the
//! view's angles held as keyframable [`Param`]s so a clip can swing its view over time.
//!
//! The media-level interpretation ([`Insta360View`](filmcraft_media::insta360::Insta360View),
//! on the media item) stays the fallback: a clip holding none of this reprojects through its
//! media's, as [`Project::resolve_media`](crate::Project::resolve_media) resolves it. The
//! angles are clip time — `0` at the clip's first frame — so split, trim and speed changes
//! keep the keyframes where the clip put them.

use filmcraft_media::gyro::{GyroTrack, Quat, heading_basis, heading_of, pitch_of, quat_inv, quat_mul, quat_slerp, ref_from_angles, roll_of};
use filmcraft_media::insta360::{ViewMode, ViewPose};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};

use crate::keyframe::{Keyframe, Param, ParamValue};

/// Horizon Lock: the horizon held level while the view turns (the effect lands with the
/// stabilization phase; until then the setting is stored and shown).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HorizonLock {
    #[default]
    Off,
    /// Level to the full 360° of the turn.
    Lock360,
    /// Level within a 45° turn of the locked heading.
    Lock45,
}

/// The stabilization type of a 360 recording (FlowState and its modes). Stored from the
/// stabilization phase; until then the flags ride with the clip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StabMode {
    #[default]
    Standard,
    Advanced,
    Fpv,
    TiltRecovery,
    Jitter,
}

/// The stitch algorithm a clip's bake asks the SDK's stitcher for — the clip's own copy of
/// Studio's stitch-type choice. The names are the ones the commands and the CLI spell it by
/// ([`StitchType::parse`]/[`StitchType::name`]); the SDK's own enum lives in the mediasdk
/// crate, and the engine maps between them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StitchType {
    /// Template stitching: the fixed template match.
    Template,
    /// Optical flow (the SDK's own default).
    #[default]
    OptFlow,
    /// Dynamic stitching.
    DynamicStitch,
    /// AI stitching.
    AiStitch,
}

impl StitchType {
    /// The type a name spells; `None` for an unknown one.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "template" => Self::Template,
            "optFlow" => Self::OptFlow,
            "dynamicStitch" => Self::DynamicStitch,
            "aiStitch" => Self::AiStitch,
            _ => return None,
        })
    }

    /// The type as the commands and the CLI spell it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Template => "template",
            Self::OptFlow => "optFlow",
            Self::DynamicStitch => "dynamicStitch",
            Self::AiStitch => "aiStitch",
        }
    }

    /// The seam treatment the live reproject mirrors the type with — the display-side half
    /// of the same choice the bake asks of the SDK's stitcher, so switching the type
    /// changes the monitor's picture at once and the bake's at the next bake
    /// ([`filmcraft_media::insta360::SeamMode`]).
    pub fn seam_mode(self) -> filmcraft_media::insta360::SeamMode {
        use filmcraft_media::insta360::SeamMode;
        match self {
            Self::Template => SeamMode::Template,
            Self::OptFlow => SeamMode::OptFlow,
            Self::DynamicStitch => SeamMode::DynamicStitch,
            Self::AiStitch => SeamMode::AiStitch,
        }
    }
}

/// The limits a Flat view's field of view and pitch obey, degrees: the warp's own reach.
pub const FOV_MIN: f32 = 30.0;
pub const FOV_MAX: f32 = 150.0;
pub const PITCH_LIMIT: f32 = 89.0;

/// The stabilization smoothing windows in seconds (±): the angle-space boxcar mean of the
/// gyro track the FlowState modes' cascade references are built from (stage 1 of
/// [`GyroTrack::smoothed_cascade`]). Measured on a real 32 s walking recording (per-0.1 s
/// step std of the displayed reference — the e2e metric in engine's insta360 tests): the
/// raw track wobbles 4.97° with 32.8° steps; a ±0.4 s single boxcar left 3.57° — the sway
/// the user saw; ±2 s brought 2.19° and halved the pitch/roll excursion. But the residual
/// a boxcar leaves is not shake — it is the sub-0.25 Hz sway under the window's own zeros,
/// and only a wider window touches it: the measured ladder ran ±2 s → 2.06, ±3 s → 1.56,
/// ±4 s → 1.28, and the cascade over ±4 s (with the ±0.4 s residual stage) lands at 1.42,
/// the ≤1.5 target. A steady pan never lags (the boxcar of a ramp is the ramp); only its
/// onset softens — at ±4 s the reach-in is slower, which is the gliding look Studio's
/// FlowState has. FPV rides a looser one — drone footage keeps its motion, only the shake
/// comes out.
const STAB_WINDOW_S: f64 = 4.0;
const FPV_WINDOW_S: f64 = 5.0;
/// The cascade's second (narrow) window in seconds (±): Studio runs its stabilizer
/// aligned in stages — a wide one for the trajectory, a narrow one over its output for
/// the residual shake — and our single boxcar is one stage of that. The narrow window
/// keeps only the shake the wide one still passes, so the composite is smoother than
/// either window alone (|W·N| ≤ min(|W|, |N|) pointwise); ±0.4 s is the old single-stage
/// value re-purposed as the residual filter, and the measured target it serves is the
/// ≤1.5° std the real recording's cascade must reach (I360.28d).
const NARROW_WINDOW_S: f64 = 0.4;
/// Tilt Recovery: the seconds a tilt held off the first frame's takes to recover to it.
const TILT_RECOVERY_S: f64 = 2.0;
/// The pitch band (radians) a tilt counts as back at the anchor's within.
const TILT_BAND: f64 = 2.0_f64.to_radians();
/// Jitter restoration keeps this much of the correction — the rest of the shake rides
/// along, the recording's own average motion preserved (immersion).
const JITTER_KEEP: f64 = 0.5;
/// Horizon Lock 45°: the heading holds within this much of the anchor's, radians.
const LOCK45_SPAN: f64 = 45.0_f64.to_radians();
/// The stabilization zoom's reach (Studio's `SetGyroFilterRenderFovAdjust` hides the
/// residual shake behind a tightened render FOV): `zoom = 1 + GAIN·θ̃/fov`, θ̃ the
/// boxcar-smoothed correction magnitude the cascade leaves (degrees), so the crop buys
/// exactly the swing the correction still swings. Measured on the real 32 s walking
/// recording the cascade's θ̃ peaks around 7° against a 75° view — a ≈1.10 crop; the
/// gain stays at 1.0 and the clamp at 1.5, the zoom isolated here to be tuned alone.
const ZOOM_GAIN: f32 = 1.0;
const ZOOM_MAX: f32 = 1.5;

/// A 360 clip's interpretation: the view its dual fisheyes are reprojected through, the
/// angles as parameters (static or keyframed), plus the reorient base, the output size, the
/// lens calibration and the stabilization flags.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Insta360Interpret {
    /// Flat perspective view, or the sphere unwrapped equirectangularly.
    #[serde(default)]
    pub mode: ViewMode,
    /// The view's yaw (pan), pitch (tilt) and roll, degrees, keyframable.
    pub yaw: Param,
    pub pitch: Param,
    pub roll: Param,
    /// The Flat view's vertical field of view, degrees, keyframable.
    pub fov: Param,
    /// Reorient: a base rotation added to the keyed angles — turning the recording's own
    /// axes so a keyframed swing stays relative to it. Keyframes never overwrite it.
    #[serde(default)]
    pub reorient_yaw: f32,
    #[serde(default)]
    pub reorient_pitch: f32,
    #[serde(default)]
    pub reorient_roll: f32,
    /// Horizon Lock (stored; the effect lands with stabilization).
    #[serde(default)]
    pub horizon_lock: HorizonLock,
    /// The Flat view's output size in pixels; `0` in either half follows the fused frame's.
    #[serde(default)]
    pub out_w: u32,
    #[serde(default)]
    pub out_h: u32,
    /// The lens calibration's equidistant half-angle, degrees (the distortion control):
    /// the camera model's own — a clip's view is seeded with its recording's
    /// ([`filmcraft_media::insta360::MODEL_CALIB`]) — else the generic constant.
    #[serde(default = "default_max_angle")]
    pub calib_max_angle_deg: f32,
    /// FlowState Stabilization.
    #[serde(default)]
    pub flowstate: bool,
    #[serde(default)]
    pub stab_mode: StabMode,
    /// Direction Lock (implies FlowState).
    #[serde(default)]
    pub direction_lock: bool,
    /// The bake-time picture settings the clip's «Bake 360…» writes through the SDK's
    /// stitcher — Studio's export panel's settings, per clip.
    #[serde(default)]
    pub bake: BakeSettings,
}

/// The bake-time picture settings a clip carries: what «Bake 360…» writes through the
/// SDK's stitcher when it bakes the clip — the stitch type, the Color suite, ColorPlus,
/// the flicker and fringe corrections and the camera accessory the recording wore. Every
/// slider is neutral at its default, so a clip that never touches the bake bakes the
/// picture the SDK would give it anyway.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BakeSettings {
    /// The stitch algorithm the bake asks for.
    #[serde(default)]
    pub stitch_type: StitchType,
    // The Color suite's eleven sliders, Studio's own: each `[-100, 100]` neutral at 0
    // (Definition takes `[0, 100]`), the SDK's picture untouched at the neutral value.
    #[serde(default)]
    pub exposure: i32,
    #[serde(default)]
    pub highlights: i32,
    #[serde(default)]
    pub shadows: i32,
    #[serde(default)]
    pub contrast: i32,
    #[serde(default)]
    pub brightness: i32,
    #[serde(default)]
    pub blackpoint: i32,
    #[serde(default)]
    pub saturation: i32,
    #[serde(default)]
    pub vibrance: i32,
    #[serde(default)]
    pub warmth: i32,
    #[serde(default)]
    pub tint: i32,
    #[serde(default)]
    pub definition: i32,
    /// ColorPlus on, and the strength its enable carries (the SDK's enable takes one).
    #[serde(default)]
    pub color_plus: bool,
    #[serde(default = "default_color_plus_strength")]
    pub color_plus_strength: f32,
    /// Deflicker: the inter-lens exposure flicker's correction.
    #[serde(default)]
    pub deflicker: bool,
    /// Defringe: the seam's colour fringe.
    #[serde(default)]
    pub defringe: bool,
    /// The camera accessory the recording wore — a `CameraAccessoryType` raw value (the
    /// SDK's enum, non-contiguous: auto-detect is -1, the bare camera 0, undetermined 100).
    #[serde(default = "default_accessory")]
    pub accessory: i32,
}

fn default_max_angle() -> f32 {
    filmcraft_media::insta360::MAX_ANGLE_DEG
}

fn default_color_plus_strength() -> f32 {
    1.0
}

fn default_accessory() -> i32 {
    -1 // CameraAccessoryType::AutoDetect — the SDK reads the file's own metadata.
}

impl Default for BakeSettings {
    fn default() -> Self {
        Self {
            stitch_type: StitchType::default(),
            exposure: 0,
            highlights: 0,
            shadows: 0,
            contrast: 0,
            brightness: 0,
            blackpoint: 0,
            saturation: 0,
            vibrance: 0,
            warmth: 0,
            tint: 0,
            definition: 0,
            color_plus: false,
            color_plus_strength: 1.0,
            deflicker: false,
            defringe: false,
            accessory: -1,
        }
    }
}

impl Default for Insta360Interpret {
    fn default() -> Self {
        Self {
            mode: ViewMode::default(),
            yaw: Param::new(ParamValue::Float(0.0)),
            pitch: Param::new(ParamValue::Float(0.0)),
            roll: Param::new(ParamValue::Float(0.0)),
            fov: Param::new(ParamValue::Float(90.0)),
            reorient_yaw: 0.0,
            reorient_pitch: 0.0,
            reorient_roll: 0.0,
            horizon_lock: HorizonLock::default(),
            out_w: 0,
            out_h: 0,
            calib_max_angle_deg: filmcraft_media::insta360::MAX_ANGLE_DEG,
            flowstate: false,
            stab_mode: StabMode::default(),
            direction_lock: false,
            bake: BakeSettings::default(),
        }
    }
}

impl Insta360Interpret {
    /// The view at clip time `t` (`0` at the clip's first frame): the keyed angles plus the
    /// reorient base, clamped to the warp's reach, with the clip's output size and lens
    /// calibration.
    pub fn pose_at(&self, t: Tick) -> ViewPose {
        ViewPose {
            mode: self.mode,
            yaw: self.yaw.f64_at(t) as f32 + self.reorient_yaw,
            pitch: (self.pitch.f64_at(t) as f32 + self.reorient_pitch).clamp(-PITCH_LIMIT, PITCH_LIMIT),
            roll: self.roll.f64_at(t) as f32 + self.reorient_roll,
            fov_deg: (self.fov.f64_at(t) as f32).clamp(FOV_MIN, FOV_MAX),
            // the clip's accessory bends the live lens too — a dive case's water side
            // magnifies the view, as the bake asks the SDK's stitcher at the next bake
            max_angle_deg: self.calib_max_angle_deg * filmcraft_media::insta360::accessory_fov_scale(self.bake.accessory),
            out_w: self.out_w,
            out_h: self.out_h,
            // the stabilization correction is a separate query — `stab_correction` rides the
            // pose in from the caller, which owns the media's gyro track; the zoom
            // (`stab_zoom`) arrives the same way
            stab: None,
            zoom: 1.0,
            // the source's layout is the media's (a baked master is an equirect picture
            // whatever the clip's view asks of it); the renderer inherits it onto the pose
            src_equirect: false,
            // the clip's stitch type dissolves the live seam too — the display answers the
            // Bake panel's type switch at once, as the bake answers it at the next bake
            seam: self.bake.stitch_type.seam_mode(),
        }
    }

    /// Whether any view angle is keyed over time.
    pub fn is_animated(&self) -> bool {
        self.yaw.is_animated() || self.pitch.is_animated() || self.roll.is_animated() || self.fov.is_animated()
    }

    /// Whether any stabilization flag asks the warp for a correction from the gyro track.
    pub fn wants_stabilization(&self) -> bool {
        self.flowstate || self.direction_lock || !matches!(self.horizon_lock, HorizonLock::Off)
    }

    /// The stabilization correction at video time `t` of the media's own timeline: the
    /// reference orientation the clip's flags build from the track, minus the live one —
    /// `C = S·q⁻¹` — for the warp to apply as the outermost turn of the view
    /// ([`ViewPose::stab`]). `None` when no flag asks or the track is empty; a flag whose
    /// reference equals the live orientation yields the identity.
    pub fn stab_correction(&self, gyro: &GyroTrack, t: Tick) -> Option<[f32; 4]> {
        if !self.wants_stabilization() || gyro.is_empty() {
            return None;
        }
        let t = t.seconds();
        let q = gyro.orientation_at(t);
        let c = quat_mul(self.stab_reference(gyro, q, t), quat_inv(q));
        Some([c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32])
    }

    /// The stabilization zoom at video time `t` (`1.0` unless a flag asks and the track
    /// holds shake): `1 + ZOOM_GAIN·θ̃/fov`, θ̃ the cascade's smoothed correction magnitude —
    /// the same quantity [`stab_correction`] turns, boxcar-averaged so the crop does not
    /// pulse with the raw 100 Hz shake. Studio pays its residual shake the same way, with
    /// the render FOV; here it is the source sample's inward crop ([`ViewPose::zoom`]).
    pub fn stab_zoom(&self, gyro: &GyroTrack, t: Tick) -> f32 {
        if !self.wants_stabilization() || gyro.is_empty() {
            return 1.0;
        }
        let wide = if matches!(self.stab_mode, StabMode::Fpv) { FPV_WINDOW_S } else { STAB_WINDOW_S };
        let theta = gyro.smoothed_correction_deg(t.seconds(), wide, NARROW_WINDOW_S);
        let fov = self.pose_at(t).fov_deg;
        (1.0 + ZOOM_GAIN * theta / fov.max(1.0)).clamp(1.0, ZOOM_MAX)
    }

    /// The reference orientation `S` the flags build at video time `t` from the live one
    /// `q`: the stabilization type's motion reference first (FlowState), then Direction
    /// Lock's anchor heading, then Horizon Lock's leveling. With no flag matching, the
    /// reference is the live orientation itself.
    fn stab_reference(&self, gyro: &GyroTrack, q: Quat, t: f64) -> Quat {
        let up = gyro.up.map(|x| x as f64);
        let (right, forward) = heading_basis(up);
        // the reference with the heading and pitch of `s` but a level horizon
        let level = |s: Quat| ref_from_angles(heading_of(s, up, right, forward), pitch_of(s, up), 0.0, up, right, forward);
        let anchor_heading = heading_of(gyro.orientation_at(0.0), up, right, forward);
        // 1. the motion reference the stabilization type builds (FlowState's modes)
        let mut s = match (self.flowstate, self.stab_mode) {
            (true, StabMode::Standard) => gyro.smoothed_cascade(t, STAB_WINDOW_S, NARROW_WINDOW_S),
            (true, StabMode::Advanced) => level(gyro.smoothed_cascade(t, STAB_WINDOW_S, NARROW_WINDOW_S)),
            (true, StabMode::Fpv) => gyro.smoothed_cascade(t, FPV_WINDOW_S, NARROW_WINDOW_S),
            // Tilt Recovery: the smoothed heading and roll, the pitch eased back to the
            // first frame's over the recovery time
            (true, StabMode::TiltRecovery) => {
                let s2 = gyro.smoothed_cascade(t, STAB_WINDOW_S, NARROW_WINDOW_S);
                let p = self.tilt_recovery_pitch(gyro, t, up);
                ref_from_angles(heading_of(s2, up, right, forward), p, roll_of(s2, up), up, right, forward)
            }
            // Jitter: half of the correction — the recording's average shake rides along
            (true, StabMode::Jitter) => quat_slerp(q, gyro.smoothed_cascade(t, STAB_WINDOW_S, NARROW_WINDOW_S), JITTER_KEEP),
            _ => q,
        };
        // 2. Direction Lock: the heading holds at the first frame's, the tilt and roll of
        // the reference stay
        if self.direction_lock {
            s = ref_from_angles(anchor_heading, pitch_of(s, up), roll_of(s, up), up, right, forward);
        }
        // 3. Horizon Lock: level to the full turn, or level with the heading held within
        // ±45° of the anchor's
        match self.horizon_lock {
            HorizonLock::Off => {}
            HorizonLock::Lock360 => s = level(s),
            HorizonLock::Lock45 => {
                let h = heading_of(s, up, right, forward).clamp(anchor_heading - LOCK45_SPAN, anchor_heading + LOCK45_SPAN);
                s = ref_from_angles(h, pitch_of(s, up), 0.0, up, right, forward);
            }
        }
        s
    }

    /// Tilt Recovery's pitch at video time `t`: the live pitch, eased back to the first
    /// frame's — the last moment within the band of it starts the ramp, the whole ramp
    /// taking [`TILT_RECOVERY_S`] seconds; a tilt never held within the band recovers at
    /// once.
    fn tilt_recovery_pitch(&self, gyro: &GyroTrack, t: f64, up: [f64; 3]) -> f64 {
        let anchor = pitch_of(gyro.orientation_at(0.0), up);
        let live = pitch_of(gyro.orientation_at(t), up);
        // the last stored orientation whose pitch is back within the band
        let dt = gyro.dt.max(1e-6) as f64;
        let last = (((t + gyro.t0 as f64) / dt).round() as isize).clamp(0, gyro.orientations.len() as isize - 1);
        let held_from = gyro
            .orientations
            .iter()
            .take(last as usize + 1)
            .enumerate()
            .rev()
            .find(|&(_, o)| {
                let q: Quat = [o[0] as f64, o[1] as f64, o[2] as f64, o[3] as f64];
                (pitch_of(q, up) - anchor).abs() < TILT_BAND
            })
            .map(|(i, _)| i as f64 * dt - gyro.t0 as f64);
        let ramp = held_from.map(|h| ((t - h) / TILT_RECOVERY_S).clamp(0.0, 1.0)).unwrap_or(1.0);
        live + (anchor - live) * ramp
    }

    /// Set a view angle at clip time `t`: the static value while nothing is keyed, a
    /// keyframe once the parameter is animated.
    pub fn set_angle(&mut self, angle: &mut Param, t: Tick, value: f32) {
        angle.set_at(t, ParamValue::Float(value as f64));
    }

    /// The four view angles as parameters, in the order every keyframe command works on
    /// them together.
    fn angles_mut(&mut self) -> [&mut Param; 4] {
        [&mut self.yaw, &mut self.pitch, &mut self.roll, &mut self.fov]
    }

    /// The two pieces a split at clip time `cut` leaves, each carrying the keyframes that
    /// belong to it: the left piece the keys before the cut, the right piece the keys at
    /// or after it re-based to the cut — a key exactly at the cut becomes the right piece's
    /// first frame. A keyframe stays on the footage it was keyed on, and a parameter left
    /// with no keyframe holds the view it had at the cut, so neither piece's view jumps at
    /// the seam. The reorient base, the mode and the rest ride both pieces as they are.
    pub fn split_at(&self, cut: Tick) -> (Self, Self) {
        let piece = |keep: &dyn Fn(Tick) -> Option<Tick>| Self {
            yaw: retimed(&self.yaw, cut, keep),
            pitch: retimed(&self.pitch, cut, keep),
            roll: retimed(&self.roll, cut, keep),
            fov: retimed(&self.fov, cut, keep),
            ..self.clone()
        };
        (piece(&|t| (t < cut).then_some(t)), piece(&|t| (t >= cut).then_some(t - cut)))
    }

    /// An In-edge edit by `d` — a trim, a roll, a slide moving the clip's new start: the
    /// keys at or after it move `d` earlier, staying on the footage they were keyed on,
    /// and the keys before it are gone with the trimmed-away material. A parameter left
    /// with no keyframe holds the view it had at `d`. An Out-edge edit leaves the keys
    /// alone: the frames they sit on do not move.
    pub fn trim_in(&mut self, d: Tick) {
        if d == Tick::ZERO {
            return;
        }
        let shift = |t: Tick| (t >= d).then_some(t - d);
        for p in self.angles_mut() {
            *p = retimed(p, d, shift);
        }
    }
}

/// One parameter's keyframes retimed by `f`: the keys `f` maps away are gone, the rest move
/// to their new times, and the parameter's static value becomes the view it had at `seam`
/// (`value_at` on the old keys) — a parameter left with no keyframe holds that view, so a
/// split or a trim never makes the view jump at the new edge.
fn retimed(p: &Param, seam: Tick, f: impl Fn(Tick) -> Option<Tick>) -> Param {
    let keyframes: Vec<Keyframe> = p.keyframes.iter().filter_map(|k| f(k.time).map(|t| Keyframe { time: t, ..k.clone() })).collect();
    Param { value: p.value_at(seam), keyframes }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyframe::{Interpolation, Keyframe};
    use filmcraft_media::gyro::{QUAT_ID, quat_axis_angle};

    fn float(v: f32) -> ParamValue {
        ParamValue::Float(v as f64)
    }

    fn tick(secs: f64) -> Tick {
        Tick::from_seconds_f64(secs)
    }

    /// A synthetic track at the storage rate: the stored sample `k` sits at video time
    /// `k·dt` with orientation `f(k·dt)`; the world's up is +Y, `t0` is 0.
    fn track(n: usize, f: impl Fn(f64) -> Quat) -> GyroTrack {
        let dt = 0.01_f32;
        GyroTrack::from_orientations([0.0, 1.0, 0.0], dt, 0.0, (0..n).map(|k| f(k as f64 * f64::from(dt)).map(|x| x as f32)).collect())
    }

    /// The rocking track: a slow yaw pan (0.15 rad/s) under a 2 Hz ±25° roll shake, 9 s —
    /// long enough that a ±2 s stabilization window sits inside the material everywhere
    /// the tests look.
    fn rocking() -> GyroTrack {
        track(900, |t| {
            quat_mul(
                quat_axis_angle([0.0, 1.0, 0.0], 0.15 * t),
                quat_axis_angle([0.0, 0.0, 1.0], 25.0_f64.to_radians() * (4.0 * std::f64::consts::PI * t).sin()),
            )
        })
    }

    /// A pure roll shake about the front lens's axis: 2 Hz, ±25°, 9 s. Whole periods of
    /// the sine average to nothing, so a window over them cancels the shake to a fraction
    /// of a degree and the modes' effects read off it without tolerance games. The 9 s
    /// span keeps the ±2 s stabilization window interior at the mid-track moments the
    /// tests read.
    fn shake() -> GyroTrack {
        track(900, |t| quat_axis_angle([0.0, 0.0, 1.0], 25.0_f64.to_radians() * (4.0 * std::f64::consts::PI * t).sin()))
    }

    /// The effective world orientation the stabilized view shows: the correction composed
    /// back onto the live one — `C·q = S`, the reference the flags built.
    fn effective(g: &GyroTrack, v: &Insta360Interpret, t: Tick) -> Quat {
        let c = v.stab_correction(g, t).unwrap();
        quat_mul([c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64], g.orientation_at(t.seconds()))
    }

    /// The rotation angle of a correction, degrees.
    fn deg_of(c: [f32; 4]) -> f64 {
        let q: Quat = c.map(|x| x as f64);
        2.0 * (q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().atan2(q[0].abs()).to_degrees()
    }

    /// A clip without the `insta360` field, as a project saved before the field loads.
    fn bare_clip() -> crate::TrackItem {
        serde_json::from_str(r#"{"id":1,"item":1,"name":"c","label":"Forest","start":0,"duration":10,"source_in":0,"speed":1.0,"enabled":true,"effects":[]}"#)
            .unwrap()
    }

    #[test]
    fn a_default_interpret_is_the_default_view() {
        let v = Insta360Interpret::default();
        // the default interpretation carries the SDK's own default stitch, so its pose
        // dissolves the seam as optical flow does — the default view plus that seam
        assert_eq!(v.pose_at(Tick::ZERO), ViewPose { seam: filmcraft_media::insta360::SeamMode::OptFlow, ..Default::default() });
        assert!(!v.is_animated());
    }

    #[test]
    fn keyed_angles_move_the_view_over_clip_time() {
        let mut v = Insta360Interpret::default();
        v.yaw.keyframes.push(Keyframe::new(Tick::ZERO, float(0.0)));
        v.yaw.keyframes.push(Keyframe::new(Tick(1000), float(90.0)));
        assert!(v.is_animated());
        let at = |t: i64| v.pose_at(Tick(t)).yaw;
        assert!((at(0) - 0.0).abs() < 1e-3);
        assert!((at(500) - 45.0).abs() < 1e-2, "mid = {}", at(500));
        assert!((at(1000) - 90.0).abs() < 1e-3);
        // past the last keyframe the view holds
        assert!((at(5000) - 90.0).abs() < 1e-3);
    }

    #[test]
    fn reorient_survives_the_keyframes() {
        let mut v = Insta360Interpret { reorient_yaw: 30.0, ..Default::default() };
        v.yaw.keyframes.push(Keyframe::new(Tick(10), float(60.0)));
        let pose = v.pose_at(Tick(10));
        assert!((pose.yaw - 90.0).abs() < 1e-3, "yaw = {}", pose.yaw);
        // before the first keyframe the keyed value is the first one, reorient still added
        assert!((v.pose_at(Tick::ZERO).yaw - 90.0).abs() < 1e-3);
    }

    #[test]
    fn the_warp_clamps_the_view() {
        let mut v = Insta360Interpret::default();
        v.fov.value = float(10.0);
        v.pitch.value = float(200.0);
        let pose = v.pose_at(Tick::ZERO);
        assert_eq!(pose.fov_deg, FOV_MIN);
        assert_eq!(pose.pitch, PITCH_LIMIT);
        v.fov.value = float(400.0);
        assert_eq!(v.pose_at(Tick::ZERO).fov_deg, FOV_MAX);
    }

    #[test]
    fn the_output_size_and_calibration_ride_the_view() {
        let v = Insta360Interpret { out_w: 3840, out_h: 2160, calib_max_angle_deg: 60.0, ..Default::default() };
        let pose = v.pose_at(Tick::ZERO);
        assert_eq!((pose.out_w, pose.out_h), (3840, 2160));
        assert_eq!(pose.max_angle_deg, 60.0);
        assert_eq!(Insta360Interpret::default().pose_at(Tick::ZERO).max_angle_deg, 95.0);
    }

    #[test]
    fn a_clip_without_the_field_loads_and_serializes_without_it() {
        let mut item = bare_clip();
        assert!(item.insta360.is_none());
        item.insta360 = Some(Insta360Interpret::default());
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains("\"insta360\""), "{json}");
        let back: crate::TrackItem = serde_json::from_str(&json).unwrap();
        assert_eq!(back.insta360, Some(Insta360Interpret::default()));
    }

    #[test]
    fn a_split_leaves_each_key_on_its_piece() {
        let mut v = Insta360Interpret { reorient_yaw: 30.0, ..Default::default() };
        v.yaw.keyframes = vec![Keyframe::new(Tick::ZERO, float(0.0)), Keyframe::new(Tick(5), float(50.0)), Keyframe::new(Tick(10), float(90.0))];
        v.pitch.keyframes = vec![Keyframe::new(Tick(4), float(20.0))];
        let times = |p: &Param| p.keyframes.iter().map(|k| k.time).collect::<Vec<_>>();

        let (left, right) = v.split_at(Tick(6));
        // the left piece keeps the keys before the cut with their values
        assert_eq!(times(&left.yaw), vec![Tick(0), Tick(5)]);
        assert_eq!(left.yaw.f64_at(Tick(5)), 50.0);
        assert_eq!(times(&left.pitch), vec![Tick(4)]);
        // the right piece takes the keys at or after the cut, re-based: the key at 10 sits at 4
        assert_eq!(times(&right.yaw), vec![Tick(4)]);
        assert_eq!(right.yaw.f64_at(Tick(4)), 90.0);
        // the reorient base rides both pieces
        assert_eq!(left.reorient_yaw, 30.0);
        assert_eq!(right.reorient_yaw, 30.0);

        // a key exactly at the cut becomes the right piece's first frame
        let (left, right) = v.split_at(Tick(5));
        assert_eq!(times(&left.yaw), vec![Tick(0)]);
        assert_eq!(times(&right.yaw), vec![Tick::ZERO, Tick(5)]);
        assert_eq!(right.yaw.f64_at(Tick::ZERO), 50.0);
        assert_eq!(right.yaw.f64_at(Tick(5)), 90.0);
        // a parameter whose keys all fell before the cut holds the view it had at the cut
        assert!(right.pitch.keyframes.is_empty());
        assert_eq!(right.pitch.value, float(20.0));
    }

    #[test]
    fn a_trim_in_moves_the_keys_with_the_footage() {
        let mut v = Insta360Interpret::default();
        v.yaw.keyframes = vec![Keyframe::new(Tick::ZERO, float(0.0)), Keyframe::new(Tick(5), float(50.0)), Keyframe::new(Tick(10), float(90.0))];
        let times = |p: &Param| p.keyframes.iter().map(|k| k.time).collect::<Vec<_>>();

        // an In edge moving by 4: the keys at or after it move 4 earlier, staying on the footage
        v.trim_in(Tick(4));
        assert_eq!(times(&v.yaw), vec![Tick(1), Tick(6)]);
        assert_eq!(v.yaw.f64_at(Tick(1)), 50.0);
        assert_eq!(v.yaw.f64_at(Tick(6)), 90.0);
        // an In edge extending (d < 0) shifts every key later, dropping none
        v.trim_in(Tick(-2));
        assert_eq!(times(&v.yaw), vec![Tick(3), Tick(8)]);

        // a key trimmed away with the material leaves the parameter holding the view it had
        // at the trim point, so the view does not jump at the new edge
        let mut w = Insta360Interpret::default();
        w.roll.keyframes = vec![Keyframe::new(Tick(2), float(30.0))];
        w.trim_in(Tick(5));
        assert!(w.roll.keyframes.is_empty());
        assert_eq!(w.roll.value, float(30.0));

        // a parameter without keyframes keeps its static view; a zero edit changes nothing
        let mut s = Insta360Interpret::default();
        s.fov.value = float(75.0);
        s.trim_in(Tick(3));
        assert_eq!(s.fov.value, float(75.0));
        s.trim_in(Tick::ZERO);
        assert_eq!(s.fov.value, float(75.0));
        assert!(s.yaw.keyframes.is_empty());
    }

    #[test]
    fn keyed_angles_survive_a_save_and_reopen() {
        let mut v = Insta360Interpret { reorient_yaw: 7.0, ..Default::default() };
        let mut k = Keyframe::new(Tick(3), float(60.0));
        k.interp = Interpolation::Bezier;
        k.out_influence = 0.5;
        v.yaw.put_key(k);
        let json = serde_json::to_string(&v).unwrap();
        let back: Insta360Interpret = serde_json::from_str(&json).unwrap();
        assert_eq!(back.reorient_yaw, 7.0);
        let k = &back.yaw.keyframes[0];
        assert_eq!(k.time, Tick(3));
        assert_eq!(k.value, float(60.0));
        assert_eq!(k.interp, Interpolation::Bezier);
        assert_eq!(k.out_influence, 0.5);
        assert!((back.pose_at(Tick(3)).yaw - 67.0).abs() < 1e-6, "yaw = {}", back.pose_at(Tick(3)).yaw);
    }

    /// The bake settings survive a save and reopen, every field of them; a clip saved before
    /// the field loads carries the default bake (the SDK's own picture).
    #[test]
    fn the_bake_settings_survive_a_save_and_reopen() {
        let v = Insta360Interpret {
            bake: BakeSettings {
                stitch_type: StitchType::AiStitch,
                exposure: -30,
                highlights: 10,
                shadows: 20,
                contrast: -5,
                brightness: 3,
                blackpoint: -100,
                saturation: 15,
                vibrance: 25,
                warmth: -40,
                tint: 50,
                definition: 100,
                color_plus: true,
                color_plus_strength: 0.8,
                deflicker: true,
                defringe: true,
                accessory: 100,
            },
            ..Default::default()
        };
        let json = serde_json::to_string(&v).unwrap();
        let back: Insta360Interpret = serde_json::from_str(&json).unwrap();
        assert_eq!(back.bake, v.bake);
        assert_eq!(back.bake.stitch_type, StitchType::AiStitch);
        // the stitch type's wire names are the command and CLI ones
        let wire = serde_json::to_value(StitchType::DynamicStitch).unwrap();
        assert_eq!(wire, serde_json::json!("dynamicStitch"));
        assert_eq!(StitchType::parse("dynamicStitch"), Some(StitchType::DynamicStitch));
        assert_eq!(StitchType::parse("nope"), None);
        // a clip without the field loads the default bake
        let mut bare = serde_json::to_value(Insta360Interpret::default()).unwrap();
        bare.as_object_mut().unwrap().remove("bake");
        let back: Insta360Interpret = serde_json::from_value(bare).unwrap();
        assert_eq!(back.bake, BakeSettings::default(), "a project saved before the field loads the default bake");
    }

    /// The clip's stitch type rides onto the pose's seam treatment: the live view answers
    /// the Bake panel's type switch at once, the same choice the bake asks of the SDK.
    #[test]
    fn the_stitch_type_rides_onto_the_pose_seam() {
        use filmcraft_media::insta360::SeamMode;
        for (stitch, seam) in [
            (StitchType::Template, SeamMode::Template),
            (StitchType::OptFlow, SeamMode::OptFlow),
            (StitchType::DynamicStitch, SeamMode::DynamicStitch),
            (StitchType::AiStitch, SeamMode::AiStitch),
        ] {
            let v = Insta360Interpret { bake: BakeSettings { stitch_type: stitch, ..Default::default() }, ..Default::default() };
            assert_eq!(v.pose_at(Tick(0)).seam, seam, "{}", stitch.name());
        }
        // the default interpretation — the SDK's own default stitch — dissolves further
        // than the template's own overlap
        assert_eq!(Insta360Interpret::default().pose_at(Tick(0)).seam, SeamMode::OptFlow);
    }

    /// The clip's accessory bends the live lens: a dive case's water side magnifies the
    /// calibration, the air side and every other accessory leave it — the display answers
    /// the Bake panel's accessory picker at once, as the bake answers it at the next bake.
    #[test]
    fn the_accessory_bends_the_live_calibration() {
        use filmcraft_media::insta360::DIVE_CASE_FOV_SCALE;
        let with =
            |accessory: i32| Insta360Interpret { calib_max_angle_deg: 94.0, bake: BakeSettings { accessory, ..Default::default() }, ..Default::default() };
        assert_eq!(with(-1).pose_at(Tick(0)).max_angle_deg, 94.0, "auto-detect leaves the lens alone");
        assert_eq!(with(0).pose_at(Tick(0)).max_angle_deg, 94.0, "the bare camera");
        assert_eq!(with(7).pose_at(Tick(0)).max_angle_deg, 94.0, "the dive case's air side refracts through air");
        assert_eq!(with(11).pose_at(Tick(0)).max_angle_deg, 94.0, "a lens guard is flat glass");
        assert!((with(8).pose_at(Tick(0)).max_angle_deg - 94.0 * DIVE_CASE_FOV_SCALE).abs() < 1e-4, "the water side magnifies");
        assert!((with(20).pose_at(Tick(0)).max_angle_deg - 94.0 * DIVE_CASE_FOV_SCALE).abs() < 1e-4);
    }

    #[test]
    fn the_view_moves_smoothly_across_an_eased_keyframe() {
        let mut v = Insta360Interpret::default();
        let mut a = Keyframe::new(Tick::ZERO, float(0.0));
        a.interp = Interpolation::Bezier;
        let mut b = Keyframe::new(Tick(100), float(90.0));
        b.interp = Interpolation::Bezier;
        v.yaw.put_key(a);
        v.yaw.put_key(b);
        let mut last = v.pose_at(Tick::ZERO).yaw;
        for i in 1..=200 {
            let yaw = v.pose_at(Tick(i)).yaw;
            assert!(yaw >= last - 1e-6, "tick {i}: {last} went backwards to {yaw}");
            assert!((yaw - last).abs() < 5.0, "tick {i}: the view jumps by {}", yaw - last);
            last = yaw;
        }
        assert!((v.pose_at(Tick(100)).yaw - 90.0).abs() < 1e-3);
        // the eased start is slower than linear at the quarter point
        assert!(v.pose_at(Tick(25)).yaw < 45.0, "quarter = {}", v.pose_at(Tick(25)).yaw);
    }

    #[test]
    fn no_flag_and_no_track_correct_nothing() {
        let g = rocking();
        // the default clip asks for no correction
        let v = Insta360Interpret::default();
        assert!(!v.wants_stabilization());
        assert!(v.stab_correction(&g, tick(2.5)).is_none());
        // every flag on its own asks for one
        for v in [
            Insta360Interpret { flowstate: true, ..Default::default() },
            Insta360Interpret { direction_lock: true, ..Default::default() },
            Insta360Interpret { horizon_lock: HorizonLock::Lock360, ..Default::default() },
            Insta360Interpret { horizon_lock: HorizonLock::Lock45, ..Default::default() },
        ] {
            assert!(v.wants_stabilization());
            assert!(v.stab_correction(&g, tick(2.5)).is_some());
        }
        // a flag with an empty track still has nothing to correct with
        let empty = GyroTrack::from_orientations([0.0, 1.0, 0.0], 0.01, 0.0, vec![]);
        let v = Insta360Interpret { flowstate: true, ..Default::default() };
        assert!(v.stab_correction(&empty, tick(2.5)).is_none());
    }

    #[test]
    fn flowstate_removes_the_shake_and_keeps_the_pan() {
        let g = rocking();
        let up = [0.0, 1.0, 0.0];
        let (right, forward) = heading_basis(up);
        // 4.625 s: a +25° roll peak over a 39.4° pan, the ±4 s window interior to the 9 s track
        let t = tick(4.625);
        let q = g.orientation_at(t.seconds());
        assert!(roll_of(q, up).to_degrees().abs() > 20.0, "live roll = {}", roll_of(q, up).to_degrees());
        assert!((heading_of(q, up, right, forward).to_degrees() - 39.4).abs() < 0.5);
        // the stabilized view levels the horizon and still shows the pan's direction
        let v = Insta360Interpret { flowstate: true, ..Default::default() };
        let s = effective(&g, &v, t);
        assert!(roll_of(s, up).to_degrees().abs() < 6.0, "roll = {}", roll_of(s, up).to_degrees());
        assert!((heading_of(s, up, right, forward).to_degrees() - 39.4).abs() < 3.0, "heading = {}", heading_of(s, up, right, forward).to_degrees());
        // the shake-only track cancels: whole periods inside the window leave nothing to ride
        let gs = shake();
        let s = effective(&gs, &v, tick(4.5));
        assert!(roll_of(s, up).abs() < 0.5_f64.to_radians(), "roll = {}", roll_of(s, up).to_degrees());
    }

    #[test]
    fn the_walk_bob_comes_out_of_the_view() {
        // the user-visible regression the wide window fixes: a 1 Hz ±10° pitch bob (the
        // walk) under stabilization — the raw track swings the pitch, the displayed view
        // (the correction composed back onto the live one) holds it near flat, because the
        // window averages whole bob periods. The sampled span sits where the ±4 s window
        // is interior to the 9 s track, so the mean reads whole periods only.
        let g = track(900, |t| quat_axis_angle([1.0, 0.0, 0.0], 10.0_f64.to_radians() * (std::f64::consts::TAU * t).sin()));
        let up = [0.0, 1.0, 0.0];
        let v = Insta360Interpret { flowstate: true, ..Default::default() };
        let mut raw_max = 0.0_f64;
        let mut eff_max = 0.0_f64;
        for k in 400..500 {
            let t = tick(k as f64 / 100.0);
            raw_max = raw_max.max(pitch_of(g.orientation_at(t.seconds()), up).abs().to_degrees());
            eff_max = eff_max.max(pitch_of(effective(&g, &v, t), up).abs().to_degrees());
        }
        assert!(raw_max > 8.0, "the synthetic bob never came: {raw_max}°");
        assert!(eff_max < 2.0, "the bob still rides the view: {eff_max}°");
    }

    #[test]
    fn a_fast_pan_past_a_half_turn_keeps_the_mean_on_the_ramp() {
        // 60°/s: a ±4 s window straddles 480° of rotation — past the half turn where the
        // chordal quaternion mean tore across the double cover and the reference whipped
        // (measured 98° per 0.1 s on a real 225°-in-2.5 s pan). The unwrapped-heading
        // mean sits on the ramp: the correction stays the identity through the whole pan.
        // The 14 s track keeps every sampled moment's window interior — a clamped window
        // is no longer centred on the sample and the mean would leave the ramp.
        let g = track(1400, |t| quat_axis_angle([0.0, 1.0, 0.0], 60.0_f64.to_radians() * t));
        let v = Insta360Interpret { flowstate: true, ..Default::default() };
        for t in [5.0, 7.0, 9.0] {
            let c = v.stab_correction(&g, tick(t)).unwrap();
            assert!(deg_of(c) < 1.0, "t = {t}: correction = {}°", deg_of(c));
        }
    }

    #[test]
    fn a_slow_pan_passes_straight_through() {
        // a pure slow pan: the boxcar mean of a window around a linear pan is the pan
        // itself, so Standard's correction is the identity to within the discretisation —
        // provided the window sits inside the track: the 9 s span hosts the ±4 s window
        // around 4.5 s interiorly
        let g = track(900, |t| quat_axis_angle([0.0, 1.0, 0.0], 0.15 * t));
        let v = Insta360Interpret { flowstate: true, ..Default::default() };
        let c = v.stab_correction(&g, tick(4.5)).unwrap();
        assert!(deg_of(c) < 0.5, "correction = {}°", deg_of(c));
    }

    #[test]
    fn direction_lock_holds_the_first_frame_s_heading() {
        let g = track(300, |t| quat_axis_angle([0.0, 1.0, 0.0], 0.3 * t));
        let up = [0.0, 1.0, 0.0];
        let (right, forward) = heading_basis(up);
        let t = tick(2.0);
        // the live camera has panned 34° off its first frame's heading
        let q = g.orientation_at(t.seconds());
        assert!(heading_of(q, up, right, forward).to_degrees() > 30.0);
        // the locked view still shows the first frame's direction
        let v = Insta360Interpret { direction_lock: true, ..Default::default() };
        let s = effective(&g, &v, t);
        assert!(heading_of(s, up, right, forward).abs() < 1.0_f64.to_radians(), "heading = {}", heading_of(s, up, right, forward).to_degrees());
        assert!(pitch_of(s, up).abs() < 1.0_f64.to_radians());
    }

    #[test]
    fn horizon_lock_levels_and_45_holds_the_heading() {
        let up = [0.0, 1.0, 0.0];
        let (right, forward) = heading_basis(up);
        // Lock360 on the shake-only track levels the horizon wherever the shake sits
        let g = shake();
        let v = Insta360Interpret { horizon_lock: HorizonLock::Lock360, ..Default::default() };
        for t in [0.125, 0.375, 1.125] {
            let s = effective(&g, &v, tick(t));
            assert!(roll_of(s, up).abs() < 0.5_f64.to_radians(), "t = {t}: roll = {}", roll_of(s, up).to_degrees());
        }
        // Lock45 on a pan: inside ±45° of the anchor's heading it holds, beyond it
        // clamps at 45°. The pan runs 8.6°/s on a 12 s track so both moments' ±4 s
        // windows sit inside the material — the boxcar of a ramp is the ramp itself, so
        // the reference's heading is the live one and the clamp is the only thing moving.
        let g2 = track(1200, |t| quat_axis_angle([0.0, 1.0, 0.0], 0.15 * t));
        let v45 = Insta360Interpret { horizon_lock: HorizonLock::Lock45, ..Default::default() };
        let s_near = effective(&g2, &v45, tick(5.0)); // heading 43°
        assert!((heading_of(s_near, up, right, forward).to_degrees() - 43.0).abs() < 2.0);
        let s_far = effective(&g2, &v45, tick(10.0)); // heading 86°, clamped to 45°
        assert!((heading_of(s_far, up, right, forward).to_degrees() - 45.0).abs() < 2.0);
    }

    #[test]
    fn jitter_keeps_half_the_shake() {
        let up = [0.0, 1.0, 0.0];
        let g = shake();
        let v = Insta360Interpret { flowstate: true, stab_mode: StabMode::Jitter, ..Default::default() };
        // at a +25° peak (4.125 s) the slerped reference sits near half the shake: ~12.5°
        let s = effective(&g, &v, tick(4.125));
        let r = roll_of(s, up).to_degrees();
        assert!(r > 11.0 && r < 14.0, "roll = {r}");
        // Standard on the same moment levels it (the shake cancels over the window)
        let std = Insta360Interpret { flowstate: true, ..Default::default() };
        assert!(roll_of(effective(&g, &std, tick(4.125)), up).abs() < 0.5_f64.to_radians());
    }

    /// The stabilization zoom pays the residual shake with the crop: no flag asks, no
    /// crop; FlowState on the shake tracks, a crop above 1.0 that follows the smoothed
    /// correction magnitude and stays within the clamp; a still track asks none.
    #[test]
    fn the_zoom_pays_the_residual_shake() {
        let g = shake();
        let mut v = Insta360Interpret::default();
        assert_eq!(v.stab_zoom(&g, tick(4.5)), 1.0, "no flag, no crop");
        v.flowstate = true;
        let z = v.stab_zoom(&g, tick(4.5));
        assert!(z > 1.0, "the shake rides uncropped: {z}");
        assert!(z <= 1.5, "over the clamp: {z}");
        let still = track(900, |_| QUAT_ID);
        assert_eq!(v.stab_zoom(&still, tick(4.5)), 1.0, "a still track crops for nothing");
    }

    #[test]
    fn fpv_rides_a_looser_window() {
        // a 90° yaw step at 0.5 s, held after: 4.5 s past it the Standard ±4 s window no
        // longer sees the step and its correction is the identity, while the FPV ±5 s
        // window still reaches back over it and pulls the view toward the old heading
        let pan = quat_axis_angle([0.0, 1.0, 0.0], 90.0_f64.to_radians());
        let g = track(600, |t| {
            if t <= 0.5 {
                QUAT_ID
            } else if t < 0.6 {
                quat_slerp(QUAT_ID, pan, (t - 0.5) / 0.1)
            } else {
                pan
            }
        });
        let t = tick(5.0);
        let std = Insta360Interpret { flowstate: true, ..Default::default() };
        assert!(deg_of(std.stab_correction(&g, t).unwrap()) < 0.5);
        let fpv = Insta360Interpret { flowstate: true, stab_mode: StabMode::Fpv, ..Default::default() };
        assert!(deg_of(fpv.stab_correction(&g, t).unwrap()) > 5.0);
    }

    #[test]
    fn tilt_recovery_returns_the_tilt_to_the_first_frame() {
        // the camera tilts up 30° over a second at t = 1 s, then holds; the 9 s span hosts
        // the ±4 s window around 7 s interiorly, so the Standard window's mean is the held
        // tilt itself (earlier, a window spanning the ramp would average the tilt away)
        let g = track(900, |t| {
            let p = 30.0_f64.to_radians() * ((t - 1.0) / 1.0).clamp(0.0, 1.0);
            quat_axis_angle([1.0, 0.0, 0.0], -p)
        });
        let up = [0.0, 1.0, 0.0];
        let tr = Insta360Interpret { flowstate: true, stab_mode: StabMode::TiltRecovery, ..Default::default() };
        let std = Insta360Interpret { flowstate: true, ..Default::default() };
        // at 7 s the tilt has long been held: Standard rides it, Recovery is back at the
        // first frame's pitch
        assert!(pitch_of(effective(&g, &std, tick(7.0)), up).to_degrees() > 25.0);
        assert!(pitch_of(effective(&g, &tr, tick(7.0)), up).abs() < 1.0_f64.to_radians());
        // mid-recovery it eases: between the anchor and the live tilt
        let mid = pitch_of(effective(&g, &tr, tick(2.0)), up).to_degrees();
        assert!(mid > 5.0 && mid < 25.0, "mid-recovery pitch = {mid}");
    }
}
