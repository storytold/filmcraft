//! The inertial samples a recording's trailer carries beside its frames.
//!
//! What the camera's accelerometer and gyroscope saw is stored in the trailer as
//! thousands of fixed-rate [`SAMPLE_BYTES`]-byte records: a little-endian `u64`
//! timestamp in microseconds of camera uptime, then six little-endian `u16`s —
//! the accelerometer's three axes first, then the gyroscope's three — written in
//! offset binary, so the count [`SAMPLE_AT_REST`] is what a sensor at rest says.
//! Nothing marks where a stream begins, so one is recognised by its shape alone:
//! records that stand at the same pitch while their timestamps step by about a
//! millisecond, which is what [`scan`] looks for. The footage checked against
//! here steps 1000 µs apart with a little clock jitter on the way (a real take
//! dips to 969 µs), so a step outside [`MIN_SPACING_US`] to [`MAX_SPACING_US`] is
//! taken for the end of a stream rather than for a sample.
//!
//! The counts are not physical units. What turns them into units is the range the
//! chip was set to, which the chip knows and not these bytes: a range reaches
//! [`SAMPLE_AT_REST`] steps each way about rest, so `full scale / 32 768` is the
//! unit one count is worth — 1024 counts a g on a chip ranged to
//! [`ACCEL_FULL_SCALE_G`] g, 16.384 counts a degree-per-second on one ranged to
//! [`GYRO_FULL_SCALE_DPS`], and 65.536 on the same part at a quarter of the turn,
//! which is what a 500 dps figure means. [`Sample::accel_g`] and [`Sample::gyro_dps`]
//! do that arithmetic with the ranges a caller hands them, and it is the file's own
//! numbers that show the accelerometer's half of it is right: a camera lying still
//! reports one axis at `0x8000 − 1024`, which is a gravity at rest on a 32 g chip,
//! and the two axes beside it near zero.
//!
//! Which way each axis points inside a camera is the chip's and is not claimed
//! here, so a caller handing counts to its own stabiliser hands the ranges over
//! with them.
//!
//! A trailer's records are found wherever they are, so reading them costs a scan
//! of the trailer region a byte at a time, bounded per file by
//! [`SampleStream::is_truncated`]'s saying so: at most `MAX_SAMPLE_SCAN_BYTES` of
//! a region is searched, and at most `MAX_SAMPLE_RUNS` streams are taken from it.
//! Records cost 20 bytes apiece, so the bytes searched bound what a stream can
//! hold without a limit of its own.

use crate::{ByteSource, Result};

/// Bytes in one sample record.
pub const SAMPLE_BYTES: usize = 20;

/// How near a record's own direction has to be to count as agreeing with another: six degrees,
/// which is inside the wobble a hand-held camera shows a sensor while it stands still, and
/// outside the tilt a mount adds.
pub const DOMINANT_WITHIN_RAD: f64 = 6.0_f64.to_radians();
/// What every axis of a resting sensor reports: the bias of the offset-binary
/// counts. Taking it off leaves a range symmetric about zero whose ends are
/// `i16::MIN` and `i16::MAX`, one step apart.
pub const SAMPLE_AT_REST: u16 = 0x8000;
/// How far apart two samples of one stream may be, in microseconds, and still be
/// one stream: a millisecond's interval with room for a chip clock's jitter.
pub const MIN_SPACING_US: u64 = 900;
/// The other end of that band.
pub const MAX_SPACING_US: u64 = 1100;
/// The shortest run of records taken for a stream rather than for bytes that
/// happen to be shaped like one.
pub const MIN_SAMPLES: usize = 8;
/// The accelerometer full scale of the chip on the footage this was checked
/// against: 32 g, which is 1024 counts a g.
pub const ACCEL_FULL_SCALE_G: u16 = 32;
/// The gyroscope full scale of the chip on the footage this was checked against: 2000
/// degrees a second, which is 16.384 counts a degree-per-second. A file whose chip declares
/// another range can be told from its own samples — 65.536 counts a degree-per-second is the
/// same part ranged to 500 — and a caller that established one passes it to
/// [`Sample::gyro_dps`] instead of trusting this.
pub const GYRO_FULL_SCALE_DPS: u16 = 2000;

/// Most trailer bytes one file may cost in a search for samples.
const MAX_SAMPLE_SCAN_BYTES: u64 = 32 << 20;
/// Most streams one file's trailer may contribute.
const MAX_SAMPLE_RUNS: usize = 64;
/// How many counts a chip's range reaches each way about its at-rest reading.
const HALF_RANGE: f64 = 32_768.0;

