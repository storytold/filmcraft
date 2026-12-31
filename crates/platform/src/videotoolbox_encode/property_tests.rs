//! What a session may be told. A property changes how the encoder's firmware works, and some of them have hung it in
//! long exports, so the list is held here and the keys of the buffered variable bitrate mode may not be named at all.

use std::sync::PoisonError;

use super::{PROPERTIES_SET, VtConfig, VtEncoder, VtProfile, VtRate};

/// Every property a session is ever told. A new one is added here on purpose, after it has been judged on its own.
const KNOWN: [&str; 12] = [
    "AllowFrameReordering",
    "AllowOpenGOP",
    "AverageBitRate",
    "ColorPrimaries",
    "ConstantBitRate",
    "DataRateLimits",
    "ExpectedFrameRate",
    "MaxKeyFrameInterval",
    "ProfileLevel",
    "RealTime",
    "TransferFunction",
    "YCbCrMatrix",
];

/// The keys that must not be named anywhere, spelled in two halves so that this file passes its own search.
fn forbidden() -> [String; 5] {
    [["Variable", "BitRate"], ["VBVMax", "BitRate"], ["VBVBuffer", "Duration"], ["SpatialAdaptive", "QPLevel"], ["CalculateMeanSquared", "Error"]]
        .map(|halves| halves.concat())
}

#[test]
fn every_property_set_on_a_session_is_a_known_one() {
    let profiles = [VtProfile::Baseline, VtProfile::Main, VtProfile::High, VtProfile::HevcMain];
    let rates = [VtRate::Cbr { kbps: 2000 }, VtRate::Vbr { target_kbps: 2000, max_kbps: 3000 }];
    let mut opened = 0;
    for profile in profiles {
        for rate in rates {
            let config = VtConfig { width: 320, height: 180, timescale: 25, frame_duration: 1, keyframe_interval: 50, profile, rate };
            let Ok(mut vt) = VtEncoder::new(config) else { continue };
            vt.encode(0, &[96; 320 * 180], &[128; 160 * 90], &[128; 160 * 90]).expect("encode");
            vt.flush().expect("flush");
            opened += 1;
        }
    }
    if opened == 0 {
        eprintln!("SKIPPED: no VideoToolbox hardware encoder");
        return;
    }
    let set = PROPERTIES_SET.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(set.contains("AverageBitRate") && set.contains("DataRateLimits"), "{set:?}");
    for name in &set {
        assert!(KNOWN.contains(&name.as_str()), "a session was told {name}");
    }
}

/// Without hardware too: no source file of the crate names one of the keys.
#[test]
fn no_source_file_names_a_key_of_the_buffered_variable_rate() {
    let mut folders = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
    let mut read = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).expect("a source folder") {
            let path = entry.expect("a source file").path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).expect("read a source file");
                read += 1;
                for key in forbidden() {
                    assert!(!text.contains(&key), "{} names {key}", path.display());
                }
            }
        }
    }
    assert!(read > 10, "{read} files read");
}
