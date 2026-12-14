//! The H.264 and HEVC front ends against a recording stand-in for the hardware, on every system:
//! for x264 streams with B-pyramids, several references, weighted prediction, several slices and
//! open GOPs, and x265 streams (Main and Main 10, open GOP with RASL pictures, B-pyramids),
//! the pictures come out in the software decoder's order with its pts (whole stream, after seeks,
//! after a mid-stream flush), and every buffer handed to the hardware is consistent: the current
//! picture's surface is free, every reference is a decoded surface listed in the DPB, reference
//! lists have the active number of entries, and slice data offsets lie inside the slice.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use filmcraft_codecs::DecodedFrame;
use filmcraft_codecs::hw::NalStreamInfo;
use filmcraft_frame::VideoFrame;

use super::Accel;
use super::ffi::{self, VAIQMatrixBufferH264, VAPictureH264, VAPictureParameterBufferH264, VASliceParameterBufferH264};
use super::h264::Front;
use crate::biplanar::{self, Biplanar, Geometry};

/// Records what it is asked to do and checks it; "decodes" nothing.
pub struct Recorder {
    ids: Vec<ffi::VASurfaceID>,
    decoded: Vec<bool>,
    pictures: usize,
    /// `pic_init_qp_minus26` of every HEVC picture submitted, in submission order.
    hevc_qps: Vec<i8>,
    /// `chroma_qp_index_offset` of every H.264 picture submitted.
    h264_chroma_qp_offsets: Vec<i8>,
    frame: VideoFrame,
}

impl Recorder {
    pub(super) fn new(count: usize) -> Self {
        let g = Geometry { crop: (0, 0, 2, 2), bits: 8, color: Default::default(), par: (1, 1) };
        let frame = biplanar::to_frame(&Biplanar { luma: &[128; 4], chroma: &[128; 2], stride: 2, chroma_stride: 2, rows: 2 }, &g).unwrap();
        Self {
            ids: (0..count as u32).map(|i| 0x100 + i).collect(),
            decoded: vec![false; count],
            pictures: 0,
            hevc_qps: Vec::new(),
            h264_chroma_qp_offsets: Vec::new(),
            frame,
        }
    }
}

fn valid(p: &VAPictureH264) -> bool {
    p.flags & ffi::VA_PICTURE_H264_INVALID == 0
}

impl Accel for Recorder {
    fn surfaces(&self) -> &[ffi::VASurfaceID] {
        &self.ids
    }

    fn decode_hevc(
        &mut self,
        target: usize,
        pic: &ffi::VAPictureParameterBufferHEVC,
        _iq: Option<&ffi::VAIQMatrixBufferHEVC>,
        slices: &[(ffi::VASliceParameterBufferHEVC, Vec<u8>)],
    ) -> Result<(), String> {
        assert_eq!(pic.CurrPic.picture_id, self.ids[target], "current picture surface");
        let valid = |p: &ffi::VAPictureHEVC| p.flags & ffi::VA_PICTURE_HEVC_INVALID == 0;
        let n = pic.ReferenceFrames.iter().take_while(|p| valid(p)).count();
        assert!(pic.ReferenceFrames[n..].iter().all(|p| !valid(p)), "reference frames packed at the front");
        let ids: BTreeSet<_> = pic.ReferenceFrames[..n].iter().map(|r| r.picture_id).collect();
        assert_eq!(ids.len(), n, "each reference frame once");
        assert!(!ids.contains(&pic.CurrPic.picture_id), "the target is not a reference");
        for r in &pic.ReferenceFrames[..n] {
            let i = self.ids.iter().position(|&id| id == r.picture_id).expect("reference is a decoder surface");
            assert!(self.decoded[i], "reference surface {i} holds a picture");
        }
        let rps = ffi::VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE | ffi::VA_PICTURE_HEVC_RPS_ST_CURR_AFTER | ffi::VA_PICTURE_HEVC_RPS_LT_CURR;
        assert!(!slices.is_empty());
        let last = ffi::hevc_slice_bits::LAST_SLICE_OF_PIC;
        for (k, (s, data)) in slices.iter().enumerate() {
            assert_eq!(s.slice_data_size as usize, data.len());
            assert!((s.slice_data_byte_offset as usize) <= data.len(), "slice data starts inside the slice");
            assert_eq!(s.LongSliceFlags >> last & 1 == 1, k + 1 == slices.len(), "LastSliceOfPic on the last slice only");
            let ty = (s.LongSliceFlags >> ffi::hevc_slice_bits::SLICE_TYPE) & 3;
            let lists: &[(usize, u8)] = match ty {
                2 => &[],
                1 => &[(0, s.num_ref_idx_l0_active_minus1)],
                _ => &[(0, s.num_ref_idx_l0_active_minus1), (1, s.num_ref_idx_l1_active_minus1)],
            };
            for &(l, minus1) in lists {
                let len = minus1 as usize + 1;
                for &i in &s.RefPicList[l][..len] {
                    assert!((i as usize) < n, "list entry {i} is a reference frame");
                    assert!(pic.ReferenceFrames[i as usize].flags & rps != 0, "list entries are in the current RPS");
                }
                assert!(s.RefPicList[l][len..].iter().all(|&i| i == 0xFF), "nothing past the active entries");
            }
        }
        self.decoded[target] = true;
        self.pictures += 1;
        self.hevc_qps.push(pic.init_qp_minus26);
        Ok(())
    }

