//! AVI and MPEG transport streams whose H.264 / HEVC parameter sets come once, in front of the
//! first picture (what a copy out of an MP4 can give): every picture has to come out the same
//! wherever decoding starts, also behind a change of the sets.

use std::io::Cursor;
use std::sync::Arc;

use filmcraft_frame::{PixelData, VideoFrame};
use filmcraft_media::{FrameRequest, MediaSource, cancel};

const W: usize = 64;
const H: usize = 64;
/// Pictures between key pictures.
const GOP: usize = 6;
/// Pictures of one encoder's run.
const RUN: usize = 4 * GOP;

/// A run of access units (length-prefixed NAL units, no parameter sets) and its parameter sets.
struct Run {
    sets: Vec<Vec<u8>>,
    /// The units, and whether each is a key picture.
    units: Vec<(Vec<u8>, bool)>,
}

/// Picture `k`: a texture that moves, so a wrong start or wrong sets show.
fn luma(k: usize) -> Vec<u8> {
    (0..W * H).map(|i| (((i % W + 3 * k) * 7) ^ ((i / W + k) * 5)) as u8 / 2 + 40).collect()
}

/// H.264 in CABAC or CAVLC: the two write SPS 0 and PPS 0 with different contents.
fn h264(cabac: bool) -> Run {
    use craft_video::h264::{Encoder, EncoderConfig, PacketFormat, Profile, YuvFrame};
    let cfg = EncoderConfig {
        profile: if cabac { Profile::Main } else { Profile::Baseline },
        format: PacketFormat::LengthPrefixed,
        keyint: GOP as u32,
        bframes: 0,
        scenecut: false,
        threads: 1,
        ..EncoderConfig::new(W as u32, H as u32, 25, 1)
    };
    let mut enc = Encoder::new(cfg).unwrap();
    let (sps, pps) = enc.sps_pps();
    let c = vec![128u8; W * H / 4];
    let mut packets = Vec::new();
    for k in 0..RUN {
        let y = luma(k);
        packets.extend(enc.encode(&YuvFrame { y: &y, u: &c, v: &c, y_stride: W, uv_stride: W / 2 }, k as i64).unwrap());
    }
    packets.extend(enc.flush());
    Run { sets: vec![sps, pps], units: packets.into_iter().map(|p| (p.data, p.keyframe)).collect() }
}

/// HEVC of `W` or, `narrow`, half of it: the SPS differ.
fn hevc(narrow: bool) -> Run {
    use craft_video::hevc::{Encoder, EncoderConfig, Frame};
    let w = if narrow { W / 2 } else { W };
    let mut enc = Encoder::new(EncoderConfig { keyint: GOP as u32, ..EncoderConfig::new(w as u32, H as u32, 25, 1) }).unwrap();
    let c = vec![128u16; W * H / 4];
    let units = (0..RUN)
        .map(|k| {
            let y: Vec<u16> = luma(k).into_iter().map(u16::from).collect();
            let p = enc.encode(&Frame { y: &y, u: &c, v: &c, y_stride: W, uv_stride: W / 2 }).unwrap();
            (p.data, p.keyframe)
        })
        .collect();
    Run { sets: enc.parameter_sets().to_vec(), units }
}

/// Which key pictures of a run carry which of its parameter sets.
#[derive(Clone, Copy, PartialEq)]
enum Sets {
    /// All of them, in front of every key picture.
    Repeated,
    /// All of them, in front of the first picture only.
    Once,
    /// As `Once`, but behind so much user data that the start of the unit does not show them; every
    /// key picture ends in as much filler data.
    OnceBehindSei,
    /// All of them in front of the first picture, the PPS (the last) in front of every key picture.
    PpsRepeated,
    /// All of them in front of the first picture, the SPS in front of every key picture.
    SpsRepeated,
}

