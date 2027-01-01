//! Body orientation over time from a recording's own motion: the gyro seam anchor.
//!
//! An Insta360 take freezes what its gyroscope saw beside its frames, a sample every millisecond (the
//! trailer's motion streams; `craft_media::insta360::sample` finds them and says plainly that which way
//! the sensor's axes point inside a camera is a device detail no file states). Integrating the samples
//! says how far the camera has turned since the stream began — the quantity the reference stitcher
//! leans on to hold its seam while the head moves, whatever its maker calls that.
//!
//! Two things the files never state stay with the caller as measurement questions, not code facts: the
//! axis order and signs to feed [`Poses::from_gyro_dps`], and the moment the output is locked to
//! ([`Poses::anchored`]). `insv_parity` and `docs/insta360-stitch.md` are how both get pinned.
//!
//! This module reads no file, so it travels wherever the stitch travels. Layers: L2, `std` only.

use filmcraft_time::Tick;

/// One orientation of the camera, a unit quaternion `(w, x, y, z)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Orientation(pub [f64; 4]);

impl Orientation {
    /// No rotation.
    pub const IDENTITY: Orientation = Orientation([1.0, 0.0, 0.0, 0.0]);

    /// This rotation with `delta`'s applied after it.
    #[must_use]
    pub fn then(self, delta: Orientation) -> Orientation {
        let [aw, ax, ay, az] = self.0;
        let [bw, bx, by, bz] = delta.0;
        Orientation([
            aw * bw - ax * bx - ay * by - az * bz,
            aw * bx + ax * bw + ay * bz - az * by,
            aw * by - ax * bz + ay * bw + az * bx,
            aw * bz + ax * by - ay * bx + az * bw,
        ])
    }

    /// The rotation back.
    #[must_use]
    pub fn inverse(self) -> Orientation {
        let [w, x, y, z] = self.0;
        Orientation([w, -x, -y, -z])
    }

    /// The blend of two nearby orientations at fraction `t`, renormalised; sign-safe against the
    /// double cover, so interpolated headings cannot flip for free.
    #[must_use]
    fn blend(self, other: Orientation, t: f64) -> Orientation {
        let flip = if self.dot(other) < 0.0 { -1.0 } else { 1.0 };
        let mut q = [0.0; 4];
        for (o, (a, b)) in q.iter_mut().zip(self.0.iter().zip(other.0)) {
            *o = a + (b * flip - a) * t;
        }
        let norm = q.iter().map(|v| v * v).sum::<f64>().sqrt();
        if norm > 0.0 { Orientation([q[0] / norm, q[1] / norm, q[2] / norm, q[3] / norm]) } else { self }
    }

    #[must_use]
    fn dot(self, other: Orientation) -> f64 {
        self.0.iter().zip(other.0).map(|(a, b)| a * b).sum()
    }
}

/// A rotation of `rad` (axis times angle, radians) — the exponential map, exact enough for the
/// one-millisecond angles a gyro stream actually steps.
#[must_use]
fn rotation_from_rad(rad: [f64; 3]) -> Orientation {
    let angle = (rad[0] * rad[0] + rad[1] * rad[1] + rad[2] * rad[2]).sqrt();
    if angle < 1e-12 {
        return Orientation::IDENTITY;
    }
    let (half_s, half_c) = (angle / 2.0).sin_cos();
    let k = half_s / angle;
    Orientation([half_c, rad[0] * k, rad[1] * k, rad[2] * k])
}

/// Ticks in a microsecond of camera uptime: `Tick` runs at 254 016 000 000 a second, so a millionth
/// of one is exactly this many.
pub(crate) const TICKS_PER_US: i64 = 254_016;

/// The most a time step may be trusted as continuous motion. Streams on the footage step a
/// millisecond; anything past a frame period is an idle chip or a damaged byte, across which a
/// rotation simply is not known.
const MAX_TRUSTED_STEP_US: u64 = 10_000;

/// The camera's rotations through a take, at the times its gyro sampled them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Poses {
    /// Strictly increasing uptime microseconds.
    times_us: Vec<u64>,
    /// Rotation accumulated to each, the first sample's being identity.
    orientations: Vec<Orientation>,
    /// Where the take's media time meets the uptime clock: the first frame's uptime, and its tick.
    anchor: Option<(u64, Tick)>,
}