    fn decode_h264(
        &mut self,
        target: usize,
        pic: &VAPictureParameterBufferH264,
        _iq: &VAIQMatrixBufferH264,
        slices: &[(VASliceParameterBufferH264, Vec<u8>)],
    ) -> Result<(), String> {
        assert_eq!(pic.CurrPic.picture_id, self.ids[target], "current picture surface");
        let refs: Vec<_> = pic.ReferenceFrames.iter().filter(|r| valid(r)).collect();
        let ref_ids: BTreeSet<_> = refs.iter().map(|r| r.picture_id).collect();
        assert_eq!(ref_ids.len(), refs.len(), "each reference frame once");
        assert!(!ref_ids.contains(&pic.CurrPic.picture_id), "the target is not a reference");
        for r in &refs {
            let i = self.ids.iter().position(|&id| id == r.picture_id).expect("reference is a decoder surface");
            assert!(self.decoded[i], "reference surface {i} holds a picture");
            assert!(r.flags & (ffi::VA_PICTURE_H264_SHORT_TERM_REFERENCE | ffi::VA_PICTURE_H264_LONG_TERM_REFERENCE) != 0, "reference flags");
        }
        assert!(!slices.is_empty());
        for (s, data) in slices {
            assert_eq!(s.slice_data_size as usize, data.len());
            assert!((s.slice_data_bit_offset as usize) < data.len() * 8, "slice data starts inside the slice");
            let ty = s.slice_type;
            let lists: &[(&[VAPictureH264; 32], u8)] = match ty {
                2 => &[],
                0 => &[(&s.RefPicList0, s.num_ref_idx_l0_active_minus1)],
                _ => &[(&s.RefPicList0, s.num_ref_idx_l0_active_minus1), (&s.RefPicList1, s.num_ref_idx_l1_active_minus1)],
            };
            for (list, minus1) in lists {
                let n = *minus1 as usize + 1;
                assert!(list[..n].iter().all(valid), "{n} active entries");
                assert!(list[n..].iter().all(|p| !valid(p)), "nothing past the active entries");
                assert!(list[..n].iter().all(|p| ref_ids.contains(&p.picture_id)), "list entries are reference frames");
            }
        }
        self.decoded[target] = true;
        self.pictures += 1;
        self.h264_chroma_qp_offsets.push(pic.chroma_qp_index_offset);
        Ok(())
    }

