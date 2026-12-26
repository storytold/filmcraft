//! A 360 clip's own view: how its dual fisheyes are reprojected into the picture, with the
//! view's angles held as keyframable [`Param`]s so a clip can swing its view over time.
//!
//! The media-level interpretation ([`Insta360View`](filmcraft_media::insta360::Insta360View),
//! on the media item) stays the fallback: a clip holding none of this reprojects through its
//! media's, as [`Project::resolve_media`](crate::Project::resolve_media) resolves it. The
//! angles are clip time — `0` at the clip's first frame — so split, trim and speed changes
//! keep the keyframes where the clip put them.

use filmcraft_media::insta360::{ViewMode, ViewPose};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};

use crate::keyframe::{Param, ParamValue};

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

/// The limits a Flat view's field of view and pitch obey, degrees: the warp's own reach.
pub const FOV_MIN: f32 = 30.0;
pub const FOV_MAX: f32 = 150.0;
pub const PITCH_LIMIT: f32 = 89.0;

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
    /// the X3's 95°.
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
}

fn default_max_angle() -> f32 {
    filmcraft_media::insta360::MAX_ANGLE_DEG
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
            max_angle_deg: self.calib_max_angle_deg,
            out_w: self.out_w,
            out_h: self.out_h,
        }
    }

    /// Whether any view angle is keyed over time.
    pub fn is_animated(&self) -> bool {
        self.yaw.is_animated() || self.pitch.is_animated() || self.roll.is_animated() || self.fov.is_animated()
    }

    /// Set a view angle at clip time `t`: the static value while nothing is keyed, a
    /// keyframe once the parameter is animated.
    pub fn set_angle(&mut self, angle: &mut Param, t: Tick, value: f32) {
        angle.set_at(t, ParamValue::Float(value as f64));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyframe::Keyframe;

    fn float(v: f32) -> ParamValue {
        ParamValue::Float(v as f64)
    }

    #[test]
    fn a_default_interpret_is_the_default_view() {
        let v = Insta360Interpret::default();
        assert_eq!(v.pose_at(Tick::ZERO), ViewPose::default());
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
        let bare = r#"{"id":1,"item":1,"name":"c","label":"Forest","start":0,"duration":10,"source_in":0,"speed":1.0,"enabled":true,"effects":[]}"#;
        let item: crate::TrackItem = serde_json::from_str(bare).unwrap();
        assert!(item.insta360.is_none());
        let mut item = item;
        item.insta360 = Some(Insta360Interpret::default());
        let json = serde_json::to_string(&item).unwrap();
        assert!(json.contains("\"insta360\""), "{json}");
        let back: crate::TrackItem = serde_json::from_str(&json).unwrap();
        assert_eq!(back.insta360, Some(Insta360Interpret::default()));
    }
}