/// The runs one after the other as Annex B access units.
fn annexb(hevc: bool, runs: &[Run], how: Sets) -> Vec<(Vec<u8>, bool)> {
    let long = |header: &[u8], start: &[u8], fill: u8| -> Vec<u8> {
        let mut nal = [&[0, 0, 0, 1], header, start].concat();
        nal.resize(nal.len() + 255 * 80, fill);
        nal.push(0x80);
        nal
    };
    // user data unregistered (payload type 5) of 255 * 80 bytes, and filler data
    let size = [&[5][..], &[0xFF; 80], &[0]].concat();
    let sei = long(if hevc { &[39 << 1, 1] } else { &[6] }, &size, 0x55);
    let filler = long(if hevc { &[38 << 1, 1] } else { &[12] }, &[], 0xFF);
    let bulky = how == Sets::OnceBehindSei;
    let mut out = Vec::new();
    for run in runs {
        for (k, (unit, key)) in run.units.iter().enumerate() {
            let sets = match how {
                _ if k == 0 => &run.sets[..],
                Sets::Repeated if *key => &run.sets[..],
                Sets::PpsRepeated if *key => &run.sets[run.sets.len() - 1..],
                Sets::SpsRepeated if *key => &run.sets[run.sets.len() - 2..run.sets.len() - 1],
                _ => &[],
            };
            let mut data = if bulky && k == 0 { sei.clone() } else { Vec::new() };
            for nal in sets.iter().map(Vec::as_slice).chain(filmcraft_bitstream::length_prefixed_nals(unit, 4).unwrap()) {
                data.extend_from_slice(&[0, 0, 0, 1]);
                data.extend_from_slice(nal);
            }
            if bulky && *key {
                data.extend_from_slice(&filler);
            }
            out.push((data, *key));
        }
    }
    out
}

fn avi(hevc: bool, units: &[(Vec<u8>, bool)]) -> Arc<[u8]> {
    use craft_media::avi::{AviWriter, MuxOptions, StreamSpec, VideoSpec};
    let spec = VideoSpec::new(if hevc { *b"HEVC" } else { *b"H264" }, W as u32, H as u32, 25, 1);
    let mut w = AviWriter::new(Cursor::new(Vec::new()), vec![StreamSpec::Video(spec)], MuxOptions::default()).unwrap();
    for (data, key) in units {
        w.write_chunk(0, data, *key).unwrap();
    }
    w.finish().unwrap().into_inner().into()
}

fn ts(hevc: bool, units: &[(Vec<u8>, bool)]) -> Arc<[u8]> {
    use craft_media::mpegts::mux::{Codec, Config, Frame, Muxer, Stream};
    let mut m = Muxer::new(Vec::new(), Config::default(), &[Stream::new(0x100, if hevc { Codec::Hevc } else { Codec::H264 })]).unwrap();
    for (k, (data, key)) in units.iter().enumerate() {
        m.write_frame(0, &Frame { data, pts: 90_000 + k as i64 * 3600, dts: None, key: *key }).unwrap();
    }
    m.finish().unwrap().into()
}

type Mux = fn(bool, &[(Vec<u8>, bool)]) -> Arc<[u8]>;
const CONTAINERS: [(&str, Mux); 2] = [("avi", avi), ("ts", ts)];

fn open(ext: &str, bytes: &Arc<[u8]>) -> Box<dyn MediaSource> {
    match ext {
        "avi" => Box::new(crate::AviSource::open("clip.avi", bytes.clone()).unwrap()),
        _ => Box::new(crate::MpegSource::open("clip.ts", bytes.clone()).unwrap()),
    }
}

fn picture(s: &dyn MediaSource, k: usize) -> Result<Arc<VideoFrame>, String> {
    s.video_frame(FrameRequest::full(s.info().frame_rate().tick_of(k as i64))).map_err(|e| e.to_string())
}

