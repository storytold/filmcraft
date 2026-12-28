//! The gyro track of a 360 recording: quaternion motion primitives, the integration of the
//! camera's angular-velocity stream into body orientations over time, and the reference
//! orientations the stabilization modes are built from.
//!
//! An `.insv` recording carries its IMU stream (the MetaDataSDK parses it; the engine maps
//! the samples onto [`GyroTrack::integrate`] once, at import). Every stabilization mode
//! then derives a reference orientation `S` from the track and the clip's flags (the
//! project crate owns the flags and composes them), and the warp applies the correction
//! `C = S·q⁻¹` — the rotation that carries the live camera orientation onto the reference
//! — as the outermost turn of the view ([`crate::insta360::ViewPose::stab`]).
//!
//! Conventions, all of them the camera's own: a quaternion is `(w, x, y, z)` and rotates
//! vectors the standard way; `q` maps the camera body frame to the world frame, the world
//! being the body frame at the first sample (`orientations[0]` is the identity); the
//! body's +Z is the front lens's axis and +Y is up at rest; the angular velocity is
//! right-handed about the body axes; the accelerometer reads the gravity vector (≈ 1 g
//! towards the ground, in body units) — a camera held level reads ≈ −1 on its Y axis.

use serde::{Deserialize, Serialize};

/// One raw IMU sample: `(timestamp, accelerometer, angular velocity)`. The timestamp is the
/// camera clock in microseconds — the MetaDataSDK's field says milliseconds, but its samples
/// sit 1000 apart at the 1 kHz rate and span the recording, so microseconds they are; the
/// accelerometer is in g (≈ 1 at rest) and the angular velocity in rad/s.
pub type GyroSampleIn = (i64, [f64; 3], [f64; 3]);

/// The track's decimation target in hertz: the integration runs at the gyro's own rate
/// (1 kHz on the X3), the orientations are stored at this rate — enough for the smoothing
/// windows (the shortest is a quarter of a second) and a fraction of the raw stream's size
/// in the project file. A track longer than [`TRACK_MAX`] stores coarser than this.
pub const TRACK_HZ: f32 = 100.0;
/// The orientation count a track is capped at: an hour-long recording decimates to ~50 Hz
/// rather than storing 360000 quaternions.
pub const TRACK_MAX: usize = 20_000;

/// A quaternion `(w, x, y, z)`.
pub type Quat = [f64; 4];

/// The identity rotation.
pub const QUAT_ID: Quat = [1.0, 0.0, 0.0, 0.0];

/// Quaternion product `a·b` (apply `b`, then `a`), Hamilton convention, normalized.
pub fn quat_mul(a: Quat, b: Quat) -> Quat {
    quat_norm([
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ])
}

/// The inverse of a unit quaternion (its conjugate).
pub fn quat_inv(q: Quat) -> Quat {
    [q[0], -q[1], -q[2], -q[3]]
}

/// Normalize, or the identity when the length collapses.
pub fn quat_norm(q: Quat) -> Quat {
    let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if n > 1e-12 { [q[0] / n, q[1] / n, q[2] / n, q[3] / n] } else { QUAT_ID }
}

/// Rotate `v` by `q`: `v + 2w(q×v) + 2q×(q×v)`.
pub fn quat_rotate(q: Quat, v: [f64; 3]) -> [f64; 3] {
    let (w, x, y, z) = (q[0], q[1], q[2], q[3]);
    let cx = y * v[2] - z * v[1];
    let cy = z * v[0] - x * v[2];
    let cz = x * v[1] - y * v[0];
    let dx = y * cz - z * cy;
    let dy = z * cx - x * cz;
    let dz = x * cy - y * cx;
    [v[0] + 2.0 * (w * cx + dx), v[1] + 2.0 * (w * cy + dy), v[2] + 2.0 * (w * cz + dz)]
}

