//! Intel Quick Sync Video encoder probe, export, and configuration tests.

#![cfg(any(target_os = "windows", all(target_os = "linux", target_pointer_width = "64")))]

use filmcraft_export::{ExportSettings, Format, HardwareEncoding};
use filmcraft_platform::qsv::export::factory;
use filmcraft_platform::qsv::{Codec, INTEL_VENDOR_ID, probe_adapter};
use filmcraft_time::FrameRate;

#[test]
fn intel_vendor_id_constant() {
    // Whatever GPUs this machine has, the probe hands back an Intel adapter or none.
    if let Ok(Some(adapter)) = probe_adapter() {
        assert_eq!(adapter.vendor_id, INTEL_VENDOR_ID, "{}", adapter.name);
    }
}

#[test]
fn probe_does_not_panic() {
    // Probing for an Intel GPU on any machine must return a Result and never panic
    let result = probe_adapter();
    assert!(result.is_ok(), "Intel GPU probe failed: {:?}", result.err());
}

#[test]
fn codec_properties() {
    // Declines and errors name the codec, so each one needs a name of its own.
    let names = [Codec::H264, Codec::Hevc, Codec::Av1].map(Codec::name);
    for (i, name) in names.iter().enumerate() {
        assert!(!name.is_empty());
        assert!(!names[i + 1..].contains(name), "two codecs are called {name}");
    }
}

#[test]
fn qsv_factory_declines_when_not_requested() {
    let s = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Off, ..Default::default() };
    let res = factory(Format::H264, 1920, 1080, FrameRate::new(30, 1), &s);
    assert!(res.is_none(), "factory should decline when hardware encoding is Off");
}

#[test]
fn qsv_factory_declines_unsupported_formats() {
    let s = ExportSettings { format: Format::ProRes, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
    let res = factory(Format::ProRes, 1920, 1080, FrameRate::new(30, 1), &s);
    assert!(res.is_none(), "factory should decline ProRes");
}

#[test]
fn qsv_probes_do_not_panic() {
    let _ = filmcraft_platform::qsv::hevc_available();
    let _ = filmcraft_platform::qsv::hevc_hdr_available();
    let _ = filmcraft_platform::qsv::av1_available();
    let _ = filmcraft_platform::qsv::av1_hdr_available();
    filmcraft_platform::qsv::warm_hevc_probe();
    filmcraft_platform::qsv::warm_av1_probe();
}

/// Start-up asks for both codecs at once; two open sessions crashed Intel's encoder runtime.
#[test]
fn qsv_hevc_and_av1_probes_run_together() {
    std::thread::scope(|s| {
        s.spawn(filmcraft_platform::qsv::hevc_available);
        s.spawn(filmcraft_platform::qsv::av1_available);
    });
}

#[cfg(target_os = "windows")]
#[test]
fn qsv_h264_emits_all_submitted_frames() {
    use filmcraft_export::EncoderFrame;

    let (width, height) = (640, 360);
    let s = ExportSettings { format: Format::H264, hardware_encoding: HardwareEncoding::Auto, ..Default::default() };
    let Some(encoder) = factory(Format::H264, width, height, FrameRate::new(30, 1), &s) else {
        eprintln!("QSV H.264 session unavailable on this host");
        return;
    };
    let mut encoder = encoder.expect("open QSV H.264 encoder");
    let rgba = vec![255; (width * height * 4) as usize];
    let frame_count = 8;
    let mut packets = Vec::new();
    for index in 0..frame_count {
        packets.extend(encoder.encode(&EncoderFrame { width, height, rgba: &rgba, hdr: None, index: index as u64 }).expect("encode QSV H.264 frame"));
    }
    packets.extend(encoder.flush().expect("drain QSV H.264 encoder"));
    assert_eq!(packets.len(), frame_count);
    assert!(packets.iter().all(|packet| !packet.data.is_empty()));
    assert!(packets.iter().any(|packet| packet.key));
}

#[cfg(not(target_os = "windows"))]
#[test]
fn non_windows_qsv_probes_report_unavailable() {
    assert!(!filmcraft_platform::qsv::hevc_available());
    assert!(!filmcraft_platform::qsv::hevc_hdr_available());
    assert!(!filmcraft_platform::qsv::av1_available());
    assert!(!filmcraft_platform::qsv::av1_hdr_available());
    assert!(!filmcraft_platform::qsv::is_available());
}