    fn decode_vp9(&mut self, target: usize, _pic: &ffi::VAPictureParameterBufferVP9, slices: &[(ffi::VASliceParameterBufferVP9, &[u8])]) -> Result<(), String> {
        assert!(!slices.is_empty());
        for (_s, data) in slices {
            assert!(!data.is_empty());
        }
        self.decoded[target] = true;
        self.pictures += 1;
        Ok(())
    }

    fn decode_av1(&mut self, target: usize, _pic: &ffi::VAPictureParameterBufferAV1, slices: &[(ffi::VASliceParameterBufferAV1, &[u8])]) -> Result<(), String> {
        assert!(!slices.is_empty());
        for (_s, data) in slices {
            assert!(!data.is_empty());
        }
        self.decoded[target] = true;
        self.pictures += 1;
        Ok(())
    }

    fn decode_vp8(
        &mut self,
        _target: usize,
        _pic: &ffi::VAPictureParameterBufferVP8,
        _iq: &ffi::VAIQMatrixBufferVP8,
        _prob: &ffi::VAProbabilityDataBufferVP8,
        _slice: &ffi::VASliceParameterBufferVP8,
        _data: &[u8],
    ) -> Result<(), String> {
        Ok(())
    }

    fn read(&mut self, index: usize) -> Result<VideoFrame, String> {
        assert!(self.decoded[index], "read back a decoded surface");
        Ok(self.frame.clone())
    }

    fn fill(&mut self, index: usize, from: Option<usize>) -> Result<(), String> {
        assert!(from.is_none_or(|f| self.decoded[f]));
        self.decoded[index] = true;
        Ok(())
    }
}

/// (file, x264 profile, x264 parameters).
const STREAMS: &[(&str, &str, &str)] = &[
    ("va_front_high.mp4", "high", "bframes=3:b-pyramid=normal:keyint=12:min-keyint=12:scenecut=0:ref=4:weightp=2"),
    ("va_front_slices.mp4", "baseline", "keyint=12:min-keyint=12:scenecut=0:slices=4:ref=2"),
    ("va_front_open_gop.mp4", "high", "bframes=3:b-pyramid=strict:keyint=12:min-keyint=12:scenecut=0:open-gop=1:direct=temporal"),
];