/// One record's worth of what the camera felt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    /// When the sample was taken, in microseconds of camera uptime (the camera's
    /// own clock, not the clock of the picture it was taken beside).
    pub timestamp_us: u64,
    /// Raw accelerometer counts, the axes in the order the file carries them.
    pub accel: [u16; 3],
    /// Raw gyroscope counts, carrying the same bias.
    pub gyro: [u16; 3],
}

impl Sample {
    /// The record at the front of `bytes`, or `None` when they do not reach one
    /// [`SAMPLE_BYTES`] long.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let body = bytes.get(..SAMPLE_BYTES)?;
        let axes = |at| Some([u16_at(body, at)?, u16_at(body, at + 2)?, u16_at(body, at + 4)?]);
        Some(Sample { timestamp_us: u64_at(body, 0)?, accel: axes(8)?, gyro: axes(14)? })
    }

    /// g the accelerometer felt on `axis`, given the full scale its chip was
    /// ranged to. A range of `full_scale_g` reaches 32 768 steps each way about
    /// rest, so a whole g on a chip ranged to 32 g is 1024 counts. `axis` is 0, 1
    /// or 2; wider is clamped, a sensor having three.
    pub fn accel_g(&self, axis: usize, full_scale_g: u16) -> f64 {
        counts(self.accel[axis.min(2)]) as f64 * f64::from(full_scale_g) / HALF_RANGE
    }

    /// Degrees a second the gyroscope turned on `axis`, given the full scale its
    /// chip was ranged to: 16.384 counts a degree-per-second at 2000 dps, the
    /// range over 32 768 counts as it is for [`Sample::accel_g`].
    pub fn gyro_dps(&self, axis: usize, full_scale_dps: u16) -> f64 {
        counts(self.gyro[axis.min(2)]) as f64 * f64::from(full_scale_dps) / HALF_RANGE
    }

    /// How many g the accelerometer felt whatever direction they came from: the
    /// three axes combined, so a camera lying still reads one gravity however it
    /// is pointing, gravity having a size no one axis accounts for alone.
    pub fn accel_norm_g(&self, full_scale_g: u16) -> f64 {
        (0..3).map(|axis| self.accel_g(axis, full_scale_g).powi(2)).sum::<f64>().sqrt()
    }

    /// Whether `next` belongs to the same stream as this one: its timestamp a
    /// sample's interval later. A stream is only a stream while samples step so.
    fn continues(&self, next: &Self) -> bool {
        next.timestamp_us.checked_sub(self.timestamp_us).is_some_and(|gap| (MIN_SPACING_US..=MAX_SPACING_US).contains(&gap))
    }
}

/// A count with the offset-binary bias the file writes it with taken off, so that
/// rest is zero.
fn counts(count: u16) -> i32 {
    i32::from(count) - i32::from(SAMPLE_AT_REST)
}

/// One unbroken stream of samples, and where in the trailer region it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleRun {
    /// Offset of the run's first record, counted from where the trailer region
    /// starts. A camera leaves its streams wherever its chunks leave room, so
    /// the place is reported rather than assumed.
    pub region_offset: u64,
    samples: Vec<Sample>,
}

impl SampleRun {
    /// The run's samples, in the order the file wrote them.
    pub fn samples(&self) -> &[Sample] {
        &self.samples
    }

    /// How many samples the run holds.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Whether the run holds nothing, which one taken from a file never does.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// How far the stream spans, from its first timestamp to its last. `None`
    /// when it holds nothing, or when its clock ran backwards.
    pub fn span_us(&self) -> Option<u64> {
        match (self.samples.first(), self.samples.last()) {
            (Some(first), Some(last)) => last.timestamp_us.checked_sub(first.timestamp_us),
            _ => None,
        }
    }

    /// The mean of this stream's accelerometer readings, as a direction: the gravity
    /// the camera felt, along the sensor's own axes.
    ///
    /// A camera held still feels exactly one gravity along whichever way is up — the
    /// maker's chips write that as −1 g — so this names the vertical, and its *size*
    /// before the arithmetic says how much the camera moved while it read. `None` when the
    /// stream is empty or read nothing, which is an answer rather than an error. The
    /// full-scale range cancels in a direction, so this needs no calibration to state it,
    /// and the axes are the sensor's own: which camera axis each is is a device fact no file
    /// carries, which `craft` states in `docs/insta360-stitch.md`.
    #[must_use]
    pub fn mean_accel(&self) -> Option<[f64; 3]> {
        mean_accel(&self.samples)
    }