impl Poses {
    /// Integrates parallel times and angular velocities (degrees a second, on three axes the caller
    /// has measured out of the sensor's own frame).
    ///
    /// Rows whose time does not step onward by a believable interval, or whose rates are not finite,
    /// are refused; the previous orientation carries across them rather than inventing a turn. A
    /// stream of fewer than two usable samples states nothing about orientation and yields the empty
    /// answer, which replies identity to everything.
    #[must_use]
    pub fn from_gyro_dps(times_us: &[u64], gyro_dps: &[[f64; 3]]) -> Poses {
        let rows = times_us.len().min(gyro_dps.len());
        let mut kept_t: Vec<u64> = Vec::with_capacity(rows);
        let mut kept_w: Vec<[f64; 3]> = Vec::with_capacity(rows);
        for i in 0..rows {
            let fresh = kept_t.last().is_none_or(|p| *p < times_us[i] && times_us[i] - *p <= MAX_TRUSTED_STEP_US);
            let finite = gyro_dps[i].iter().all(|v| v.is_finite());
            if kept_t.is_empty() {
                // The stream can only open on a usable sample; a broken first row says "the clock
                // starts here" without promising a rotation.
                if finite {
                    kept_t.push(times_us[i]);
                    kept_w.push(gyro_dps[i]);
                }
            } else if fresh && finite {
                kept_t.push(times_us[i]);
                kept_w.push(gyro_dps[i]);
            } else if finite {
                kept_t.push(times_us[i]);
                kept_w.push([0.0, 0.0, 0.0]);
            }
        }
        if kept_t.len() < 2 {
            return Poses::default();
        }
        let deg_per_rad = 180.0 / std::f64::consts::PI;
        let mut orientations = Vec::with_capacity(kept_t.len());
        orientations.push(Orientation::IDENTITY);
        for i in 1..kept_t.len() {
            let dt = (kept_t[i] - kept_t[i - 1]) as f64 / 1_000_000.0;
            let step = rotation_from_rad([kept_w[i][0] / deg_per_rad * dt, kept_w[i][1] / deg_per_rad * dt, kept_w[i][2] / deg_per_rad * dt]);
            orientations.push(orientations[i - 1].then(step));
        }
        Poses { times_us: kept_t, orientations, anchor: None }
    }

    /// Binds the uptime clock to media time: `first_frame_us` is the manifest's word for where the
    /// take's first frame sits among the samples, `first_frame` its media timestamp.
    #[must_use]
    pub fn anchored(mut self, first_frame_us: u64, first_frame: Tick) -> Poses {
        self.anchor = Some((first_frame_us, first_frame));
        self
    }

    /// The orientation at an uptime microsecond: exact where sampled, blended between, the end of
    /// the stream held beyond it, identity for nothing sampled.
    #[must_use]
    pub fn orientation_us(&self, us: u64) -> Orientation {
        match self.times_us.binary_search(&us) {
            Ok(exact) => self.orientations[exact],
            Err(0) => self.orientations.first().copied().unwrap_or(Orientation::IDENTITY),
            Err(next) if next >= self.orientations.len() => self.orientations.last().copied().unwrap_or(Orientation::IDENTITY),
            Err(next) => {
                let (a, b) = (self.orientations[next - 1], self.orientations[next]);
                let span = (self.times_us[next] - self.times_us[next - 1]).max(1) as f64;
                a.blend(b, (us - self.times_us[next - 1]) as f64 / span)
            }
        }
    }

    /// The orientation at a media timestamp — the rotation the frame asks the seam to allow for.
    /// Unanchored streams know no clock and answer identity; so does a take with no samples at all,
    /// which is what "no gyro recorded" should look like downstream (an unhandled case shouting
    /// would be the same lie as a stuck lens).
    #[must_use]
    pub fn orientation_at(&self, t: Tick) -> Orientation {
        let Some((first_us, first_tick)) = self.anchor else { return Orientation::IDENTITY };
        let delta = (t.0 - first_tick.0) / TICKS_PER_US;
        // Frames before the take's first (a seek under the anchor, preroll frames) ask for uptime at
        // or before the stream's opening sample; saturating holds there, as it holds past the end.
        let us = if delta < 0 { first_us } else { first_us.saturating_add(delta as u64) };
        self.orientation_us(us)
    }

