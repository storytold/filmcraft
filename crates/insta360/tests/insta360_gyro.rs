//! Insta360 motion records on real camera footage, when files are on this machine.
//!
//! Never downloads. Point `FILMCRAFT_INSTA360_SAMPLES` at a directory of camera
//! files (`.insv`, `.lrv`, `.insp`), or `FILMCRAFT_INSV` — the variable the
//! container tests use — at one file, whose folder is then the directory. Without
//! either, every test here prints SKIPPED.
//!
//! What is checked are relations the format and the world guarantee, not the
//! vendor's numbers: a take's stream is long, its timestamps only ever advance by
//! about a millisecond, and a camera that spends a take lying still feels one
//! gravity. Two further checks compare this reader with evidence elsewhere — an
//! original and the proxy beside it went past the same chip ticks, and where a
//! `*_gyro.csv` extract printed by a shape scan sharing no code with this crate
//! lies next to a recording, the two readings of the same bytes must agree.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use filmcraft_insta360::{
    ACCEL_FULL_SCALE_G, ByteSource, GYRO_FULL_SCALE_DPS, MAX_SPACING_US, MIN_SPACING_US, Meta, SAMPLE_AT_REST, Sample, SampleStream, parse,
};

/// The directory of footage, or `None` when this machine holds none.
fn footage() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("FILMCRAFT_INSTA360_SAMPLES").filter(|d| !d.is_empty()).map(PathBuf::from) {
        return dir.is_dir().then_some(dir);
    }
    std::env::var_os("FILMCRAFT_INSV").map(PathBuf::from).filter(|f| f.is_file()).and_then(|f| f.parent().map(Path::to_path_buf)).filter(|d| d.is_dir())
}

/// One camera file and what its trailer says about it.
struct Tape {
    path: PathBuf,
    meta: Meta,
}

impl Tape {
    /// The motion records, which `parse` decoded while it read the trailer: taking
    /// them out costs no I/O.
    fn stream(&self) -> &SampleStream {
        self.meta.samples()
    }
}

/// Every camera file of `dir` whose trailer this crate reads, so a caller
/// pointing at a folder of everything gets only what is its business.
fn tapes(dir: &Path) -> Vec<Tape> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{dir:?}: {e}")).filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.retain(|p| p.is_file() && matches!(p.extension().and_then(|e| e.to_str()), Some("insv" | "lrv" | "insp")));
    entries.sort();
    entries
        .iter()
        .map(|path| {
            let meta = parse(&FileSrc::open(path))
                .unwrap_or_else(|e| panic!("{path:?}: trailer: {e}"))
                .unwrap_or_else(|| panic!("{path:?}: a camera file whose trailer this crate cannot read"));
            Tape { path: path.clone(), meta }
        })
        .collect()
}

/// A file, read at positions the byte source is asked for.
struct FileSrc(Mutex<File>);

impl FileSrc {
    fn open(path: &Path) -> Self {
        FileSrc(Mutex::new(File::open(path).unwrap_or_else(|e| panic!("{path:?}: {e}"))))
    }
}

impl ByteSource for FileSrc {
    fn len(&self) -> u64 {
        self.0.lock().expect("an uncontested file").metadata().expect("metadata").len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let mut file = self.0.lock().map_err(|_| std::io::Error::other("byte source in use"))?;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buf)
    }
}

#[test]
fn real_footage_streams_step_and_stay_in_order() {
    let Some(dir) = footage() else {
        eprintln!("SKIPPED: set FILMCRAFT_INSTA360_SAMPLES to a directory of camera files");
        return;
    };
    let tapes = tapes(&dir);
    assert!(!tapes.is_empty(), "{dir:?} holds no .insv, .lrv or .insp for this reader");
    for tape in &tapes {
        let stream = tape.stream();
        let run = stream.longest().unwrap_or_else(|| panic!("{:?}: a trailer holding no stream of motion samples", tape.path));
        assert!(run.len() > 1000, "{:?}: {} samples is less stream than a recording carries", tape.path, run.len());
        assert!(!stream.is_truncated(), "{:?}: a trailer bigger than this reader searches", tape.path);

        // Time only goes forwards, one sample's interval at a time, and the
        // middle of those intervals is the sampler's rate rather than anything
        // else's — which is what a reader that had the record layout wrong loses.
        let stamps: Vec<u64> = run.samples().iter().map(|s| s.timestamp_us).collect();
        assert!(stamps.windows(2).all(|pair| pair[0] < pair[1]), "{:?}: a stream whose samples do not advance", tape.path);
        let gaps: Vec<u64> = stamps.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert!(gaps.iter().all(|gap| (MIN_SPACING_US..=MAX_SPACING_US).contains(gap)), "{:?}: a step outside the band, so a broken stream", tape.path);
        let typical = median_u64(&gaps);
        assert!(typical.abs_diff(1000) <= 50, "{:?}: samples a millisecond apart, {typical} µs at the middle", tape.path);

        // Read as a chip's ranges, the counts say a camera lying on a table feels
        // gravity: one g, in whichever axis holds it. Median, because a take holds
        // motion too and rest is what most of it is.
        let norms: Vec<f64> = run.samples().iter().map(|s| s.accel_norm_g(ACCEL_FULL_SCALE_G)).collect();
        let resting = median(&norms);
        assert!((resting - 1.0).abs() <= 0.05, "{:?}: a camera at rest reads one gravity, not {resting}", tape.path);
        assert!(norms.iter().all(|n| n.is_finite() && *n < 2.0 * f64::from(ACCEL_FULL_SCALE_G)), "{:?}: accelerometer past the range the chip has", tape.path);

        // And the gyro turns by amounts a handheld take has, not by the whole of
        // its range, which is what reading counts from the wrong place gives.
        let spins: Vec<f64> = run.samples().iter().map(|s| (0..3).map(|a| s.gyro_dps(a, GYRO_FULL_SCALE_DPS).powi(2)).sum::<f64>().sqrt()).collect();
        let turning = median(&spins);
        assert!(turning < f64::from(GYRO_FULL_SCALE_DPS) / 4.0, "{:?}: {turning} dps of turn at the middle is more than a take should have", tape.path);
    }
}

