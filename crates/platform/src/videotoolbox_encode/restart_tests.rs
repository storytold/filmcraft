//! A hardware encoder that fails in the middle of an export.

use filmcraft_isobmff::SampleEntry;

use super::{VtConfig, VtEncoder, VtPacket, VtProfile, VtRate};

const W: usize = 320;
const H: usize = 180;
const FRAMES: u64 = 100;

fn encoder(rate: VtRate) -> Option<VtEncoder> {
    let config = VtConfig {
        width: W as u32,
        height: H as u32,
        timescale: 25,
        frame_duration: 1,
        // longer than the clip: every key frame after the first is a restart's
        keyframe_interval: 250,
        profile: VtProfile::High,
        rate,
    };
    VtEncoder::new(config).inspect_err(|why| eprintln!("SKIPPED: no VideoToolbox hardware H.264 encoder ({why})")).ok()
}

/// A picture that changes with `i`: a slanted gradient that moves.
fn picture(i: u64) -> Vec<u8> {
    (0..W * H).map(|p| 16 + ((p % W + p / W * 2 + i as usize * 3) % 220) as u8).collect()
}

/// The whole clip through `vt`: the compressed frames, or those that came before the first failure and its words.
fn encode(vt: &mut VtEncoder) -> (Vec<VtPacket>, Option<String>) {
    let mut packets = Vec::new();
    for i in 0..FRAMES {
        let chroma = vec![128; W * H / 4];
        match vt.encode(i, &picture(i), &chroma, &chroma) {
            Ok(out) => packets.extend(out),
            Err(why) => return (packets, Some(why)),
        }
    }
    match vt.flush() {
        Ok(out) => (packets.into_iter().chain(out).collect(), None),
        Err(why) => (packets, Some(why)),
    }
}

#[test]
fn a_failed_session_is_replaced_and_no_picture_is_lost() {
    let Some(mut vt) = encoder(VtRate::Vbr { target_kbps: 2000, max_kbps: 3000 }) else { return };
    vt.fail_at(vec![40]);
    let (packets, failed) = encode(&mut vt);
    assert_eq!(failed, None);
    assert_eq!(packets.iter().map(|p| p.pts).collect::<Vec<_>>(), (0..FRAMES as i64).collect::<Vec<_>>(), "every picture once, in order");
    assert_eq!(packets.iter().filter(|p| p.key).map(|p| p.pts).collect::<Vec<_>>(), [0, 40], "the first picture given again is a key frame");
    assert_eq!(vt.take_restarts(), [40]);
    assert_eq!(vt.stopped_at(), None);

    let p = vt.parameter_sets().expect("parameter sets");
    let entry = SampleEntry::avc(filmcraft_isobmff::AvcConfig::new(p.sps, p.pps, 4), W as u16, H as u16);
    let mut decoder = filmcraft_codecs::software_video_decoder(&entry).expect("software decoder");
    let mut pictures = 0;
    for (i, packet) in packets.iter().enumerate() {
        pictures += decoder.decode(&packet.data, i as i64).expect("decode").len();
    }
    assert_eq!(pictures + decoder.flush().len(), FRAMES as usize);
}

#[test]
fn a_second_failure_soon_after_stops_the_export() {
    let Some(mut vt) = encoder(VtRate::Vbr { target_kbps: 2000, max_kbps: 3000 }) else { return };
    vt.fail_at(vec![40, 70]);
    let (_, failed) = encode(&mut vt);
    assert!(failed.is_some_and(|why| why.contains("a made-up failure")));
    assert_eq!(vt.stopped_at(), Some(70));
    assert_eq!(vt.take_restarts(), [40]);
}