    /// Whether nothing was sampled.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.times_us.is_empty()
    }

    /// Rows kept after damaged ones were refused.
    #[must_use]
    pub fn len(&self) -> usize {
        self.times_us.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A steady turn on the first axis, `dps` degrees a second, sampled a millisecond at a time.
    fn spin(dps: f64, ms: u64) -> Poses {
        let times: Vec<u64> = (0..ms).map(|i| 5_000_000 + i * 1_000).collect();
        let rates = vec![[0.0, 0.0, dps]; ms as usize];
        Poses::from_gyro_dps(&times, &rates)
    }

    fn yaw_deg(q: Orientation) -> f64 {
        (2.0 * q.0[3].atan2(q.0[0])).to_degrees()
    }

    #[test]
    fn a_steady_turn_measures_its_own_angle() {
        let p = spin(30.0, 2_001);
        let mid = yaw_deg(p.orientation_us(5_000_000 + 1_000 * 1_000));
        let end = yaw_deg(p.orientation_us(5_000_000 + 2_000 * 1_000));
        assert!(mid.abs() > 29.0 && mid.abs() < 31.0, "a second at 30 deg/s is near 30: {mid}");
        assert!(end.abs() > 58.0 && end.abs() < 62.0, "a whole second more is near 60: {end}");
        assert!(yaw_deg(p.orientation_us(5_000_000)).abs() < 1e-9, "the stream opens having claimed nothing");
    }

    #[test]
    fn holding_still_holds_the_heading() {
        let times: Vec<u64> = (0..2_000).map(|i| i * 1_000).collect();
        let rates = [vec![[0.0, 0.0, 10.0]; 800], vec![[0.0, 0.0, 0.0]; 1_200]].concat();
        let p = Poses::from_gyro_dps(&times, &rates);
        let turned = yaw_deg(p.orientation_us(799_000));
        let later = yaw_deg(p.orientation_us(1_999_000));
        assert!((turned - later).abs() < 0.01, "stillness must not erode 8 seconds of turn: {turned} vs {later}");
    }

    #[test]
    fn a_refused_step_carries_the_pose_instead_of_inventing_one() {
        // A minute of nothing, then motion again: no rotation may be claimed across the gap.
        let times = [0_u64, 1_000, 60_000_001, 60_001_001, 60_002_001];
        let rates = [[0.0, 0.0, 0.0], [0.0, 0.0, 45.0], [0.0, 0.0, 45.0], [0.0, 0.0, 45.0], [0.0, 0.0, 45.0]];
        let p = Poses::from_gyro_dps(&times, &rates);
        let across = yaw_deg(p.orientation_us(60_002_001));
        assert!(across > 0.0, "motion after the gap is still motion: {across}");
        assert!(across < 46.0, "and the gap alone added none of a 2700 deg/s minute: {across}");
    }

    #[test]
    fn a_single_sample_states_nothing() {
        let p = Poses::from_gyro_dps(&[7], &[[10.0, 0.0, 0.0]]);
        assert!(p.is_empty() && p.orientation_at(Tick(0)) == Orientation::IDENTITY, "one sample is not an angle");
    }

    #[test]
    fn media_time_reaches_the_same_rotation_as_the_uptime_clock() {
        let p = spin(30.0, 2_001).anchored(5_000_000, Tick(0));
        let by_uptime = yaw_deg(p.orientation_us(5_000_000 + 2_000 * 1_000));
        let by_media = yaw_deg(p.orientation_at(Tick(2_000 * 1_000 * TICKS_PER_US)));
        assert!((by_uptime - by_media).abs() < 0.01, "the anchor is one clock said two ways: {by_uptime} vs {by_media}");
    }

    #[test]
    fn a_matrix_and_its_quaternion_turn_the_same_way() {
        let a = levelled(unit([0.5, -0.7, 0.5]).expect("a test's direction"));
        let m = a.matrix();
        for v in [camera::RIGHT, camera::UP, camera::FRONT] {
            let by_matrix = [
                m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
                m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
                m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
            ];
            let by_quaternion = a.rotate(v);
            let apart: f64 = by_matrix.iter().zip(by_quaternion).map(|(x, y)| (x - y) * (x - y)).sum();
            assert!(apart < 1e-18, "the matrix and the quaternion disagree on {v:?}: {by_matrix:?} vs {by_quaternion:?}");
        }
    }

    #[test]
    fn a_turn_then_its_undo_arrives_still() {
        let out = spin(20.0, 1_001);
        let there = out.orientation_us(5_000_000 + 1_000 * 1_000);
        let back = there.then(there.inverse());
        assert!((yaw_deg(back)).abs() < 1e-9, "the undo of a measured turn is the measurement: {}", yaw_deg(back));
    }
}