fn planes(f: &VideoFrame) -> (u32, u32, Vec<Vec<u8>>) {
    let PixelData::Yuv8 { planes, .. } = &f.data else { panic!("8-bit pictures expected") };
    (f.width, f.height, planes.iter().map(|p| p.to_vec()).collect())
}

/// Every picture of `runs` with the sets as `how` says is the one of the same stream with them
/// repeated: read by a source that has decoded nothing yet, by an export's exact decoder, and by
/// one source that jumps back and forth.
fn check(name: &str, hevc: bool, runs: &[Run], how: Sets) {
    for (ext, mux) in CONTAINERS {
        let reference = open(ext, &mux(hevc, &annexb(hevc, runs, Sets::Repeated)));
        let bytes = mux(hevc, &annexb(hevc, runs, how));
        let jumping = open(ext, &bytes);
        let n = runs.len() * RUN;
        // the last picture first, then the first, the one before the last, the second...
        for k in (0..n).map(|i| if i % 2 == 0 { n - 1 - i / 2 } else { i / 2 }) {
            let want = planes(&picture(&*reference, k).unwrap());
            let what = format!("{name} in {ext}, picture {k}");
            let fresh = picture(&*open(ext, &bytes), k).unwrap_or_else(|e| panic!("{what}, first request: {e}"));
            assert!(planes(&fresh) == want, "{what}, first request: another picture");
            let exact = cancel::with_exact(true, || picture(&*open(ext, &bytes), k)).unwrap_or_else(|e| panic!("{what}, exact: {e}"));
            assert!(planes(&exact) == want, "{what}, exact: another picture");
            let jumped = picture(&*jumping, k).unwrap_or_else(|e| panic!("{what}, after a jump: {e}"));
            assert!(planes(&jumped) == want, "{what}, after a jump: another picture");
        }
    }
}

#[test]
fn h264_with_its_parameter_sets_once_decodes_from_every_key_picture() {
    check("H.264", false, &[h264(true)], Sets::Once);
}

#[test]
fn hevc_with_its_parameter_sets_once_decodes_from_every_key_picture() {
    check("HEVC", true, &[hevc(false)], Sets::Once);
}

#[test]
fn a_repeated_pps_gets_the_sps_of_the_first_picture() {
    check("H.264", false, &[h264(true)], Sets::PpsRepeated);
    check("HEVC", true, &[hevc(false)], Sets::PpsRepeated);
}

#[test]
fn parameter_sets_behind_long_user_data_are_found() {
    check("H.264", false, &[h264(true)], Sets::OnceBehindSei);
    check("HEVC", true, &[hevc(false)], Sets::OnceBehindSei);
}

/// The sets go in front in the order a decoder takes them, whichever were repeated.
#[test]
fn a_repeated_sps_gets_the_pps_of_the_first_picture() {
    check("H.264", false, &[h264(true)], Sets::SpsRepeated);
    check("HEVC", true, &[hevc(false)], Sets::SpsRepeated);
}

/// An H.264 access unit of `nals`, each its header and first byte (three more in front in an SPS).
fn unit(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter().flat_map(|n| [&[0, 0, 0, 1], *n].concat()).collect()
}

/// A PPS that only the first picture carries is there too when a later key picture repeats another
/// one with its SPS, and each id comes from the latest picture that has it.
#[test]
fn a_set_no_later_key_picture_repeats_comes_from_the_first_picture() {
    // ue(v) ids: 0 is 1, 1 is 010; the byte after it tells the versions apart
    let sps = |v: u8| [0x67, 77, 0, 30, 0x80, v];
    let pps = |id: u8, v: u8| [0x68, if id == 0 { 0x80 } else { 0x40 }, v];
    let idr: &[u8] = &[0x65, 0x88, 0x80];
    let units = [unit(&[&sps(1), &pps(0, 1), &pps(1, 1), idr]), unit(&[&sps(2), &pps(0, 2), idr]), unit(&[&pps(0, 3), idr]), unit(&[idr])];
    let sets = crate::parameter_sets::ParameterSets::new(false);
    let start = |k: usize| sets.start(k, units[k].clone(), |i| i.checked_sub(1), |k, _| Ok(units[k].clone())).unwrap();
    // the PPS that outlived its SPS comes behind that one, as in the stream
    assert_eq!(start(3), unit(&[&sps(1), &pps(1, 1), &sps(2), &pps(0, 3), idr]));
    assert_eq!(start(1), units[1]);
}