fn fixture(ff: &std::path::Path, name: &str, profile: &str, params: &str) -> Option<PathBuf> {
    let out = filmcraft_testkit::fixtures_dir("platform").join(name);
    let src = "testsrc2=s=320x184:r=24:d=2";
    filmcraft_testkit::fixtures::generate(&out, |tmp| {
        Command::new(ff)
            .args(["-y", "-v", "error", "-f", "lavfi", "-i", src, "-c:v", "libx264", "-profile:v", profile, "-x264-params", params, "-pix_fmt", "yuv420p"])
            .arg(tmp)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

struct Stream {
    entry: filmcraft_isobmff::SampleEntry,
    samples: Vec<(Vec<u8>, i64)>,
    sync: Vec<bool>,
}

fn read_stream(path: &std::path::Path) -> Stream {
    let bytes = std::fs::read(path).unwrap();
    let file = filmcraft_isobmff::open(bytes.clone()).unwrap();
    let t = file.track_of_kind(filmcraft_isobmff::TrackKind::Video).unwrap();
    let track = &file.tracks[t];
    let samples = (0..track.samples.len()).map(|i| (file.read_sample(&bytes, t, i).unwrap(), track.samples[i].pts)).collect();
    Stream { entry: track.entries[0].clone(), samples, sync: track.samples.iter().map(|s| s.is_sync).collect() }
}

fn front(s: &Stream) -> Front<Recorder> {
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let mbs = (info.coded.0 / 16, info.coded.1 / 16);
    Front::new(Recorder::new(18), info.length_size, mbs, &info.parameter_sets).unwrap()
}

fn pts(frames: &[DecodedFrame]) -> Vec<i64> {
    frames.iter().map(|f| f.pts).collect()
}

fn run_front(f: &mut Front<Recorder>, samples: &[(Vec<u8>, i64)]) -> Vec<i64> {
    let mut out = Vec::new();
    for (s, p) in samples {
        out.extend(pts(&f.decode(s, *p).unwrap()));
    }
    out.extend(pts(&f.flush().unwrap()));
    out
}

fn run_software(d: &mut dyn filmcraft_codecs::VideoDecoder, samples: &[(Vec<u8>, i64)]) -> Vec<i64> {
    let mut out = Vec::new();
    for (s, p) in samples {
        out.extend(pts(&d.decode(s, *p).unwrap()));
    }
    out.extend(pts(&d.flush()));
    out
}

#[test]
fn output_order_and_buffers_match_the_software_decoder() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, profile, params) in STREAMS {
        let Some(path) = fixture(&ff, name, profile, params) else { continue };
        let s = read_stream(&path);
        let mut f = front(&s);
        let mut sw = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
        let a = run_front(&mut f, &s.samples);
        assert_eq!(a, run_software(sw.as_mut(), &s.samples), "{name}");
        assert_eq!(f.accel().pictures, s.samples.len(), "{name}: every picture decoded");
        // seeks to every sync sample (open-GOP I pictures included: frame_num gap stand-ins)
        for k in (1..s.samples.len()).filter(|&i| s.sync[i]) {
            f.reset();
            sw.reset();
            let end = (k + 13).min(s.samples.len());
            assert_eq!(run_front(&mut f, &s.samples[k..end]), run_software(sw.as_mut(), &s.samples[k..end]), "{name} from sample {k}");
        }
        // a flush mid-GOP, then on
        f.reset();
        sw.reset();
        let mid = s.samples.len() / 2 + 1;
        let mut a = run_front(&mut f, &s.samples[..mid]);
        a.extend(run_front(&mut f, &s.samples[mid..]));
        let mut b = run_software(sw.as_mut(), &s.samples[..mid]);
        b.extend(run_software(sw.as_mut(), &s.samples[mid..]));
        assert_eq!(a, b, "{name} with a flush at {mid}");
    }
}

/// Damaged samples give errors (the hybrid decoder then continues in software), never a panic.
#[test]
fn damaged_samples_are_errors() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let (name, profile, params) = STREAMS[0];
    let Some(path) = fixture(&ff, name, profile, params) else { return };
    let s = read_stream(&path);
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..40 {
        let mut f = front(&s);
        for (i, (smp, p)) in s.samples.iter().enumerate() {
            let mut m = smp.clone();
            if i % 3 == round % 3 {
                match next() % 3 {
                    0 => m.truncate(next() as usize % m.len().max(1)),
                    1 => {
                        let at = next() as usize % m.len().max(1);
                        if let Some(b) = m.get_mut(at) {
                            *b ^= 1 << (next() % 8);
                        }
                    }
                    _ => m.iter_mut().skip(4).take(6).for_each(|b| *b = next() as u8),
                }
            }
            if f.decode(&m, *p).is_err() {
                f.reset();
            }
        }
        let _ = f.flush();
    }
}

/// (file, pixel format, x265 parameters).
const HEVC_STREAMS: &[(&str, &str, &str)] = &[
    ("va_front_hevc_open_gop.mp4", "yuv420p", "log-level=error:bframes=4:b-pyramid=1:keyint=12:min-keyint=12:scenecut=0:open-gop=1:ref=3"),
    ("va_front_hevc_main10.mp4", "yuv420p10le", "log-level=error:bframes=3:keyint=12:min-keyint=12:scenecut=0:slices=2:weightp=1"),
];