/// The single-precision [`quat_rotate`]: the warp applies the stabilization correction
/// ([`crate::insta360::posed`]) to f32 ray directions, and the shader runs the same math.
pub fn quat_rotate_f32(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let (w, x, y, z) = (q[0], q[1], q[2], q[3]);
    let cx = y * v[2] - z * v[1];
    let cy = z * v[0] - x * v[2];
    let cz = x * v[1] - y * v[0];
    let dx = y * cz - z * cy;
    let dy = z * cx - x * cz;
    let dz = x * cy - y * cx;
    [v[0] + 2.0 * (w * cx + dx), v[1] + 2.0 * (w * cy + dy), v[2] + 2.0 * (w * cz + dz)]
}

/// The rotation of `angle` radians about `axis`.
pub fn quat_axis_angle(axis: [f64; 3], angle: f64) -> Quat {
    let n = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if n <= 1e-12 || angle.abs() <= 1e-12 {
        return QUAT_ID;
    }
    let s = (angle * 0.5).sin() / n;
    [(angle * 0.5).cos(), axis[0] * s, axis[1] * s, axis[2] * s]
}

/// Spherical interpolation between two orientations; the short way round.
pub fn quat_slerp(a: Quat, b: Quat, t: f64) -> Quat {
    let t = t.clamp(0.0, 1.0);
    let mut b = b;
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if dot < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        dot = -dot;
    }
    if dot > 0.9995 {
        return quat_norm([a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1]), a[2] + t * (b[2] - a[2]), a[3] + t * (b[3] - a[3])]);
    }
    let theta = dot.clamp(-1.0, 1.0).acos();
    let (la, ra) = (((1.0 - t) * theta).sin() / theta.sin(), (t * theta).sin() / theta.sin());
    quat_norm([la * a[0] + ra * b[0], la * a[1] + ra * b[1], la * a[2] + ra * b[2], la * a[3] + ra * b[3]])
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// The camera-body orientations of one recording, integrated from its IMU stream and
/// decimated to [`TRACK_HZ`]; the project file carries it on the media clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GyroTrack {
    /// The world's up — the gravity direction, unit length, in world coordinates (the world
    /// being the body frame at the first sample, so this is also the frame-0 reading).
    pub up: [f32; 3],
    /// Seconds between the stored orientations.
    pub dt: f32,
    /// The gyro-clock offset of the video's first frame in seconds: video time `t` reads
    /// the orientation at track time `t0 + t`.
    pub t0: f32,
    /// The body-to-world orientations `(w, x, y, z)`, `orientations[0]` the identity, one
    /// entry per `dt` seconds of track time.
    pub orientations: Vec<[f32; 4]>,
}