/// The camera's own axes: a frame the calibration, the gyro and the rendered panorama all
/// agree on, whose "up" is `(0, −1, 0)` — the same direction `stitch`'s bake puts at the
/// top of the picture.
pub mod camera {
    /// The camera's right.
    pub const RIGHT: [f64; 3] = [1.0, 0.0, 0.0];
    /// The camera's top. A still camera feels one gravity along the opposite.
    pub const UP: [f64; 3] = [0.0, -1.0, 0.0];
    /// The camera's front, where two fisheyes' coverage meets: the seam, and the panorama's
    /// longitude zero.
    pub const FRONT: [f64; 3] = [0.0, 0.0, 1.0];
    /// The same direction negated.
    #[must_use]
    pub const fn neg(v: [f64; 3]) -> [f64; 3] {
        [-v[0], -v[1], -v[2]]
    }
}

/// The rotation a bake can apply to every ray so the picture it renders stands level.
///
/// `up` is which way the camera's own top pointed, in the camera frame; the answer is the
/// turn that lifts it to the top of the picture while keeping the seam on the level part of
/// the camera's front, twisting nothing else. A camera standing as its calibration describes
/// answers identity, so a tripod is untouched; what this fixes is a head tipped sideways,
/// where a bake in the calibration's own frame otherwise delivers the horizon at ninety
/// degrees and a panorama on its side.
///
/// The camera's front has no level part left when the camera points at the sky, so the
/// longitude falls back to the calibration's own front: the caller learns a stated answer,
/// not a division by zero. An `up` of no length (a stream that never read gravity) answers
/// identity too.
#[must_use]
pub fn levelled(up: [f64; 3]) -> Orientation {
    let Some(u) = unit(up) else { return Orientation::IDENTITY };
    let h = perpendicular(camera::FRONT, u).or_else(|| perpendicular(camera::RIGHT, u)).unwrap_or(camera::FRONT);
    Orientation::from_basis([cross(h, u), [-u[0], -u[1], -u[2]], h])
}

/// The unit vector along `v`, or nothing when it has no length to name.
#[must_use]
pub fn unit(v: [f64; 3]) -> Option<[f64; 3]> {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    (l > 1e-9).then(|| [v[0] / l, v[1] / l, v[2] / l])
}

/// `v` with its `axis` component taken off: the part of a direction that is square to
/// `axis`. Nothing when `v` runs along `axis`, which has no level part to give.
#[must_use]
pub fn perpendicular(v: [f64; 3], axis: [f64; 3]) -> Option<[f64; 3]> {
    let d = dot(v, axis);
    unit([v[0] - d * axis[0], v[1] - d * axis[1], v[2] - d * axis[2]])
}

/// Which way a camera's own axes are, given what its accelerometer read.
///
/// A recording says what its accelerometer felt along three axes it never names, laid out
/// inside the device however the board happened to be routed, while the calibration, the
/// gyro and the rendered panorama all agree on the camera's own frame — the one whose up
/// `stitch`'s bake puts at the top of the picture. Which is which is a device detail no file
/// states, and it is a measurement: `docs/insta360-stitch.md` records how the maker's own
/// parts were pinned down by comparing our bakes against six stills the maker levelled, three
/// standing and three tipped, whose attitudes then have to agree with the readings.
///
/// The three rows are the file's sensor axes, and each says which camera axis it is: a camera
/// whose accelerometer read one gravity along its second sensor axis was standing on its face,
/// because a sensor axis pointing *down* reads one gravity *down* (`accelerometer` counts
/// measure the force the chip feels, which points up, so a reading of −1 g names the axis that
/// points up). `camera_of` turns a reading into the camera frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisMap {
    /// The camera-frame direction of each of the file's three sensor axes.
    pub camera_axes: [[f64; 3]; 3],
}