    /// How unwavering the camera sat through this stream: the length of the mean
    /// accelerometer reading over the mean of its lengths, so 1.0 is a camera whose
    /// gravity never moved — held still, or turning about a vertical axis — while a
    /// swing that kept adding to one axis and then another lands nearer zero.
    ///
    /// A levelling caller needs this, because a tipped-over camera and a camera that was
    /// being carried look alike to a mean acceleration alone — the first states an
    /// attitude, the second states nothing about one. `None` when the stream read nothing.
    #[must_use]
    pub fn steadiness(&self) -> Option<f64> {
        steadiness(&self.samples)
    }

    /// The direction most of this stream's records agree on, and how many of them do: see
    /// [`dominant`].
    #[must_use]
    pub fn dominant(&self) -> Option<Dominant> {
        dominant(&self.samples)
    }

    /// The records at or before `window_us` of the run's own clock, the most recent `max`
    /// of them: see [`until`].
    #[must_use]
    pub fn until(&self, window_us: u64, max: usize) -> &[Sample] {
        until(&self.samples, window_us, max)
    }
}

/// The direction a set of records mostly points, and the share of them that say so.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dominant {
    /// Unit length, in the sensor's own axes; which camera axis that is, no file states.
    pub direction: [f64; 3],
    /// The share of the records within [`DOMINANT_WITHIN_RAD`] of `direction`, from 0.0 to 1.0.
    pub agreement: f64,
}

/// Every stream of samples one file's trailer holds.
///
/// The runs do not overlap and are in the order they start, so walking them
/// walks the file and [`SampleStream::samples`] is in file order. A camera keeps a
/// rolling buffer, so a trailer can hold a short stale stretch beside a take's own
/// long one: a stabiliser wants [`SampleStream::longest`], which is the take's,
/// and a caller wanting everything — including what a chip left behind while it
/// idled between takes — asks for [`SampleStream::runs`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SampleStream {
    runs: Vec<SampleRun>,
    truncated: bool,
}

impl SampleStream {
    /// The streams the trailer holds, in the order they start and without
    /// overlaps.
    pub fn runs(&self) -> &[SampleRun] {
        &self.runs
    }

    /// Every sample the trailer holds, in the order the file wrote them. Empty
    /// when it holds none, which is what a take recorded with the sensors off
    /// says — an answer, not an error.
    pub fn samples(&self) -> impl Iterator<Item = &Sample> + '_ {
        self.runs.iter().flat_map(|run| run.samples.iter())
    }

    /// The longest stream, which is the take's own. `None` when there are none.
    pub fn longest(&self) -> Option<&SampleRun> {
        self.runs.iter().max_by_key(|run| run.len())
    }

    /// How many samples there are in all.
    pub fn len(&self) -> usize {
        self.runs.iter().map(SampleRun::len).sum()
    }

    /// Whether the trailer holds no samples.
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Which way the camera stood, from the longest stream: see [`SampleRun::mean_accel`].
    #[must_use]
    pub fn mean_accel(&self) -> Option<[f64; 3]> {
        self.longest().and_then(SampleRun::mean_accel)
    }

    /// The longest stream's dominant direction: see [`SampleRun::dominant`].
    #[must_use]
    pub fn dominant(&self) -> Option<Dominant> {
        self.longest().and_then(SampleRun::dominant)
    }

    /// The longest stream's steadiness: see [`SampleRun::steadiness`].
    #[must_use]
    pub fn steadiness(&self) -> Option<f64> {
        self.longest().and_then(SampleRun::steadiness)
    }

    /// Whether a limit stopped the search before the trailer region's end, so
    /// that what is here is all this reader found and not necessarily all the
    /// file has.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }
}

/// The sample streams inside `region_len` bytes of `src` from `region_at`: the
/// trailer region, read in one bounded pass and then searched a byte at a time.
pub(crate) fn scan(src: &dyn ByteSource, region_at: u64, region_len: u64) -> Result<SampleStream> {
    let searched = region_len.min(MAX_SAMPLE_SCAN_BYTES);
    // A region longer than what was searched, or than a target can address in
    // memory at all, is searched so far and reported as truncated, never as an
    // answer that looks finished.
    let window = usize::try_from(searched).unwrap_or(0);
    let mut bytes = vec![0u8; window];
    src.read_at(region_at, &mut bytes)?;
    let mut stream = SampleStream { truncated: searched < region_len, runs: Vec::new() };

    let mut at = 0usize;
    while at.saturating_add(MIN_SAMPLES * SAMPLE_BYTES) <= bytes.len() {
        if stream.runs.len() >= MAX_SAMPLE_RUNS {
            stream.truncated = true;
            break;
        }
        let seen = measure(&bytes, at);
        if seen >= MIN_SAMPLES {
            // Accepted, so the search resumes at its end: everything up to the
            // break has been said to be samples, and a run cannot start inside it.
            let end = at + seen * SAMPLE_BYTES;
            let samples = bytes.get(at..end).map(records).unwrap_or_default();
            stream.runs.push(SampleRun { region_offset: u64::try_from(at).unwrap_or(u64::MAX), samples });
            at = end;
        } else {
            at += 1;
        }
    }
    Ok(stream)
}