/// H.264: the first picture's PPS 1 is only valid with its own 10-bit SPS 0, which the next stream's
/// 8-bit one replaced. Decoding from a later key picture works as decoding through does.
#[test]
fn a_pps_that_outlived_its_sps_is_no_error() {
    let bits = |start: &[u8], fields: &str| -> Vec<u8> {
        let mut fields: Vec<u8> = fields.bytes().filter(|b| *b != b' ').map(|b| b - b'0').collect();
        fields.push(1);
        fields.resize(fields.len().next_multiple_of(8), 0);
        let rbsp = fields.chunks(8).map(|byte| byte.iter().fold(0, |v, bit| v << 1 | bit));
        start.iter().copied().chain(rbsp).collect()
    };
    // High 10, 64x64: id 0, 4:2:0, 10 bits twice, no bypass, no lists, frame number, order type 2,
    // one reference, no gaps, 4 x 4 macroblocks, frames only, direct 8x8, no crop, no VUI
    let sps = bits(&[0x67, 110, 0, 30], "1 010 011 011 0 0 1 011 010 0 00100 00100 1 1 0 0");
    // id 1 of SPS 0, CAVLC, one slice group, one reference each, no weights, QP 26 - 32
    let pps = bits(&[0x68], "010 1 0 0 1 1 1 0 00 0000001000001 1 1 0 0 0");
    let mut units = vec![unit(&[&sps, &pps, &[0x65, 0x88, 0x80]])];
    units.extend(annexb(false, &[h264(true)], Sets::Once).into_iter().map(|(data, _)| data));
    let keys = [0, 1, 1 + GOP];
    let sets = crate::parameter_sets::ParameterSets::new(false);
    let before = |i: usize| keys.into_iter().rfind(|k| *k < i);
    let data = sets.start(1 + GOP, units[1 + GOP].clone(), before, |k, _| Ok(units[k].clone())).unwrap();
    let decode = |units: &[&[u8]]| {
        let mut decoder = craft_video::h264::decode::Decoder::new();
        for unit in units {
            decoder.decode(unit, 0).unwrap();
        }
        decoder.flush();
        assert!(decoder.take_error().is_none());
    };
    decode(&[&unit(&[&sps, &pps]), &units[1]]); // the stream itself is fine
    decode(&[&data]);
}

/// A search that is cancelled or fails keeps what it read: the next one reads only the rest.
#[test]
fn an_interrupted_search_goes_on_where_it_stopped() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let units = annexb(false, &[h264(true)], Sets::Once);
    let sets = crate::parameter_sets::ParameterSets::new(false);
    let reads = std::cell::RefCell::new(Vec::new());
    let cancel = Arc::new(AtomicBool::new(false));
    let start = |fail: Option<usize>, cancel_at: Option<usize>| {
        reads.borrow_mut().clear();
        let read = |k: usize, _: usize| {
            reads.borrow_mut().push(k);
            cancel.store(cancel_at == Some(k), Ordering::Relaxed);
            if fail == Some(k) { Err(crate::CodecError::Container("still loading".into())) } else { Ok(units[k].0.clone()) }
        };
        let key = 3 * GOP;
        let r = cancel::with_cancel(&cancel, || sets.start(key, units[key].0.clone(), |i| units[..i].iter().rposition(|u| u.1), read));
        cancel.store(false, Ordering::Relaxed);
        (r.is_ok(), reads.borrow().clone())
    };
    assert_eq!(start(None, Some(2 * GOP)), (false, vec![2 * GOP]));
    assert_eq!(start(Some(0), None), (false, vec![GOP, 0]));
    assert_eq!(start(None, None), (true, vec![0]));
    assert_eq!(start(None, None), (true, vec![]));
}