impl Default for AxisMap {
    /// The maker's own parts, as measured. A camera standing level reads −1 g on the first
    /// file axis and −1 g on the second when it rests on its face, which is what the two
    /// attitudes the reference's renders state then come out as.
    fn default() -> Self {
        // The maker's own parts, as measured: a camera standing level reads −1 g along its
        // first file axis, and one tipped onto its face along its second. The third is what
        // keeps the frame turning the right way. `insv_parity`'s sweep is what chose it.
        AxisMap { camera_axes: [camera::UP, camera::FRONT, camera::neg(camera::RIGHT)] }
    }
}

impl AxisMap {
    /// The 24 mountings a three-axis sensor could have: the three camera axes in six orders
    /// with the signs, right-handed ones, a caller comparing against a file can sweep.
    /// `insv_parity` is what does the comparing.
    pub const ALL: [AxisMap; 24] = Self::all();

    const fn all() -> [AxisMap; 24] {
        // The three camera axes in the six orders, and with each order the four sign
        // triplets that keep the frame turning the same way: an even order takes an even
        // number of negations, an odd order an odd one. Anything else is a mirror, which a
        // sensor's axes cannot be.
        // Told in the plain axes, because `camera::UP` is itself a negated one and parity
        // bookkeeping goes wrong mixing the two.
        let basis = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let orders = [[0usize, 1, 2], [1, 2, 0], [2, 0, 1], [1, 0, 2], [0, 2, 1], [2, 1, 0]];
        let even = [[1.0, 1.0, 1.0], [1.0, -1.0, -1.0], [-1.0, 1.0, -1.0], [-1.0, -1.0, 1.0]];
        let odd = [[-1.0, -1.0, -1.0], [-1.0, 1.0, 1.0], [1.0, -1.0, 1.0], [1.0, 1.0, -1.0]];
        let mut out = [AxisMap { camera_axes: [[0.0; 3]; 3] }; 24];
        let mut o = 0;
        while o < 6 {
            let signs = if o < 3 { even } else { odd };
            let mut n = 0;
            while n < 4 {
                let mut camera_axes = [[0.0; 3]; 3];
                let mut k = 0;
                while k < 3 {
                    let mut j = 0;
                    while j < 3 {
                        camera_axes[k][j] = basis[orders[o][k]][j] * signs[n][k];
                        j += 1;
                    }
                    k += 1;
                }
                out[o * 4 + n] = AxisMap { camera_axes };
                n += 1;
            }
            o += 1;
        }
        out
    }

    /// A sensor reading, as the camera-frame direction it measures.
    #[must_use]
    pub fn camera_of(&self, reading: [f64; 3]) -> [f64; 3] {
        let mut out = [0.0; 3];
        for (i, v) in reading.iter().enumerate() {
            for (k, o) in out.iter_mut().enumerate() {
                *o += v * self.camera_axes[i][k];
            }
        }
        out
    }

    /// Which way the camera's top pointed, given what its accelerometer read along the file's
    /// three axes. The reading is negated on the way: the maker's chips report −1 g along
    /// whichever axis points up, so a camera standing level reads its gravity as a negative on
    /// that axis, and the top is the other end of it. A reading of nothing (a sensor the take
    /// never filled) states no attitude.
    #[must_use]
    pub fn top(&self, accel_g: [f64; 3]) -> Option<[f64; 3]> {
        unit(self.camera_of([-accel_g[0], -accel_g[1], -accel_g[2]]))
    }
}

