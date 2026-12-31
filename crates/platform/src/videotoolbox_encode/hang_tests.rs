//! The encoder itself, on a made-up hang: its thread is kept busy, and no session is ever opened.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use filmcraft_export::{EncoderFrame, ExportError, HARDWARE_SILENT, VideoEncoder};

use super::watched::{Health, Limits};
use super::{VtConfig, VtEncoder, VtProfile, VtRate};
use crate::hardware_encode::HardwareEncoder;

#[test]
fn an_export_whose_encoder_never_answers_fails_and_does_not_wait_for_it_again() {
    static HEALTH: Health = Health::new(|| {});
    let limits = Limits { answer: Duration::from_millis(200), grace: Duration::from_millis(40) };
    let config = VtConfig {
        width: 160,
        height: 96,
        timescale: 25,
        frame_duration: 1,
        keyframe_interval: 25,
        profile: VtProfile::High,
        rate: VtRate::Vbr { target_kbps: 2000, max_kbps: 3000 },
    };
    let vt = VtEncoder::made_up(&HEALTH, limits, config).expect("a thread");
    // the session's thread takes no job until this is dropped
    let (answer, never) = mpsc::channel::<()>();
    vt.core.stall(never);
    let mut encoder = HardwareEncoder::around(vt);
    // on a thread, so that a wait that never ends fails the test instead of stopping it
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        let rgba = vec![0_u8; 160 * 96 * 4];
        let started = Instant::now();
        let first = encoder.encode(&EncoderFrame { width: 160, height: 96, rgba: &rgba, hdr: None, index: 0 }).err();
        let waited = started.elapsed();
        let after = Instant::now();
        let second = encoder.flush().err();
        drop(encoder);
        let _ = tell.send((first, waited, second, after.elapsed()));
    });
    let (first, waited, second, after) = told.recv_timeout(Duration::from_secs(5)).expect("the wait did not end");
    assert!(matches!(&first, Some(ExportError::Encode(why)) if why == HARDWARE_SILENT), "{first:?}");
    assert!(HEALTH.hung() && waited >= limits.answer);
    assert!(second.is_some_and(|e| e.to_string().contains(HARDWARE_SILENT)));
    assert!(after < limits.answer, "{after:?}");
    drop(answer);
}