/// The first picture can't be read: a start that has an SPS and a PPS from a later one goes on
/// without it, one that has none fails, and a cancelled one stays cancelled.
#[test]
fn an_unreadable_first_picture_fails_only_the_starts_that_need_it() {
    let sps: &[u8] = &[0x67, 77, 0, 30, 0x80, 1];
    let pps: &[u8] = &[0x68, 0x80, 1];
    let idr: &[u8] = &[0x65, 0x88, 0x80];
    let units = [unit(&[sps, pps, idr]), unit(&[idr]), unit(&[sps, pps, idr]), unit(&[idr])];
    let start = |key: usize, error: fn() -> crate::CodecError| {
        let read = |k: usize, _: usize| if k == 0 { Err(error()) } else { Ok(units[k].clone()) };
        crate::parameter_sets::ParameterSets::new(false).start(key, units[key].clone(), |i| i.checked_sub(1), read)
    };
    let damaged = || crate::CodecError::Container("damaged".into());
    assert_eq!(start(3, damaged).unwrap(), unit(&[sps, pps, idr]));
    assert!(matches!(start(1, damaged), Err(crate::CodecError::Container(_))));
    assert!(matches!(start(3, || crate::CodecError::Cancelled), Err(crate::CodecError::Cancelled)));
}

/// The sets of a second HEVC layer (stereo, scalable) don't replace the base layer's of the same id.
#[test]
fn the_sets_of_another_hevc_layer_are_left_out() {
    let base = hevc(false);
    let other: Vec<Vec<u8>> = self::hevc(true)
        .sets
        .into_iter()
        .map(|mut n| {
            n[1] |= 1 << 3; // nuh_layer_id 1
            n
        })
        .collect();
    let slice: &[u8] = &[19 << 1, 1, 0x80, 0x80];
    let nals = |sets: &[Vec<u8>]| unit(&sets.iter().map(Vec::as_slice).chain([slice]).collect::<Vec<_>>());
    let head = nals(&[base.sets.clone(), other].concat());
    let sets = crate::parameter_sets::ParameterSets::new(true);
    let out = sets.start(1, unit(&[slice]), |i| i.checked_sub(1), |_, _| Ok(head.clone())).unwrap();
    assert_eq!(out, nals(&base.sets));
}

/// Past its limit a search reads no more pictures but the first; what it read before still counts.
#[test]
fn a_search_past_its_limit_uses_what_it_has_read() {
    let sps = |v: u8| [0x67, 77, 0, 30, 0x80, v];
    let pps = |v: u8| [0x68, 0x80, v];
    let idr: &[u8] = &[0x65, 0x88, 0x80];
    let mut units = vec![unit(&[idr]); 8];
    units[0] = unit(&[&sps(1), &pps(1), idr]);
    units[2] = unit(&[&sps(2), &pps(2), idr]);
    // room for the first search, and no more
    let sets = crate::parameter_sets::ParameterSets::with_limit(false, 1);
    let reads = std::cell::RefCell::new(Vec::new());
    let start = |key: usize| {
        let read = |k: usize, _: usize| {
            reads.borrow_mut().push(k);
            Ok(units[k].clone())
        };
        sets.start(key, units[key].clone(), |i| i.checked_sub(1), read).unwrap()
    };
    assert_eq!(start(3), unit(&[&sps(2), &pps(2), idr]));
    assert_eq!(*reads.borrow(), [2, 0]);
    // pictures 6 to 3 are not read, picture 2 is known
    assert_eq!(start(7), unit(&[&sps(2), &pps(2), idr]));
    assert_eq!(start(1), unit(&[&sps(1), &pps(1), idr]));
    assert_eq!(*reads.borrow(), [2, 0]);
}