/// How many records standing [`SAMPLE_BYTES`] apart from `at` keep one stream's
/// step, counting the one at `at` itself.
fn measure(bytes: &[u8], at: usize) -> usize {
    let Some(mut previous) = bytes.get(at..).and_then(Sample::decode) else {
        return 0;
    };
    let mut seen = 1usize;
    loop {
        let Some(next) = seen.checked_mul(SAMPLE_BYTES).and_then(|step| at.checked_add(step)).and_then(|offset| bytes.get(offset..)).and_then(Sample::decode)
        else {
            return seen;
        };
        if !previous.continues(&next) {
            return seen;
        }
        previous = next;
        seen += 1;
    }
}

/// The records of `chunk`, each a whole [`SAMPLE_BYTES`] long, decoded in order.
fn records(chunk: &[u8]) -> Vec<Sample> {
    chunk.as_chunks::<SAMPLE_BYTES>().0.iter().filter_map(|record| Sample::decode(record)).collect()
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at.checked_add(size_of::<u16>())?)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at.checked_add(size_of::<u64>())?)?.try_into().ok()?))
}

/// The mean of `samples`' accelerometer readings, as a direction: which way the camera's
/// own down was, in the sensor's axes. See [`SampleRun::mean_accel`] for what a reading of
/// one gravity means and why no calibration is needed to state it.
#[must_use]
pub fn mean_accel(samples: &[Sample]) -> Option<[f64; 3]> {
    let mut sum = [0.0f64; 3];
    for sample in samples {
        for (axis, total) in sum.iter_mut().enumerate() {
            *total += f64::from(counts(sample.accel[axis]));
        }
    }
    let long = (sum[0] * sum[0] + sum[1] * sum[1] + sum[2] * sum[2]).sqrt();
    (long > 0.0).then(|| sum.map(|v| v / long))
}

/// How much of `samples`' acceleration survived averaging: the mean's length over the mean
/// of the individual lengths, so 1.0 is a camera that kept one direction while a carry that
/// added to one axis and then another lands nearer nothing. See [`SampleRun::steadiness`].
#[must_use]
pub fn steadiness(samples: &[Sample]) -> Option<f64> {
    let mut lengths = 0.0;
    let mut sum = [0.0f64; 3];
    for sample in samples {
        let mut square = 0.0;
        for (axis, total) in sum.iter_mut().enumerate() {
            let v = f64::from(counts(sample.accel[axis]));
            *total += v;
            square += v * v;
        }
        lengths += square.sqrt();
    }
    if samples.is_empty() || lengths == 0.0 {
        return None;
    }
    let count = samples.len() as f64;
    let of_the_mean = (sum[0] * sum[0] + sum[1] * sum[1] + sum[2] * sum[2]).sqrt() / count;
    Some(of_the_mean / (lengths / count))
}

/// The samples at or before `until_us`, the most recent `max` of them: what a camera froze
/// for one frame or one shutter.
///
/// A camera's buffer rolls, so for a still the readings that matter are the ones just before
/// the shutter and everything older belongs to whatever the head was doing then; a caller
/// asking about one frame asks the same question at that frame's own timestamp. `samples` must
/// be in the order the file wrote them, which is what [`SampleStream::samples`] and
/// [`SampleRun::samples`] return.
#[must_use]
pub fn until(samples: &[Sample], until_us: u64, max: usize) -> &[Sample] {
    let reach = samples.partition_point(|sample| sample.timestamp_us <= until_us);
    &samples[reach.saturating_sub(max)..reach]
}