impl GyroTrack {
    /// Integrate one recording's IMU stream. `video_start_us` is the camera-clock timestamp
    /// (microseconds) of the video's first frame — the MetaDataSDK's first timestamp; the
    /// track's `t0` is that instant minus the first sample's, clamped into the stream. The
    /// integration is the camera's own scheme: each sample interval substeps so no step
    /// turns more than a quarter of a turn, the angular velocity midpoint-interpolated,
    /// each substep right-multiplying the body orientation.
    pub fn integrate(samples: &[GyroSampleIn], video_start_us: i64) -> GyroTrack {
        let mut track = GyroTrack { up: [0.0, 1.0, 0.0], dt: 0.0, t0: 0.0, orientations: Vec::new() };
        if samples.len() < 2 {
            return track;
        }
        // the stream's own rate: the median sample interval
        let mut deltas: Vec<i64> = samples.windows(2).map(|w| w[1].0 - w[0].0).filter(|d| *d > 0).collect();
        if deltas.is_empty() {
            return track;
        }
        deltas.sort_unstable();
        let interval_us = deltas[deltas.len() / 2].max(1) as f64;
        let rate_hz = 1e6 / interval_us;
        // store at most TRACK_HZ per second, and never more than TRACK_MAX orientations
        let mut stride = ((rate_hz / TRACK_HZ as f64).ceil() as usize).max(1);
        let count = (samples.len() as f64 / stride as f64).ceil() as usize;
        if count > TRACK_MAX {
            stride *= (count as f64 / TRACK_MAX as f64).ceil() as usize;
        }
        // the world's up: the mean of the gravity the accelerometer reads, carried into
        // the world by each sample's orientation (the camera averages out its own motion)
        let mut up_acc = [0.0; 3];
        // integrate, substepping fast intervals, storing the orientation at every
        // `stride`-th sample; the track starts at the identity, at the first sample
        let mut q = QUAT_ID;
        track.orientations.push([q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]);
        for (i, w) in samples.windows(2).enumerate() {
            let (t0s, accel0, rot0) = w[0];
            let (t1s, _accel1, rot1) = w[1];
            let dt = (t1s - t0s) as f64 / 1e6;
            let speed0 = dot(rot0, rot0).sqrt();
            let speed1 = dot(rot1, rot1).sqrt();
            let steps = ((speed0.max(speed1) * dt / (std::f64::consts::FRAC_PI_2)).ceil() as usize).clamp(1, 64);
            for s in 0..steps {
                // the midpoint angular velocity of the substep, as the camera's own does
                let f = (s as f64 + 0.5) / steps as f64;
                let rx = rot0[0] + (rot1[0] - rot0[0]) * f;
                let ry = rot0[1] + (rot1[1] - rot0[1]) * f;
                let rz = rot0[2] + (rot1[2] - rot0[2]) * f;
                let sub = dt / steps as f64;
                let speed = (rx * rx + ry * ry + rz * rz).sqrt();
                if speed > 1e-12 {
                    q = quat_mul(q, quat_axis_angle([rx, ry, rz], speed * sub));
                }
            }
            // the gravity reading of this sample, into the world
            let mag = (accel0[0] * accel0[0] + accel0[1] * accel0[1] + accel0[2] * accel0[2]).sqrt();
            if (0.3..3.0).contains(&mag) {
                let g = quat_rotate(q, accel0);
                up_acc[0] -= g[0];
                up_acc[1] -= g[1];
                up_acc[2] -= g[2];
            }
            if (i + 1) % stride == 0 {
                track.orientations.push([q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32]);
            }
        }
        // the stored orientations are exactly `stride` samples apart
        track.dt = (stride as f64 * interval_us / 1e6) as f32;
        let span = (samples[samples.len() - 1].0 - samples[0].0) as f64 / 1e6;
        track.t0 = (((video_start_us - samples[0].0) as f64 / 1e6).clamp(0.0, span.max(0.0))) as f32;
        let n = (up_acc[0] * up_acc[0] + up_acc[1] * up_acc[1] + up_acc[2] * up_acc[2]).sqrt();
        if n > 1e-6 {
            track.up = [up_acc[0] as f32, up_acc[1] as f32, up_acc[2] as f32].map(|x| x / n as f32);
        }
        track
    }

    /// Whether the track holds no orientation at all.
    pub fn is_empty(&self) -> bool {
        self.orientations.is_empty()
    }

    /// The camera's body orientation at video time `t` (the recording's own timeline, `0`
    /// at its first frame), slerped between the stored ones; the ends hold.
    pub fn orientation_at(&self, t: f64) -> Quat {
        let n = self.orientations.len();
        let Some(&first) = self.orientations.first() else { return QUAT_ID };
        let to_f64 = |q: [f32; 4]| -> Quat { [q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64] };
        if n == 1 || self.dt <= 0.0 {
            return to_f64(first);
        }
        let track_t = (t + self.t0 as f64).max(0.0);
        let pos = track_t / self.dt as f64;
        if pos >= (n - 1) as f64 {
            return to_f64(self.orientations[n - 1]);
        }
        let i = pos.floor() as usize;
        let frac = pos - i as f64;
        quat_slerp(to_f64(self.orientations[i]), to_f64(self.orientations[i + 1]), frac)
    }

