//! What a file's records say about the way it was held: the mean direction, the direction most
//! records agree on and the share that agree, and the turn `Settled` levelling would bake with
//! them. `insv_parity` grades the results; this explains them.
//!
//! ```sh
//! cargo run --release -p filmcraft-codecs --example attitude_probe -- [clip…]
//! ```
use std::sync::Arc;

use filmcraft_codecs::gyro::AxisMap;
use filmcraft_codecs::insta360;
use filmcraft_insta360 as insv;

fn main() -> Result<(), String> {
    let mut argv = std::env::args().skip(1);
    let clips: Vec<String> = if argv.len() == 0 { default_clips() } else { argv.by_ref().collect() };
    for path in clips {
        probe(&path)?;
    }
    Ok(())
}

/// The takes and stills the attitude work has been measured on.
fn default_clips() -> Vec<String> {
    let tests = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../insta360/tests");
    ["064", "065", "067", "069", "070"].into_iter().filter_map(|n| glob(&tests, &format!("*_{n}.ins*")).next()).map(|p| p.display().to_string()).collect()
}

fn glob(dir: &std::path::Path, pattern: &str) -> impl Iterator<Item = std::path::PathBuf> {
    let tail = pattern.trim_start_matches('*');
    std::fs::read_dir(dir)
        .map(|entries| {
            entries.flatten().map(|e| e.path()).filter(move |p| {
                p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(tail) && n.starts_with("IMG") == pattern.starts_with("IMG"))
            })
        })
        .into_iter()
        .flatten()
}

fn probe(path: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let meta = insv::parse(&Whole::from(bytes)).map_err(|e| format!("{path}: {e}"))?.ok_or_else(|| format!("{path}: no trailer"))?;
    let stream = &meta.samples();
    let Some(run) = stream.longest() else {
        println!("{path}: no readable records");
        return Ok(());
    };
    let held = run.dominant();
    println!(
        "{}: {} records over {} ms, mean {}, dominant {} agreeing {}",
        short(path),
        run.len(),
        run.span_us().unwrap_or_default() / 1_000,
        round3(run.mean_accel()),
        held.as_ref().map_or_else(|| "-".to_string(), |h| round3(Some(h.direction))),
        held.map_or(0.0, |h| h.agreement),
    );
    // The turn as the four numbers a bake key is made of, because that is what a caller sees.
    println!("  settled turn: {:?}", insta360::settled_attitude(stream, AxisMap::default()).map(|a| a.0.map(|v| (v * 1e5).round() / 1e5)));
    Ok(())
}

fn short(path: &str) -> String {
    path.rsplit_once(['/', '\\']).map_or_else(|| path.to_string(), |(_, n)| n.to_string())
}

/// Three decimals of a direction, which is all a reading of one gravity deserves.
fn round3(v: Option<[f64; 3]>) -> String {
    v.map_or_else(
        || "-".to_string(),
        |a| {
            let mut out = String::from("(");
            for (n, x) in a.iter().enumerate() {
                out.push_str(&format!("{}{:.3}", if n > 0 { ", " } else { "" }, x));
            }
            out + ")"
        },
    )
}

/// The whole file in memory, which is all a trailer read needs.
struct Whole(Arc<[u8]>);

impl From<Vec<u8>> for Whole {
    fn from(v: Vec<u8>) -> Self {
        Whole(v.into())
    }
}

impl insv::ByteSource for Whole {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let start = usize::try_from(offset).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;
        let want = start.checked_add(buf.len()).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "past the file"))?;
        buf.copy_from_slice(self.0.get(start..want).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short read"))?);
        Ok(())
    }
}