/// The direction most of `samples` agree on, and how many of them do.
///
/// A median per axis weights a record once rather than by how hard it was shoved, so it names
/// "the way the camera was held" on a file that was held two ways — set down and then picked up,
/// or levelled and then tipped — where a mean splits the difference into a direction the camera
/// never pointed at all. `agreement` is the share of records within [`DOMINANT_WITHIN_RAD`] of
/// it: 1.0 is a camera that kept one pose, a fraction is a head that moved or a buffer that
/// spans two setups, and a caller wanting an attitude rather than a guess has to know which of
/// those it was handed. `None` when the records read no direction at all.
#[must_use]
pub fn dominant(samples: &[Sample]) -> Option<Dominant> {
    if samples.is_empty() {
        return None;
    }
    let mut direction = [0.0; 3];
    for (axis, out) in direction.iter_mut().enumerate() {
        let mut reads: Vec<f64> = samples.iter().map(|sample| f64::from(counts(sample.accel[axis]))).collect();
        reads.sort_unstable_by(|a, b| a.total_cmp(b));
        let mid = reads.len() / 2;
        *out = if reads.len() % 2 == 1 { reads[mid] } else { (reads[mid - 1] + reads[mid]) / 2.0 };
    }
    let long = (direction[0] * direction[0] + direction[1] * direction[1] + direction[2] * direction[2]).sqrt();
    if long == 0.0 {
        return None;
    }
    let direction = direction.map(|v| v / long);
    let mut within = 0usize;
    for sample in samples {
        let mut axes = [0.0; 3];
        let mut square = 0.0;
        for (axis, value) in axes.iter_mut().enumerate() {
            let v = f64::from(counts(sample.accel[axis]));
            *value = v;
            square += v * v;
        }
        let this = (square.sqrt()).max(f64::EPSILON);
        let dot = axes.iter().zip(direction).map(|(a, d)| a / this * d).sum::<f64>();
        if dot >= DOMINANT_WITHIN_RAD.cos() {
            within += 1;
        }
    }
    Some(Dominant { direction, agreement: within as f64 / samples.len() as f64 })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record: a timestamp, then accel xyz and gyro xyz, each count `value`
    /// steps away from rest.
    fn record(timestamp_us: u64, accel: [i32; 3], gyro: [i32; 3]) -> Vec<u8> {
        let mut r = timestamp_us.to_le_bytes().to_vec();
        for value in accel.into_iter().chain(gyro) {
            r.extend(u16::try_from(i32::from(SAMPLE_AT_REST) + value).expect("a count near rest").to_le_bytes());
        }
        r
    }

    /// `count` records a millisecond apart, every axis at rest.
    fn stream(first_us: u64, count: usize) -> Vec<u8> {
        let mut b = Vec::new();
        for n in 0..count {
            b.extend(record(first_us + u64::try_from(n).expect("a test's count fits") * 1000, [0; 3], [0; 3]));
        }
        b
    }

    #[test]
    fn window_at_or_before_holds_the_records_at_and_before_a_moment() {
        // Two thousand two hundred records a millisecond apart, which is how fast a camera's
        // buffer really rolls: the ones at or before 1.5 s are 1501 of them, and a window of
        // 400 keeps the most recent, down to and including the moment it was asked for.
        let bytes = stream(0, 2_200);
        let run = scanned(&bytes).longest().expect("one run").clone();
        let window = run.until(1_500_000, 400);
        assert_eq!(window.len(), 400, "a window shorter than the records before it truncated");
        assert_eq!(window.first().expect("the oldest kept").timestamp_us, 1_101_000, "the window was not the most recent");
        assert_eq!(window.last().expect("the newest kept").timestamp_us, 1_500_000, "the window missed the moment it was asked for");
        assert_eq!(run.until(50_000, 400).len(), 51, "a window longer than the records before it holds all of them");
        assert!(run.until(0, 0).is_empty(), "a window of no records held something");
    }

    fn scanned(bytes: &[u8]) -> SampleStream {
        scan(&bytes, 0, bytes.len() as u64).expect("a region of bytes always scans")
    }

    /// One stream of `accels`-reading samples, a millisecond apart.
    /// A stream long enough to be one whose samples read `accels` in turn, repeating.
    fn run(accels: &[[i32; 3]]) -> SampleRun {
        let mut bytes = Vec::new();
        // Repeating an empty list would never grow `bytes`, so an empty stream is built by
        // writing nothing and comes back as a run of no samples.
        if !accels.is_empty() {
            while bytes.len() / SAMPLE_BYTES < accels.len().max(MIN_SAMPLES) {
                for accel in accels {
                    bytes.extend(record((bytes.len() / SAMPLE_BYTES) as u64 * 1_000, *accel, [0; 3]));
                }
            }
        }
        scanned(&bytes).longest().cloned().unwrap_or(SampleRun { region_offset: 0, samples: Vec::new() })
    }

    #[test]
    fn a_pose_held_longer_wins_over_one_held_briefly() {
        // One camera level for two thousand records and on end for eight hundred: the mean of
        // the two points at a diagonal neither pose ever was, while the dominant direction names
        // the pose that was held longer and says what share of the records agree with it.
        let (level, tipped) = ([-1_024, 0, 0], [0, -1_024, 0]);
        let mut accels = vec![level; 2_000];
        accels.extend(vec![tipped; 800]);
        let held = run(&accels).dominant().expect("records pointing two ways still point mostly one");
        assert!(held.direction[0] < -0.99, "the shorter pose won: {:?}", held.direction);
        assert!((held.agreement - 2_000.0 / 2_800.0).abs() < 1e-9, "the agreeing share is not the held share: {}", held.agreement);
        // A camera that never moved is the same answer from either estimator, in full agreement.
        let still = run(&[level]);
        let one = still.dominant().expect("a level camera points down");
        assert!(one.agreement > 0.999, "a stream that never moved disagreed with itself: {}", one.agreement);
        assert!(one.direction[0] < -0.99, "{one:?}");
        assert_eq!(still.mean_accel().map(|a| a[0] < -0.99), Some(true), "the test's own level reading is upside down");
    }

    #[test]
    fn a_still_camera_reports_one_gravity_along_whichever_axis_points_up() {
        for axis in 0..3 {
            let mut a = [0; 3];
            a[axis] = 1024;
            let up = run(&[a, a, a]).mean_accel().unwrap();
            assert_eq!(up, [if axis == 0 { 1.0 } else { 0.0 }, if axis == 1 { 1.0 } else { 0.0 }, if axis == 2 { 1.0 } else { 0.0 }]);
        }
    }

    #[test]
    fn a_tilted_camera_reports_the_tilt_and_not_a_larger_gravity() {
        // Held at 45 degrees between two axes: still one gravity, in-between.
        let up = run(&[[1024, 1024, 0]]).mean_accel().unwrap();
        assert!(up[0].abs() - up[1].abs() < 1e-12 && up[0] > 0.0 && up[2].abs() < 1e-12, "{up:?}");
    }

    #[test]
    fn swinging_adds_to_the_reading_without_moving_its_axis_far() {
        let calm = run(&[[0, 0, 1024]]).mean_accel().unwrap();
        // Half the stream felt an extra g sideways while it moved.
        let shaken = run(&[[0, 0, 1024], [0, 1024, 1024]]).mean_accel().unwrap();
        assert!(shaken[2] < calm[2] && shaken[1] > 0.0, "{shaken:?} vs {calm:?}");
    }

    #[test]
    fn nothing_read_is_nothing_stated() {
        assert_eq!(run(&[]).mean_accel(), None);
        assert_eq!(run(&[[0, 0, 0], [0, 0, 0]]).mean_accel(), None, "a stream of rests says nothing about up");
    }

    /// The layout, decoded: a `u64` of microseconds, then accel x,y,z, then
    /// gyro x,y,z as little-endian offset-binary counts. Counts that differ on
    /// every axis come out in order, nothing crossed or reversed.
    #[test]
    fn decodes_the_twenty_byte_record() {
        let bytes = record(0x0102_0304_0506_0708, [-1024, 0, 512], [3, -2, 1]);
        assert_eq!(bytes.len(), SAMPLE_BYTES, "the layout is exactly one record");
        let s = Sample::decode(&bytes).expect("a record");
        assert_eq!(s.timestamp_us, 0x0102_0304_0506_0708);
        assert_eq!(s.accel, [SAMPLE_AT_REST - 1024, SAMPLE_AT_REST, SAMPLE_AT_REST + 512]);
        assert_eq!(s.gyro, [SAMPLE_AT_REST + 3, SAMPLE_AT_REST - 2, SAMPLE_AT_REST + 1]);
        // Bytes one short of a record decode to nothing rather than to part of a
        // record, so a region ending mid-record cannot invent one.
        assert_eq!(Sample::decode(&bytes[..SAMPLE_BYTES - 1]), None);
    }

    /// The arithmetic the file answers to: a camera lying still reports one axis
    /// at rest − 1024, which is one gravity on a chip ranged to 32 g.
    #[test]
    fn a_bias_of_0x8000_is_rest_and_a_standing_axis_is_one_gravity() {
        let s = Sample::decode(&record(1_000, [0, 0, -1024], [0, 0, 0])).expect("a record");
        assert_eq!(s.gyro, [SAMPLE_AT_REST; 3], "a still gyro reads its bias on every axis");
        assert!(s.accel_g(0, ACCEL_FULL_SCALE_G).abs() < 1e-9 && s.accel_g(1, ACCEL_FULL_SCALE_G).abs() < 1e-9, "the axes beside it read nothing");
        assert!((s.accel_g(2, ACCEL_FULL_SCALE_G) + 1.0).abs() < 1e-9, "z carries the gravity, at rest − 1024 = -1 g");
        assert!((s.accel_norm_g(ACCEL_FULL_SCALE_G) - 1.0).abs() < 1e-9, "standing still, the norm is one gravity");
        assert!(s.gyro_dps(0, GYRO_FULL_SCALE_DPS).abs() < 1e-9 && s.gyro_dps(2, GYRO_FULL_SCALE_DPS).abs() < 1e-9);
        // The scale belongs to the chip, so the same count is half the g on a 16 g
        // range and twice as much on a 4 g one.
        assert!((s.accel_g(2, ACCEL_FULL_SCALE_G / 2) + 0.5).abs() < 1e-9);
        assert!((s.accel_g(2, ACCEL_FULL_SCALE_G / 8) + 0.125).abs() < 1e-9);
        // A count is worth its range over 32 768, so 1024 counts is one g on a
        // 32 g chip — and 62.5 dps on one gyro ranged to 2000 dps.
        let q = Sample::decode(&record(0, [1024; 3], [1024; 3])).expect("a record");
        assert!((q.accel_g(0, ACCEL_FULL_SCALE_G) - 1.0).abs() < 1e-9);
        assert!((q.accel_g(0, 4) - 0.125).abs() < 1e-9);
        assert!((q.gyro_dps(0, GYRO_FULL_SCALE_DPS) - 62.5).abs() < 1e-9);
        // More axes than a sensor has clamp to the last of its three.
        assert!((s.accel_g(99, ACCEL_FULL_SCALE_G) + 1.0).abs() < 1e-9);
    }

    /// Records that run to the very last byte of a region all count: a stream is
    /// cut where the region ends, not where a reader expects something after it.
    #[test]
    fn a_run_stops_at_the_end_of_the_region() {
        let bytes = stream(1_000, MIN_SAMPLES + 4);
        let found = scanned(&bytes);
        assert_eq!(found.len(), MIN_SAMPLES + 4, "every record in the region is a sample");
        assert_eq!(found.samples().count(), found.len());
        assert_eq!(found.runs().len(), 1, "the records are one stream");
        assert!(!found.is_truncated(), "a region this size is searched whole");
        assert_eq!(found.longest().and_then(SampleRun::span_us), Some(u64::try_from(MIN_SAMPLES + 3).expect("fits") * 1000));

        // The same records with the last one chopped in half: what is whole of a
        // record counts, and the reader does not run past the end for the rest.
        let cut = &bytes[..bytes.len() - 10];
        assert_eq!(scanned(cut).len(), MIN_SAMPLES + 3);

        // The shortest thing a region can hold that is a stream, and one byte
        // less of it, which is not.
        let whole = stream(1_000, MIN_SAMPLES);
        assert_eq!(scanned(&whole).len(), MIN_SAMPLES);
        let short = whole[..whole.len() - 1].to_vec();
        assert!(scanned(&short).is_empty(), "eight records minus a byte is seven and a bit");
    }

    #[test]
    fn junk_holds_no_stream() {
        // Counts that look plausible while their timestamps wander.
        let mut bytes = vec![0u8; SAMPLE_BYTES * 64];
        for (n, b) in bytes.iter_mut().enumerate() {
            *b = (n * 7 + 3) as u8;
        }
        let found = scanned(&bytes);
        assert!(found.is_empty() && found.longest().is_none() && found.samples().next().is_none());
        assert!(!found.is_truncated(), "a region too short to hold a stream was searched whole");

        // Too few records to tell a stream from bytes shaped like one, and the
        // same bytes with one more record, which is one.
        assert!(scanned(&stream(5_000_000, MIN_SAMPLES - 1)).is_empty());
        assert_eq!(scanned(&stream(5_000_000, MIN_SAMPLES)).len(), MIN_SAMPLES);
        // Nothing at all, and a region the file cannot supply its bytes for.
        assert!(scanned(&[]).is_empty());
        assert!(scan(&&[][..], 0, 0).is_ok_and(|s| s.is_empty()));
    }

    /// A stream is what its step makes it: a gap ends one and starts another, and
    /// one that begins off a record boundary is found all the same, because a
    /// camera's streams need not be aligned with anything a reader can predict.
    #[test]
    fn streams_break_at_a_gap_and_need_no_alignment() {
        let mut bytes = stream(1_000, MIN_SAMPLES);
        bytes.extend(record(1_000 + u64::try_from(MIN_SAMPLES).expect("fits") * 1_051_000, [0; 3], [0; 3]));
        bytes.extend(stream(1_000 + u64::try_from(MIN_SAMPLES + 1).expect("fits") * 1000, MIN_SAMPLES));
        let found = scanned(&bytes);
        assert_eq!(found.runs().iter().map(SampleRun::len).collect::<Vec<_>>(), vec![MIN_SAMPLES, MIN_SAMPLES], "a step outside the band ends a stream");
        assert_eq!(found.samples().count(), found.len(), "walking the runs is walking the file");
        assert!(
            found.runs().windows(2).all(|w| w[0].region_offset + u64::try_from(w[0].len() * SAMPLE_BYTES).expect("fits") <= w[1].region_offset),
            "the runs do not overlap"
        );

        // The same bytes pushed a byte in — which is how a camera's own padding
        // leaves them — is the same pair of streams a byte further along.
        let mut padded = vec![0xA5];
        padded.extend(&bytes);
        let shifted = scanned(&padded);
        assert_eq!(
            shifted.samples().map(|s| s.timestamp_us).collect::<Vec<_>>(),
            found.samples().map(|s| s.timestamp_us).collect::<Vec<_>>(),
            "an unaligned stream is still one, the search being a byte at a time"
        );
        assert!(shifted.runs().iter().zip(found.runs()).all(|(s, f)| s.region_offset == f.region_offset + 1), "offsets are places in the file");
    }

    /// The bounds that make a hostile region cost a check rather than memory: a
    /// stream running past what is searched is reported as what it is, and the
    /// most a file may contribute of them is bounded too.
    #[test]
    fn a_stream_past_the_searched_bytes_is_reported_as_incomplete() {
        let records = usize::try_from(MAX_SAMPLE_SCAN_BYTES / SAMPLE_BYTES as u64).expect("the cap fits a usize") + MIN_SAMPLES;
        let bytes: Vec<u8> = (0..records).flat_map(|n| record(u64::try_from(n).expect("fits") * 1000, [0; 3], [0; 3])).collect();
        let found = scanned(&bytes);
        assert!(found.samples().count() <= records, "no more samples than the bytes searched can hold");
        assert!(found.samples().count() + SAMPLE_BYTES >= records, "the whole searched region decoded: {}", found.samples().count());
        assert!(found.is_truncated(), "a stream that ran past the bytes searched says so rather than looking complete");
        assert_eq!(found.runs().len(), 1, "it is one stream, cut short");
    }

    /// Hostile bytes must never panic and never invent a stream out of nothing:
    /// every single-byte mutation and every truncation of a region holding one
    /// scans cleanly and stays inside what it claims.
    #[test]
    fn mutated_and_truncated_regions_never_panic() {
        let mut good = vec![0u8; 37]; // whatever the camera aligned before the stream
        good.extend(stream(2_000, MIN_SAMPLES * 3));
        good.extend(vec![0xff; 21]);
        for i in 0..good.len() {
            for delta in [1u8, 0x80, 0xff] {
                let mut b = good.clone();
                b[i] = b[i].wrapping_add(delta);
                let r = std::panic::catch_unwind(|| {
                    let s = scanned(&b);
                    assert!(s.samples().count() == s.len(), "the runs are walked once, not counted twice");
                    assert!(s.runs().iter().all(|run| run.len() >= MIN_SAMPLES), "nothing shorter than a stream is called one");
                    assert!(s.len() * SAMPLE_BYTES <= b.len(), "a scan cannot invent more samples than the region holds bytes for");
                    s.runs().len()
                });
                assert!(r.is_ok(), "panic on mutation at byte {i} +{delta}");
            }
        }
        for n in 0..good.len() {
            let b = good[..n].to_vec();
            assert!(std::panic::catch_unwind(|| scanned(&b)).is_ok(), "panic at truncation {n}");
        }
    }

    /// A region longer than the source, or starting past its end, is the crate's
    /// ordinary error and never a panic.
    #[test]
    fn a_region_past_the_end_of_the_source_is_an_error() {
        let bytes = stream(1_000, MIN_SAMPLES);
        assert!(scan(&bytes, 0, bytes.len() as u64 + SAMPLE_BYTES as u64).is_err());
        assert!(scan(&bytes, 1, bytes.len() as u64 - 1).is_ok(), "a region inside the source reads");
        assert_eq!(scan(&bytes, bytes.len() as u64, 0).expect("no bytes to read").len(), 0);
    }
}