    /// The smoothed orientation at video time `t`: the boxcar mean of the track's heading,
    /// pitch and roll over `±window` seconds around it, rebuilt with [`ref_from_angles`] —
    /// the reference every FlowState-style mode is built from.
    ///
    /// The mean runs in angle space, not over the quaternions: the chordal quaternion mean
    /// tears on a pan longer than a hemisphere (the double cover splits the samples across
    /// the seam and the mean whips — measured 98° per 0.1 s on a real 225°-in-2.5 s pan),
    /// while an unwrapped heading averages cleanly through any pan. Pitch and roll are
    /// bounded and average directly.
    pub fn smoothed(&self, t: f64, window: f64) -> Quat {
        let n = self.orientations.len();
        if n == 0 {
            return QUAT_ID;
        }
        let to_f64 = |q: [f32; 4]| -> Quat { [q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64] };
        let dt = self.dt.max(1e-6) as f64;
        let center = ((t + self.t0 as f64) / dt).round() as isize;
        let half = ((window / dt).floor() as isize).max(1);
        let up = self.up.map(|x| x as f64);
        let (right, forward) = heading_basis(up);
        let angle_at = |idx: usize| {
            let q = to_f64(self.orientations[idx]);
            (heading_of(q, up, right, forward), pitch_of(q, up), roll_of(q, up))
        };
        let idx = (center - half).clamp(0, (n - 1) as isize) as usize;
        let (h0, p0, r0) = angle_at(idx);
        let mut hs = vec![h0];
        let mut ps = vec![p0];
        let mut rs = vec![r0];
        let tau = std::f64::consts::TAU;
        let pi = std::f64::consts::PI;
        let mut prev = h0;
        for k in (center - half + 1)..=center + half {
            let idx = k.clamp(0, (n - 1) as isize) as usize;
            let (h, p, r) = angle_at(idx);
            // unwrap against the running previous heading so a pan reads as one direction
            let mut h = h;
            while h - prev > pi {
                h -= tau;
            }
            while h - prev < -pi {
                h += tau;
            }
            hs.push(h);
            prev = h;
            ps.push(p);
            rs.push(r);
        }
        let mean = |v: &Vec<f64>| v.iter().sum::<f64>() / v.len() as f64;
        ref_from_angles(mean(&hs), mean(&ps), mean(&rs), up, right, forward)
    }
}

// ---- the reference orientations of the stabilization modes
//
// Every mode builds a reference orientation `S` from the live one `q`; the correction the
// warp applies is `C = S·q⁻¹`, so a ray the user aims (`U·r`, the body frame of the fused
// image) is displayed where the reference would have it: `C·U·r`. The reference frame the
// heading and roll are measured in is the track's own: `up` (gravity) and the camera's
// first-frame forward laid flat — the basis [`heading_basis`] hands out.

/// The track's heading basis: the unit `right` and `forward` spanning the horizontal plane,
/// `forward` being the camera's first-frame forward (+Z) laid flat — the heading-0
/// direction. A camera that started looking straight up or down has no flat forward; any
/// perpendicular stands in, the heading merely shifts by a constant.
pub fn heading_basis(up: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let mut f = [0.0, 0.0, 1.0];
    let d = f[0] * up[0] + f[1] * up[1] + f[2] * up[2];
    f = [f[0] - d * up[0], f[1] - d * up[1], f[2] - d * up[2]];
    let n = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt();
    if n < 1e-6 {
        // straight up or down: the x-axis laid flat, or y when the up is the x
        let axis = if up[0].abs() < 0.9 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] };
        let d = axis[0] * up[0] + axis[1] * up[1] + axis[2] * up[2];
        f = [axis[0] - d * up[0], axis[1] - d * up[1], axis[2] - d * up[2]];
        let n = (f[0] * f[0] + f[1] * f[1] + f[2] * f[2]).sqrt();
        f = [f[0] / n, f[1] / n, f[2] / n];
    } else {
        f = [f[0] / n, f[1] / n, f[2] / n];
    }
    (cross(up, f), f)
}