/// A picture whose start shows no slice is read on only as far as the limit allows.
#[test]
fn a_long_picture_is_not_read_past_the_limit() {
    let sps: &[u8] = &[0x67, 77, 0, 30, 0x80, 1];
    let pps: &[u8] = &[0x68, 0x80, 1];
    let idr: &[u8] = &[0x65, 0x88, 0x80];
    let filler = [&[12][..], &[0xFF; 1 << 20]].concat();
    let units = [unit(&[sps, pps, idr]), unit(&[&filler, idr]), unit(&[idr])];
    let limit = 4 * crate::parameter_sets::HEAD_BYTES;
    let sets = crate::parameter_sets::ParameterSets::with_limit(false, limit);
    let read_bytes = std::cell::Cell::new(0);
    let start = || {
        let read = |k: usize, max: usize| {
            let part = &units[k][..units[k].len().min(max)];
            read_bytes.set(read_bytes.get() + part.len());
            Ok(part.to_vec())
        };
        sets.start(2, units[2].clone(), |i| i.checked_sub(1), read).unwrap()
    };
    assert_eq!(start(), units[0]);
    let first = read_bytes.get();
    assert!(first < 2 * limit, "{first}");
    assert_eq!(start(), units[0]);
    assert_eq!(read_bytes.get(), first, "nothing is read again");
}

/// Past the limit a start does not go through all the pictures it can't read.
#[test]
fn a_start_past_the_limit_skips_the_unread_pictures() {
    let sps: &[u8] = &[0x67, 77, 0, 30, 0x80, 1];
    let pps: &[u8] = &[0x68, 0x80, 1];
    let idr: &[u8] = &[0x65, 0x88, 0x80];
    let (with, without) = (unit(&[sps, pps, idr]), unit(&[idr]));
    let sets = crate::parameter_sets::ParameterSets::with_limit(false, 1);
    let steps = std::cell::Cell::new(0);
    let start = |key: usize| {
        steps.set(0);
        let before = |i: usize| {
            steps.set(steps.get() + 1);
            i.checked_sub(1)
        };
        let read = |k: usize, _: usize| Ok(if k == 2 { with.clone() } else { without.clone() });
        assert_eq!(sets.start(key, without.clone(), before, read).unwrap(), with);
        steps.get()
    };
    start(3);
    assert_eq!(start(10), start(1000));
}

/// A search reads each earlier key picture once, whichever way the requests jump.
#[test]
fn earlier_key_pictures_are_read_once() {
    let units = annexb(false, &[h264(true)], Sets::Once);
    let sets = crate::parameter_sets::ParameterSets::new(false);
    let reads = std::cell::RefCell::new(Vec::new());
    let start = |key: usize| {
        let before = |i: usize| units[..i].iter().rposition(|u| u.1);
        let read = |k: usize, _: usize| {
            reads.borrow_mut().push(k);
            Ok(units[k].0.clone())
        };
        sets.start(key, units[key].0.clone(), before, read).unwrap()
    };
    let last = start(3 * GOP);
    assert!(last.len() > units[3 * GOP].0.len() && last.ends_with(&units[3 * GOP].0));
    assert_eq!(*reads.borrow(), [2 * GOP, GOP, 0]);
    start(GOP);
    start(2 * GOP);
    assert_eq!(start(0), units[0].0);
    assert_eq!(reads.borrow().len(), 3);
}

/// Two streams joined, each with its own sets in front of its first picture: both use the ids 0.
#[test]
fn parameter_sets_that_change_midway_apply_from_their_picture_on() {
    check("H.264", false, &[h264(true), h264(false), h264(true)], Sets::Once);
    check("HEVC", true, &[hevc(false), hevc(true), hevc(false)], Sets::Once);
}