#[test]
fn real_footage_pairs_carry_one_stream() {
    let Some(dir) = footage() else {
        eprintln!("SKIPPED: set FILMCRAFT_INSTA360_SAMPLES to a directory of camera files");
        return;
    };
    // The camera writes the moment a recording began into every file's name, so the
    // two files of one take are recognisable here without trusting either's own
    // account of the other.
    let mut takes: BTreeMap<String, Vec<Tape>> = BTreeMap::new();
    for tape in tapes(&dir) {
        if let Some(take) = take_of(&tape.path) {
            takes.entry(take).or_default().push(tape);
        }
    }
    let mut compared = 0;
    for (take, files) in &takes {
        let streams: Vec<(String, Vec<Sample>)> = files
            .iter()
            .filter(|t| matches!(t.path.extension().and_then(|e| e.to_str()), Some("insv" | "lrv")))
            .map(|t| {
                let kind = t.path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_string();
                (kind, t.stream().longest().expect("a stream").samples().to_vec())
            })
            .collect();
        for (kind, samples) in &streams {
            for (other, theirs) in &streams {
                if kind != other {
                    assert_eq!(theirs, samples, "{take}: files of two kinds, made by a chip that went round once, holding different streams");
                    compared += 1;
                }
            }
        }
    }
    if compared == 0 {
        eprintln!("SKIPPED pairing: {dir:?} holds no take with both an original and a proxy");
    } else {
        eprintln!("{compared} pairings of take checked");
    }
}

/// The take a camera file belongs to: the date and time its name carries, which
/// every file of one recording shares. `None` for a name shaped like nothing.
fn take_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let fields: Vec<&str> = name.split('_').collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (fields.len() >= 3 && digits(fields[1]) && digits(fields[2])).then(|| format!("{}_{}", fields[1], fields[2]))
}

#[test]
fn real_footage_agrees_with_the_sidecar_extracts() {
    let Some(dir) = footage() else {
        eprintln!("SKIPPED: set FILMCRAFT_INSTA360_SAMPLES to a directory of camera files");
        return;
    };
    let mut compared = 0;
    let mut unsided = 0;
    for tape in tapes(&dir) {
        let stem = tape.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let sidecar = tape.path.with_file_name(format!("{stem}_gyro.csv"));
        let Ok(text) = std::fs::read_to_string(&sidecar) else {
            unsided += 1;
            continue;
        };
        let printed = tape.stream().longest().expect("a stream").samples().to_vec();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("ts_us,a0,a1,a2,a3,a4,a5"), "{sidecar:?}: a table this test reads names its columns");
        let extract: Vec<Sample> = lines.filter(|line| !line.is_empty()).map(|line| extract_row(line, &sidecar)).collect();
        assert_eq!(
            extract.len(),
            printed.len(),
            "{:?}: this reader found {} samples where a scan sharing no code printed {}",
            tape.path,
            printed.len(),
            extract.len()
        );
        assert_eq!(extract, printed, "{:?}: reader and scan disagree on which stream a take's is, or what it holds", tape.path);
        compared += 1;
    }
    let outcome = if compared > 0 { format!("{compared} files compared with their extracts") } else { "nothing to compare".to_string() };
    eprintln!("{outcome}: {unsided} files held no sidecar to check against");
}

/// One row of an extract: a timestamp then six counts with the at-rest bias taken
/// off, the extract's way of saying a resting sensor reads zero. Putting the bias
/// back is what makes the two lists comparable.
fn extract_row(line: &str, sidecar: &Path) -> Sample {
    let fields: Vec<&str> = line.split(',').collect();
    assert_eq!(fields.len(), 7, "{sidecar:?}: {line} is not seven columns");
    let count = |at: usize| {
        let signed: i32 = fields[at].parse().unwrap_or_else(|e| panic!("{sidecar:?}: {} is not a count: {e}", fields[at]));
        u16::try_from(signed + i32::from(SAMPLE_AT_REST)).unwrap_or_else(|_| panic!("{sidecar:?}: {signed} is off the end of a 16-bit count"))
    };
    Sample {
        timestamp_us: fields[0].parse().unwrap_or_else(|e| panic!("{sidecar:?}: {} is not a timestamp: {e}", fields[0])),
        accel: [count(1), count(2), count(3)],
        gyro: [count(4), count(5), count(6)],
    }
}

/// The middle value of `values`: what "typical" has to mean where a take holds
/// motion as well as rest.
fn median(values: &[f64]) -> f64 {
    assert!(!values.is_empty(), "a middle needs values to be in");
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[sorted.len() / 2]
}

/// The same for counts, whose order needs no help to be total.
fn median_u64(values: &[u64]) -> u64 {
    assert!(!values.is_empty(), "a middle needs values to be in");
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}