/// The orientation of the Studio trio as one rotation: the heading turns about `up`, the
/// pitch lifts the forward off the horizontal plane, the roll turns about the forward —
/// each about the basis axes [`heading_basis`] hands out.
pub fn ref_from_angles(heading: f64, pitch: f64, roll: f64, up: [f64; 3], right: [f64; 3], forward: [f64; 3]) -> Quat {
    let qh = quat_axis_angle(up, heading);
    // the pitch lifts the forward towards up: about the right axis, negatively
    let qp = quat_axis_angle(right, -pitch);
    let qr = quat_axis_angle(forward, roll);
    quat_mul(qh, quat_mul(qp, qr))
}

/// The heading of `q` about `up`, radians from the basis's forward, positive towards the
/// basis's right.
pub fn heading_of(q: Quat, up: [f64; 3], right: [f64; 3], forward: [f64; 3]) -> f64 {
    let f = quat_rotate(q, [0.0, 0.0, 1.0]);
    let d = f[0] * up[0] + f[1] * up[1] + f[2] * up[2];
    let fh = [f[0] - d * up[0], f[1] - d * up[1], f[2] - d * up[2]];
    dot(fh, right).atan2(dot(fh, forward))
}

/// The pitch of `q`: the forward's elevation above the horizontal plane, radians.
pub fn pitch_of(q: Quat, up: [f64; 3]) -> f64 {
    let f = quat_rotate(q, [0.0, 0.0, 1.0]);
    (f[0] * up[0] + f[1] * up[1] + f[2] * up[2]).clamp(-1.0, 1.0).asin()
}