fn hevc_fixture(ff: &std::path::Path, name: &str, pix_fmt: &str, params: &str) -> Option<PathBuf> {
    let out = filmcraft_testkit::fixtures_dir("platform").join(name);
    let src = "testsrc2=s=320x184:r=24:d=2";
    let profile = if pix_fmt.contains("10") { "main10" } else { "main" };
    filmcraft_testkit::fixtures::generate(&out, |tmp| {
        Command::new(ff)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                src,
                "-c:v",
                "libx265",
                "-profile:v",
                profile,
                "-tag:v",
                "hvc1",
                "-x265-params",
                params,
                "-pix_fmt",
                pix_fmt,
            ])
            .arg(tmp)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

fn hevc_front(s: &Stream) -> super::hevc::Front<Recorder> {
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    super::hevc::Front::new(Recorder::new(18), info.length_size, info.coded, info.bit_depth_luma, &info.parameter_sets).unwrap()
}

fn run_hevc(f: &mut super::hevc::Front<Recorder>, samples: &[(Vec<u8>, i64)]) -> Vec<i64> {
    let mut out = Vec::new();
    for (s, p) in samples {
        out.extend(pts(&f.decode(s, *p).unwrap()));
    }
    out.extend(pts(&f.flush().unwrap()));
    out
}

#[test]
fn hevc_output_order_and_buffers_match_the_software_decoder() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, pix_fmt, params) in HEVC_STREAMS {
        let Some(path) = hevc_fixture(&ff, name, pix_fmt, params) else { continue };
        let s = read_stream(&path);
        let mut f = hevc_front(&s);
        let mut sw = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
        assert_eq!(run_hevc(&mut f, &s.samples), run_software(sw.as_mut(), &s.samples), "{name}");
        // seeks to every sync sample (open-GOP CRA pictures included: RASL pictures left out)
        for k in (1..s.samples.len()).filter(|&i| s.sync[i]) {
            f.reset();
            sw.reset();
            let end = (k + 13).min(s.samples.len());
            assert_eq!(run_hevc(&mut f, &s.samples[k..end]), run_software(sw.as_mut(), &s.samples[k..end]), "{name} from sample {k}");
        }
    }
}

fn unescape_rbsp(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len());
    let mut i = 0;
    while i < rbsp.len() {
        if rbsp.get(i..i + 3) == Some(&[0, 0, 3]) {
            out.extend_from_slice(&[0, 0]);
            i += 3;
        } else {
            out.push(rbsp[i]);
            i += 1;
        }
    }
    out
}

fn escape_rbsp(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 4);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl BitReader<'_> {
    fn bit(&mut self) -> Option<u32> {
        let b = (self.data.get(self.pos / 8)? >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(u32::from(b))
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        for _ in 0..n {
            self.bit()?;
        }
        Some(())
    }
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut v = 1u32;
        for _ in 0..zeros {
            v = (v << 1) | self.bit()?;
        }
        Some(v - 1)
    }
    fn se(&mut self) -> Option<i64> {
        let k = self.ue()? as i64;
        Some(if k % 2 == 1 { (k + 1) / 2 } else { -k / 2 })
    }
}

/// The HEVC `pps` (2-byte NAL header included) with `init_qp_minus26` raised by one.
fn bump_hevc_pps(pps: &[u8]) -> Vec<u8> {
    let rbsp = unescape_rbsp(pps.get(2..).expect("a PPS NAL"));
    let mut r = BitReader { data: &rbsp, pos: 0 };
    r.ue().expect("pps id");
    r.ue().expect("sps id");
    r.bit().expect("dependent slices flag");
    r.bit().expect("output flag present flag");
    r.skip(3).expect("extra slice header bits");
    r.bit().expect("sign data hiding flag");
    r.bit().expect("cabac init present flag");
    r.ue().expect("num ref idx l0");
    r.ue().expect("num ref idx l1");
    let start = r.pos;
    let value = r.se().expect("init_qp_minus26") + 1;
    let len = r.pos - start;
    let k2 = if value > 0 {
        2 * value - 1
    } else if value < 0 {
        -2 * value
    } else {
        0
    } as u32;
    let code = format!("{:b}", k2 + 1);
    let mut ue: Vec<bool> = vec![false; code.len() - 1];
    ue.extend(code.bytes().map(|b| b == b'1'));
    let mut bits: Vec<bool> = (0..rbsp.len() * 8).map(|i| rbsp[i / 8] >> (7 - i % 8) & 1 == 1).collect();
    bits.splice(start..start + len, ue);
    let mut packed = vec![0u8; bits.len().div_ceil(8)];
    for (i, &b) in bits.iter().enumerate() {
        if b {
            packed[i / 8] |= 1 << (7 - i % 8);
        }
    }
    let mut out = pps[..2].to_vec();
    out.extend(escape_rbsp(&packed));
    out
}

