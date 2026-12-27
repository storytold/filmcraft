//! Probe the MetaDataSDK from the command line:
//!
//! ```text
//! cargo run -p filmcraft-metadatasdk --example md_probe -- VID_....insv
//! ```
//!
//! Prints the camera identity, the gyro stream's size and first samples and
//! the GPS fixes — the phase-0 check that the parser works on a real insv.

use std::{path::PathBuf, process::ExitCode};

use filmcraft_metadatasdk::{self as metadatasdk, ParsedMeta};

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!("usage: md_probe <file.insv>");
        return ExitCode::FAILURE;
    };
    println!("metadatasdk linked: {}", metadatasdk::available());
    if !metadatasdk::available() {
        eprintln!("set INSTA360_METADATASDK_DIR to an extracted package and rebuild");
        return ExitCode::FAILURE;
    }
    match metadatasdk::parse(&path) {
        Ok(meta) => {
            print(&meta);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("md_probe: {e}");
            ExitCode::FAILURE
        }
    }
}

fn print(meta: &ParsedMeta) {
    println!("camera:      {}", meta.camera_type);
    println!("firmware:    {}", meta.fireware_version);
    println!("serial:      {}", meta.serial_number);
    println!("video first ts: {} µs", meta.first_timestamp_us);
    println!("gyro samples:  {}", meta.gyro.len());
    for (i, s) in meta.gyro.iter().take(5).enumerate() {
        println!(
            "  [{i}] ts={} µs  accel=[{:.4} {:.4} {:.4}]  rot=[{:.6} {:.6} {:.6}]",
            s.timestamp_us, s.acceleration[0], s.acceleration[1], s.acceleration[2], s.rotation[0], s.rotation[1], s.rotation[2]
        );
    }
    println!("gps fixes:  {}", meta.gps.len());
    for (i, s) in meta.gps.iter().take(3).enumerate() {
        println!("  [{i}] ts={} µs  lat={:.6}{}  lon={:.6}{}  alt={:.1} m", s.timestamp_us, s.latitude, s.north_south, s.longitude, s.east_west, s.altitude);
    }
    // The phase-5 clock probes: the sample spacing tells the timestamp unit,
    // the ends tell where the gyro stream sits relative to the video.
    if let (Some(first), Some(last)) = (meta.gyro.first(), meta.gyro.last()) {
        let n = meta.gyro.len();
        let mut deltas = Vec::with_capacity(n.saturating_sub(1));
        for w in meta.gyro.windows(2) {
            deltas.push(w[1].timestamp_us - w[0].timestamp_us);
        }
        deltas.sort_unstable();
        let median = deltas[deltas.len() / 2];
        let gmax = meta.gyro.iter().map(|s| s.acceleration.iter().fold(0.0f64, |a, b| a.max(b.abs()))).fold(0.0f64, f64::max);
        println!("gyro span:    {} .. {} ({} samples)", first.timestamp_us, last.timestamp_us, n);
        println!("spacing:      median {} ts-units between samples; accel max |component| {gmax:.3}", median);
    }
}
