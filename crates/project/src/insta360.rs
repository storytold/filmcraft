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

    fn float(v: f32) -> ParamValue {
        ParamValue::Float(v as f64)
    }

    /// A clip without the `insta360` field, as a project saved before the field loads.
    fn bare_clip() -> crate::TrackItem {
        serde_json::from_str(r#"{"id":1,"item":1,"name":"c","label":"Forest","start":0,"duration":10,"source_in":0,"speed":1.0,"enabled":true,"effects":[]}"#)
            .unwrap()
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
}