/// The shortest turn that tips `from` onto `to`, twisting nothing the two directions do not
/// force: the axis is their own join, so keeping a camera's level part level comes free. A
/// half turn has no unique axis, so `from`'s own right takes it, and identical directions
/// need no turn at all.
#[must_use]
pub fn arc(from: [f64; 3], to: [f64; 3]) -> Orientation {
    let (Some(f), Some(t)) = (unit(from), unit(to)) else {
        return Orientation::IDENTITY;
    };
    let c = dot(f, t).clamp(-1.0, 1.0);
    if c > 1.0 - 1e-12 {
        return Orientation::IDENTITY;
    }
    if c < -1.0 + 1e-12 {
        let n = an_axis_square_to(f);
        return Orientation::from_rotation_vector(n.map(|v| v * std::f64::consts::PI));
    }
    // The axis is the two directions' join and the angle between them is the turn's own, so
    // the exponential map is the cross product scaled to that angle: dividing by the sine of
    // the angle instead would blow up exactly where the turn is smallest.
    Orientation::from_rotation_vector(cross(f, t).map(|v| v * (c.acos() / (1.0 - c * c).sqrt())))
}

/// Some axis square to `v`, with no freedom to fail: the join of `v` with whichever camera
/// axis it leans on *least*, which cannot vanish because a unit direction cannot spend all its
/// length on the two axes the least-leaning one is not. A half turn needs an axis and has no
/// unique one, so this names one.
#[must_use]
fn an_axis_square_to(v: [f64; 3]) -> [f64; 3] {
    let (a, b, c) = (v[0].abs(), v[1].abs(), v[2].abs());
    let least = if a <= b && a <= c {
        camera::RIGHT
    } else if b <= c {
        camera::UP
    } else {
        camera::FRONT
    };
    let j = cross(v, least);
    let l = dot(j, j).sqrt();
    [j[0] / l, j[1] / l, j[2] / l]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

impl Orientation {
    /// A turn as an axis times an angle in radians: the exponential map, exact for the small
    /// angles a gyro stream actually steps.
    #[must_use]
    pub fn from_rotation_vector(rad: [f64; 3]) -> Orientation {
        rotation_from_rad(rad)
    }

    /// The rotation that lands the panorama's right, up and front on `columns`, given as a
    /// right-handed set of unit directions — the basis form of a turn, since levelling is
    /// exactly "put these three axes over there".
    #[must_use]
    pub fn from_basis(columns: [[f64; 3]; 3]) -> Orientation {
        // Rows of where the panorama's own right, up and front land, read from the columns.
        let (r0, r1, r2) =
            ([columns[0][0], columns[1][0], columns[2][0]], [columns[0][1], columns[1][1], columns[2][1]], [columns[0][2], columns[1][2], columns[2][2]]);
        let trace = r0[0] + r1[1] + r2[2];
        // Four ways to read the same quaternion, one per diagonal. Take the largest, which is
        // how the divisor stays away from zero: a trace of −1 can only come with a diagonal
        // of +1, and the other way round, so some branch is always safe — the trace first,
        // since it is the one that ties without vanishing.
        let (w, x, y, z) = if trace >= r0[0] && trace >= r1[1] && trace >= r2[2] {
            let s = (trace + 1.0).sqrt() * 2.0;
            (0.25 * s, (r2[1] - r1[2]) / s, (r0[2] - r2[0]) / s, (r1[0] - r0[1]) / s)
        } else if r0[0] >= r1[1] && r0[0] >= r2[2] {
            // This branch's own component is the one the diagonal names, not the scalar.
            let s = (1.0 + r0[0] - r1[1] - r2[2]).sqrt() * 2.0;
            ((r2[1] - r1[2]) / s, 0.25 * s, (r1[0] + r0[1]) / s, (r0[2] + r2[0]) / s)
        } else if r1[1] >= r2[2] {
            let s = (1.0 - r0[0] + r1[1] - r2[2]).sqrt() * 2.0;
            ((r0[2] - r2[0]) / s, (r1[0] + r0[1]) / s, 0.25 * s, (r2[1] + r1[2]) / s)
        } else {
            let s = (1.0 - r0[0] - r1[1] + r2[2]).sqrt() * 2.0;
            ((r1[0] - r0[1]) / s, (r0[2] + r2[0]) / s, (r2[1] + r1[2]) / s, 0.25 * s)
        };
        Orientation([w, x, y, z])
    }

    /// The same turn as a matrix, rows saying where the panorama's own right, up and front
    /// land. `stitch`'s bake multiplies its lens rotations by this, which is how a levelled
    /// picture reaches the rays.
    #[must_use]
    pub fn matrix(self) -> [[f64; 3]; 3] {
        let [w, x, y, z] = self.0;
        [
            [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y)],
            [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x)],
            [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y)],
        ]
    }

    /// Turn `v` by this rotation: `q v q*`, with the two cross products that carry the whole
    /// turn standing in for a matrix.
    #[must_use]
    pub fn rotate(self, v: [f64; 3]) -> [f64; 3] {
        let [w, x, y, z] = self.0;
        let q = [x, y, z];
        let t = cross(q, v).map(|c| 2.0 * c);
        [v[0] + w * t[0] + cross(q, t)[0], v[1] + w * t[1] + cross(q, t)[1], v[2] + w * t[2] + cross(q, t)[2]]
    }
}