/// The H.264 `pps` (1-byte NAL header included) with `chroma_qp_index_offset` raised by
/// one (bit splice at its se(v) code; the value is reported in the picture parameters and
/// does not change slice-header parsing, unlike the flag bits before it).
fn bump_h264_pps_chroma_offset(pps: &[u8]) -> Vec<u8> {
    let rbsp = unescape_rbsp(pps.get(1..).expect("a PPS NAL"));
    let mut r = BitReader { data: &rbsp, pos: 0 };
    r.ue().expect("pps id");
    r.ue().expect("sps id");
    r.bit().expect("entropy coding mode flag");
    r.bit().expect("bottom field pic order present flag");
    assert_eq!(r.ue().expect("num slice groups"), 0, "fixture PPS has one slice group");
    r.ue().expect("num ref idx l0");
    r.ue().expect("num ref idx l1");
    r.bit().expect("weighted pred flag");
    r.skip(2).expect("weighted bipred idc");
    r.se().expect("pic_init_qp_minus26");
    r.se().expect("pic_init_qs_minus26");
    let start = r.pos;
    let value = r.se().expect("chroma_qp_index_offset") + 1;
    let len = r.pos - start;
    let k2 = if value > 0 {
        2 * value - 1
    } else if value < 0 {
        -2 * value
    } else {
        0
    } as u32;
    let code = format!("{:b}", k2 + 1);
    let mut ue: Vec<bool> = vec![false; code.len() - 1];
    ue.extend(code.bytes().map(|b| b == b'1'));
    let mut bits: Vec<bool> = (0..rbsp.len() * 8).map(|i| rbsp[i / 8] >> (7 - i % 8) & 1 == 1).collect();
    bits.splice(start..start + len, ue);
    let mut packed = vec![0u8; bits.len().div_ceil(8)];
    for (i, &b) in bits.iter().enumerate() {
        if b {
            packed[i / 8] |= 1 << (7 - i % 8);
        }
    }
    let mut out = pps[..1].to_vec();
    out.extend(escape_rbsp(&packed));
    out
}

fn strip_sets(info: &NalStreamInfo, sample: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in info.nals(sample) {
        if !info.is_parameter_set(info.nal_type(nal[0])) {
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes()[4 - info.length_size..]);
            out.extend_from_slice(nal);
        }
    }
    out
}

fn with_nal_prefix(info: &NalStreamInfo, nal: &[u8], sample: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(nal.len() as u32).to_be_bytes()[4 - info.length_size..]);
    out.extend_from_slice(nal);
    out.extend_from_slice(sample);
    out
}

/// A seek must restore the configured PPS table: a picture submitted after `reset` that
/// relies on the sample entry's PPS (no in-band sets on the seek target) gets the
/// configured `init_qp`, not an in-band replacement accepted before the seek.
#[test]
fn hevc_reset_restores_the_configured_pps() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let (name, pix_fmt, params) = HEVC_STREAMS[0];
    let Some(path) = hevc_fixture(&ff, name, pix_fmt, params) else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_hevc_pps(&pps);
    let mut f = hevc_front(&s);
    f.decode(&s.samples[0].0, s.samples[0].1).unwrap();
    let configured = *f.accel().hevc_qps.last().expect("the first picture was submitted");
    let with_bumped = with_nal_prefix(&info, &bumped, &s.samples[1].0);
    f.decode(&with_bumped, s.samples[1].1).unwrap();
    assert_eq!(*f.accel().hevc_qps.last().unwrap(), configured + 1, "the in-band PPS took effect");
    f.reset();
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("a second sync sample");
    let bare = strip_sets(&info, &s.samples[k].0);
    let before = f.accel().hevc_qps.len();
    f.decode(&bare, s.samples[k].1).unwrap();
    assert!(f.accel().hevc_qps.len() > before, "the seek target was submitted");
    assert_eq!(*f.accel().hevc_qps.last().unwrap(), configured, "after a seek the configured PPS applies again");
}