/// The roll of `q`: the elevation of the camera's right axis above the horizontal plane,
/// radians, positive when it climbs. (At a pitched view the reading compresses by the
/// pitch's cosine — the Euler convention [`ref_from_angles`] composes under; the leveling
/// references it reads are exact at any pitch.)
pub fn roll_of(q: Quat, up: [f64; 3]) -> f64 {
    let r = quat_rotate(q, [1.0, 0.0, 0.0]);
    (r[0] * up[0] + r[1] * up[1] + r[2] * up[2]).clamp(-1.0, 1.0).asin()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f64, b: f64, tol: f64) {
        assert!((a - b).abs() < tol, "{a} vs {b} (tol {tol})");
    }

    /// A quaternion and its inverse round-trip, and a rotation moves a vector.
    #[test]
    fn quats_rotate_and_invert() {
        let q = quat_axis_angle([0.0, 1.0, 0.0], std::f64::consts::FRAC_PI_2);
        let v = quat_rotate(q, [1.0, 0.0, 0.0]);
        near(v[0], 0.0, 1e-9);
        near(v[2], -1.0, 1e-9);
        let back = quat_rotate(quat_inv(q), v);
        near(back[0], 1.0, 1e-9);
        near(back[1], 0.0, 1e-9);
        near(back[2], 0.0, 1e-9);
    }

    /// The single-precision rotation agrees with the f64 one to the precision the warp
    /// carries it in.
    #[test]
    fn the_f32_rotation_matches_the_f64_one() {
        let q = quat_axis_angle([0.3, 0.5, -0.8], 1.1);
        let v = [0.2f64, -0.7, 0.4];
        let a = quat_rotate(q, v);
        let b = quat_rotate_f32(q.map(|x| x as f32), v.map(|x| x as f32));
        for i in 0..3 {
            near(b[i] as f64, a[i], 1e-5);
        }
    }

    /// Slerp between an orientation and a quarter-turn passes through the half-turn.
    #[test]
    fn slerp_halves_a_rotation() {
        let m = quat_slerp(QUAT_ID, quat_axis_angle([0.0, 0.0, 1.0], 1.0), 0.5);
        let expect = quat_axis_angle([0.0, 0.0, 1.0], 0.5);
        for i in 0..4 {
            near(m[i], expect[i], 1e-9);
        }
    }

    // ---- integration on synthetic streams

    /// A constant angular velocity integrates to the exact rotation about that axis.
    #[test]
    fn a_steady_spin_integrates_exactly() {
        // 1 rad/s about +Y for 2 seconds at 1 kHz
        let samples: Vec<GyroSampleIn> = (0..2000).map(|i| (i * 1000, [0.0; 3], [0.0, 1.0, 0.0])).collect();
        let track = GyroTrack::integrate(&samples, 0);
        let q = track.orientation_at(1.0);
        let expect = quat_axis_angle([0.0, 1.0, 0.0], 1.0);
        for i in 0..4 {
            near(q[i], expect[i], 1e-4);
        }
    }

    /// An interval faster than the quarter-turn substep bound still lands right: 20 rad/s
    /// over 100 ms is 2 rad, integrated in substeps.
    #[test]
    fn a_fast_spin_survives_the_substeps() {
        let samples = vec![(0i64, [0.0; 3], [0.0, 20.0, 0.0]), (100_000, [0.0; 3], [0.0, 20.0, 0.0])];
        let track = GyroTrack::integrate(&samples, 0);
        let q = track.orientation_at(0.1);
        let expect = quat_axis_angle([0.0, 1.0, 0.0], 2.0);
        for i in 0..4 {
            near(q[i], expect[i], 1e-3);
        }
    }

    /// The gravity the accelerometer reads (≈ 1 g towards the ground) sets the track's up:
    /// a camera held with its +Y axis up reads −Y on it, and the world up is +Y.
    #[test]
    fn gravity_sets_the_up() {
        let accel = [0.05, -0.98, 0.12];
        let samples: Vec<GyroSampleIn> = (0..100).map(|i| (i * 1000, accel, [0.0; 3])).collect();
        let track = GyroTrack::integrate(&samples, 0);
        let n = (0.05f64 * 0.05 + 0.98 * 0.98 + 0.12 * 0.12).sqrt();
        near(track.up[0] as f64, -0.05 / n, 1e-3);
        near(track.up[1] as f64, 0.98 / n, 1e-3);
        near(track.up[2] as f64, -0.12 / n, 1e-3);
    }

    /// The decimation stores at most `TRACK_HZ` orientations per second, the video's first
    /// frame lands `t0` into the track, and the track starts at the identity.
    #[test]
    fn the_track_decimates_and_offsets() {
        // 3 seconds at 1 kHz
        let samples: Vec<GyroSampleIn> = (0..3000).map(|i| (i * 1000, [0.0, -1.0, 0.0], [0.0; 3])).collect();
        let track = GyroTrack::integrate(&samples, 1_500_000);
        assert!(track.orientations.len() <= (3.0 * TRACK_HZ as f64).ceil() as usize + 2, "{}", track.orientations.len());
        near(track.t0 as f64, 1.5, 1e-5);
        for i in 0..4 {
            near(track.orientations[0][i] as f64, QUAT_ID[i], 1e-6);
        }
    }

    /// An empty or single-sample stream is an empty track, not a panic.
    #[test]
    fn degenerate_streams_make_empty_tracks() {
        assert!(GyroTrack::integrate(&[], 0).is_empty());
        let one = vec![(0i64, [0.0, -1.0, 0.0], [0.0; 3])];
        assert!(GyroTrack::integrate(&one, 0).is_empty());
    }

    // ---- the reference orientations and the correction

    /// A synthetic recording: a yaw ramp (0.15 rad/s about +Y) plus a 2 Hz roll
    /// oscillation of ±25° about the camera's own forward (+Z), 6 seconds at 1 kHz, held
    /// level so the world up is exactly +Y.
    fn rocking_track() -> GyroTrack {
        let mut samples = Vec::new();
        for i in 0..6000 {
            let t = i as f64 / 1000.0;
            let roll_rate = 25.0f64.to_radians() * std::f64::consts::TAU * 2.0 * (std::f64::consts::TAU * 2.0 * t).cos();
            samples.push((i * 1000, [0.0, -1.0, 0.0], [0.0, 0.15, roll_rate]));
        }
        let track = GyroTrack::integrate(&samples, 0);
        assert!(!track.is_empty());
        track
    }

    /// Leveling removes the roll: the roll-zero reference keeps the heading and the pitch
    /// but its right axis sits in the horizontal plane, and the correction carries the
    /// live camera's right axis back onto it.
    #[test]
    fn leveling_removes_the_roll() {
        let track = rocking_track();
        let up = track.up.map(|x| x as f64);
        let (right, forward) = heading_basis(up);
        let t = 1.3; // mid-oscillation, the camera rolled off the plane
        let q = track.orientation_at(t);
        let pitch = pitch_of(q, up);
        let heading = heading_of(q, up, right, forward);
        let s = ref_from_angles(heading, pitch, 0.0, up, right, forward);
        // the reference has no roll: its own right axis sits in the horizontal plane
        let sr = quat_rotate(s, right);
        near(dot(sr, up), 0.0, 1e-9);
        // the correction carries the live camera onto the reference, so the corrected
        // orientation's roll reads ~0 where the live one is well off the plane
        let c = quat_mul(s, quat_inv(q));
        near(roll_of(quat_mul(c, q), up), 0.0, 1e-2);
        // and the live camera really was rolled (the test has teeth)
        assert!(roll_of(q, up).abs() > 0.05, "the synthetic camera never rolled: {}", roll_of(q, up));
    }

    /// The heading and pitch readers round-trip [`ref_from_angles`].
    #[test]
    fn heading_and_pitch_round_trip() {
        let up = [0.0, 1.0, 0.0];
        let (right, forward) = heading_basis(up);
        for &(h, p) in &[(0.3f64, 0.1), (-1.2, 0.4), (2.5, -0.3)] {
            let q = ref_from_angles(h, p, 0.0, up, right, forward);
            near(heading_of(q, up, right, forward), h, 1e-6);
            near(pitch_of(q, up), p, 1e-6);
        }
    }

    /// Direction Lock holds the first frame's heading while the camera pans: the corrected
    /// forward's heading stays at the anchor, the live one walks away.
    #[test]
    fn direction_lock_holds_the_heading() {
        let track = rocking_track(); // the 0.15 rad/s yaw ramp
        let up = track.up.map(|x| x as f64);
        let (right, forward) = heading_basis(up);
        let t = 4.0;
        let q = track.orientation_at(t);
        let live = heading_of(q, up, right, forward);
        assert!(live.abs() > 0.3, "the synthetic camera never panned: {live}");
        let anchor = heading_of(track.orientation_at(0.0), up, right, forward);
        let pitch = pitch_of(q, up);
        let s = ref_from_angles(anchor, pitch, 0.0, up, right, forward);
        let c = quat_mul(s, quat_inv(q));
        let corrected = quat_rotate(c, quat_rotate(q, [0.0, 0.0, 1.0]));
        let h = dot(corrected, right).atan2(dot(corrected, forward));
        near(h, anchor, 1e-6);
    }

    /// Smoothing damps the oscillation: at a swing extreme over a ±0.4 s window the chordal
    /// mean sits between the extremes, so the smoothed reference's roll is smaller than the
    /// live camera's — the difference is what the correction removes.
    #[test]
    fn smoothing_damps_the_oscillation() {
        let track = rocking_track();
        let up = track.up.map(|x| x as f64);
        let t = 1.125; // a swing extreme: the roll is at one of its ±25° peaks here
        let live_roll = roll_of(track.orientation_at(t), up);
        let smooth_roll = roll_of(track.smoothed(t, 0.4), up);
        assert!(live_roll.abs() > 0.2, "the extreme never came: {live_roll}");
        assert!(smooth_roll.abs() < live_roll.abs(), "smoothing did not damp: live {live_roll} smoothed {smooth_roll}");
    }

    /// The track serializes and reads back (the project file carries it).
    #[test]
    fn the_track_round_trips_through_json() {
        let track = rocking_track();
        let json = serde_json::to_string(&track).unwrap();
        let back: GyroTrack = serde_json::from_str(&json).unwrap();
        assert_eq!(back.up, track.up);
        near(back.t0 as f64, track.t0 as f64, 1e-6);
        assert_eq!(back.orientations.len(), track.orientations.len());
        let a = track.orientation_at(2.0);
        let b = back.orientation_at(2.0);
        for i in 0..4 {
            near(a[i], b[i], 1e-6);
        }
    }
}