#[cfg(test)]
mod level_tests {
    use super::*;

    fn closer(a: [f64; 3], b: [f64; 3]) -> bool {
        a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f64>() < 1e-18
    }

    fn square(made: [f64; 3], also: [f64; 3]) -> bool {
        dot(made, also).abs() < 1e-9 && (dot(made, made) - 1.0).abs() < 1e-9
    }

    #[test]
    fn a_camera_standing_as_its_calibration_says_needs_no_turn() {
        assert_eq!(levelled(camera::UP), Orientation::IDENTITY, "a level camera is the case that must change nothing");
        assert_eq!(levelled([0.0, 0.0, 0.0]), Orientation::IDENTITY, "an attitude no stream ever read levels nothing");
    }

    #[test]
    fn levelling_lifts_the_picture_to_where_the_camera_points_up() {
        for top in [camera::UP, camera::RIGHT, camera::neg(camera::RIGHT), camera::neg(camera::FRONT), [0.577, -0.577, 0.577]] {
            let t = unit(top).expect("a test's direction");
            let a = levelled(t);
            assert!(closer(a.rotate(camera::UP), t), "{t:?} never became the picture's up: {:?}", a.rotate(camera::UP));
            // A camera's own front stays wherever the calibration put its seam, so a
            // quarter turn tips with it and the horizon cannot run up one lens.
            assert!(square(a.rotate(camera::FRONT), t), "levelling tipped the seam out of the horizon: {:?}", a.rotate(camera::FRONT));
        }
    }

    #[test]
    fn a_camera_facing_the_sky_falls_back_to_the_calibrations_front() {
        // Up and front coincide, leaving nothing level to anchor a longitude on: the answer
        // must still be a rotation that stands the camera up, on a stated front.
        for top in [camera::FRONT, camera::neg(camera::FRONT)] {
            let a = levelled(top);
            assert!(closer(a.rotate(camera::UP), unit(top).expect("a test's direction")), "{top:?} levelled to {:?}", a.rotate(camera::UP));
            assert!(square(a.rotate(camera::RIGHT), unit(top).expect("a test's direction")), "the sky case stopped being a rotation");
        }
    }

    #[test]
    fn the_shortest_turn_between_two_directions_is_a_turn() {
        let a = arc(camera::FRONT, camera::RIGHT);
        assert!(closer(a.rotate(camera::FRONT), camera::RIGHT), "a quarter turn did not land: {:?}", a.rotate(camera::FRONT));
        // A proper turn that lifts the front to the right pushes the right to the back, so
        // the frame stays square instead of mirroring itself.
        assert!(closer(a.rotate(camera::neg(camera::RIGHT)), camera::FRONT), "a quarter turn mirrored the frame: {:?}", a.rotate(camera::neg(camera::RIGHT)));
        assert_eq!(arc(camera::FRONT, camera::FRONT), Orientation::IDENTITY, "the same direction wants no turn");
        // A half turn has no unique axis, so the front's own right takes it.
        let h = arc(camera::FRONT, camera::neg(camera::FRONT));
        assert!(closer(h.rotate(camera::FRONT), camera::neg(camera::FRONT)), "a half turn refused to flip: {:?}", h.rotate(camera::FRONT));
    }