/// The H.264 twin of [`hevc_reset_restores_the_configured_pps`], told apart by the
/// `chroma_qp_index_offset` the picture parameters carry.
#[test]
fn h264_reset_restores_the_configured_pps() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let (name, profile, params) = STREAMS[0];
    let Some(path) = fixture(&ff, name, profile, params) else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 8).expect("fixture PPS").clone();
    let bumped = bump_h264_pps_chroma_offset(&pps);
    let mut f = front(&s);
    f.decode(&s.samples[0].0, s.samples[0].1).unwrap();
    let configured = *f.accel().h264_chroma_qp_offsets.last().expect("the first picture was submitted");
    let with_bumped = with_nal_prefix(&info, &bumped, &s.samples[1].0);
    f.decode(&with_bumped, s.samples[1].1).unwrap();
    assert_eq!(*f.accel().h264_chroma_qp_offsets.last().unwrap(), configured + 1, "the in-band PPS took effect");
    f.reset();
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("a second sync sample");
    let bare = strip_sets(&info, &s.samples[k].0);
    let before = f.accel().h264_chroma_qp_offsets.len();
    f.decode(&bare, s.samples[k].1).unwrap();
    assert!(f.accel().h264_chroma_qp_offsets.len() > before, "the seek target was submitted");
    assert_eq!(*f.accel().h264_chroma_qp_offsets.last().unwrap(), configured, "after a seek the configured PPS applies again");
}

/// Damaged HEVC samples give errors, never a panic.
#[test]
fn hevc_damaged_samples_are_errors() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let (name, pix_fmt, params) = HEVC_STREAMS[0];
    let Some(path) = hevc_fixture(&ff, name, pix_fmt, params) else { return };
    let s = read_stream(&path);
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..40 {
        let mut f = hevc_front(&s);
        for (i, (smp, p)) in s.samples.iter().enumerate() {
            let mut m = smp.clone();
            if i % 3 == round % 3 {
                match next() % 3 {
                    0 => m.truncate(next() as usize % m.len().max(1)),
                    1 => {
                        let at = next() as usize % m.len().max(1);
                        if let Some(b) = m.get_mut(at) {
                            *b ^= 1 << (next() % 8);
                        }
                    }
                    _ => m.iter_mut().skip(4).take(6).for_each(|b| *b = next() as u8),
                }
            }
            if f.decode(&m, *p).is_err() {
                f.reset();
            }
        }
        let _ = f.flush();
    }
}

/// The VP9 front end through the Recorder: a key frame decodes into a surface and
/// refreshes every slot, then a show-existing frame reads that slot back without
/// another hardware decode.
#[test]
fn vp9_front_decodes_a_keyframe_then_show_existing_reads_its_slot() {
    let mut front = super::vp9::Front::new(Recorder::new(8), 0, (320, 184), 8, &[]).unwrap();
    let shown = front.decode(&super::vp9::tests::keyframe_sample(), 0).unwrap();
    assert!(shown.is_empty(), "the synthetic key frame is not shown");
    assert_eq!(front.accel().pictures, 1, "one hardware picture decoded");
    // show_existing_frame=1, frame_to_show_map_idx=0: bits 10 | profile 00 | 1 | 000.
    let out = front.decode(&[0x88], 42).unwrap();
    assert_eq!(out.len(), 1, "the referenced slot's picture comes back");
    assert_eq!(out[0].pts, 42);
    assert_eq!(front.accel().pictures, 1, "show-existing reads back, it does not decode again");
}