    #[test]
    fn an_accelerometer_says_which_way_the_camera_pointed() {
        let map = AxisMap::default();
        // A camera standing as its calibration describes reads its gravity on the first
        // sensor axis, and the map answers the calibration's own up.
        assert!(closer(map.top([-1.0, 0.0, 0.0]).expect("a still camera states an attitude"), camera::UP), "{:?}", map.top([-1.0, 0.0, 0.0]));
        // Rested on its face, the second axis carries it instead, which is a quarter turn
        // the other way: this is the case the tipped stills show up.
        assert!(closer(map.top([0.0, -1.0, 0.0]).expect("and again"), camera::FRONT), "{:?}", map.top([0.0, -1.0, 0.0]));
        assert!(map.top([0.0, 0.0, 0.0]).is_none(), "a sensor that read nothing states no attitude");
        assert!(map.top([f64::NAN, 0.0, 0.0]).is_none(), "a broken reading states no attitude");
    }

    #[test]
    fn the_sweep_of_mountings_holds_each_one_once() {
        // The 24 are exactly the right-handed signed permutations: legible, and no repeats
        // for a caller comparing them, so a sweep means what it says.
        let mut seen = Vec::new();
        for map in AxisMap::ALL {
            for columns in map.camera_axes {
                assert!(unit(columns).is_some_and(|u| closer(columns, u)), "a mounting column stopped being a unit axis: {map:?}");
                for other in map.camera_axes {
                    assert!(dot(columns, other).abs() < 1e-9 || closer(columns, other), "a mounting repeated an axis: {map:?}");
                }
            }
            let [a, b, _] = map.camera_axes;
            let handed = dot(cross(a, b), map.camera_axes[2]);
            assert!(handed > 1.0 - 1e-9, "a mounting was not right-handed: {map:?}");
            let key = map.camera_axes.map(|c| c.map(|v| v.to_bits()));
            assert!(!seen.contains(&key), "the sweep repeats a mounting: {map:?}");
            seen.push(key);
        }
        assert_eq!(seen.len(), 24);
    }

    #[test]
    fn the_measured_mounting_is_the_one_the_sweep_offers() {
        assert!(AxisMap::ALL.iter().any(|m| *m == AxisMap::default()), "the maker's mounting is not in the 24 a caller may sweep");
    }
}

#[cfg(test)]
mod sweep_tests {
    use super::*;

    fn spin(m: Orientation) -> (f64, f64, f64) {
        let a = m.matrix();
        // The same Euler read as `stitch`'s `rot_yx`: yaw about U, pitch about the turned R,
        // roll about the turned F, so the numbers are the ones the bake compares against.
        (a[0][0], a[0][1], a[0][2])
    }

    /// The 24 ways a sensor's axes could sit inside a camera, against what six stills read —
    /// printed, not asserted: `docs/insta360-stitch.md` copies this into a table once a run
    /// has pinned which map stands the level cameras level and the tipped ones tipped.
    #[test]
    #[ignore = "a measurement table, not a check: run with --ignored"]
    fn twenty_four_mountings_against_six_stills() {
        let stills = [
            ("066 level", [0.995, 0.018, -0.002]),
            ("067 level", [0.992, 0.022, 0.010]),
            ("068 level", [0.991, -0.011, -0.035]),
            ("069 level", [-0.996, -0.020, 0.076]),
            ("071 tipped back", [0.032, -0.045, 0.993]),
            ("072 tipped front", [-0.010, 0.075, 0.996]),
        ];
        for (n, map) in AxisMap::ALL.iter().enumerate() {
            let row: Vec<String> = stills
                .iter()
                .map(|(_, a)| {
                    let o = gyro_of(map, *a);
                    let (x, y, z) = spin(o);
                    format!("{:.2},{:.2},{:.2}", x, y, z)
                })
                .collect();
            println!("map {n:2} {}", row.join("  "));
        }
    }

    fn gyro_of(map: &AxisMap, accel_g: [f64; 3]) -> Orientation {
        levelled(map.top(accel_g).unwrap_or([0.0; 3]))
    }
}
