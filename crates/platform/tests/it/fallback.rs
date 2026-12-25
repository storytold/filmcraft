//! [`HybridDecoder`] fallback on every platform, with a stand-in "hardware" decoder (our software
//! decoder that starts failing after N samples, as a lost hardware session does): the output must
//! be exactly the software decoder's, whatever sample the failure hits. Also: in-band parameter
//! sets that differ from the sample entry's switch to software; identical ones do not; and a
//! damaged sample that the hardware decoded but the software decoder rejects, inside the replayed
//! run, loses no picture.

use crate::common;

use common::*;
use filmcraft_codecs::hw::{FrameStreamInfo, NalStreamInfo, StreamInfo};
use filmcraft_codecs::{DecodedFrame, Result, VideoDecoder};
use filmcraft_platform::HybridDecoder;

/// The stream info the decoder factories would make for `entry`: NAL codecs first, then the
/// frame codecs (`vp09` / `av01`).
fn stream_info(entry: &filmcraft_isobmff::SampleEntry) -> StreamInfo {
    if let Some(info) = NalStreamInfo::from_entry(entry).transpose().expect("a NAL sample entry parses") {
        return StreamInfo::Nal(info);
    }
    match FrameStreamInfo::from_entry(entry) {
        Some(Ok(info)) => StreamInfo::Frame(info),
        Some(Err(e)) => panic!("frame stream info: {e}"),
        None => panic!("no stream info for {}", entry.codec.name()),
    }
}

/// Decodes like the software decoder until `fail_after` samples were fed, then fails every call
/// (its pending pictures stay retrievable through `flush`, as with a real session).
struct Failing {
    inner: Box<dyn VideoDecoder>,
    fail_after: usize,
    fed: usize,
}

impl VideoDecoder for Failing {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        self.fed += 1;
        if self.fed > self.fail_after {
            return Err(filmcraft_codecs::CodecError::Decode("session invalidated (test)".into()));
        }
        self.inner.decode(sample, pts)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.inner.flush()
    }
    fn reset(&mut self) {
        self.inner.reset();
    }
    fn name(&self) -> &str {
        "stand-in hardware"
    }
}

/// Like [`Failing`], but its `flush` also forgets the parameter sets accepted in band
/// (the inner decoder restarts from the configured ones), as an NVDEC or Media
/// Foundation session does when it clears its primed/headers state at a flush.
struct Reloading {
    inner: Box<dyn VideoDecoder>,
    fail_after: usize,
    fed: usize,
}

impl VideoDecoder for Reloading {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        self.fed += 1;
        if self.fed > self.fail_after {
            return Err(filmcraft_codecs::CodecError::Decode("session invalidated (test)".into()));
        }
        self.inner.decode(sample, pts)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        let out = self.inner.flush();
        self.inner.reset();
        out
    }
    fn reset(&mut self) {
        self.inner.reset();
    }
    fn flush_reloads_headers(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "stand-in hardware"
    }
}

/// Like [`Reloading`], but after a flush it rejects the next sample outright (as
/// Media Foundation does with a dependent picture after a drain, before reloading
/// any headers): the hybrid falls back and must replay continuously, with no
/// restart at the flush boundary.
struct RejectingReload {
    inner: Box<dyn VideoDecoder>,
    reject_next: bool,
}

impl VideoDecoder for RejectingReload {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if self.reject_next {
            self.reject_next = false;
            return Err(filmcraft_codecs::CodecError::Decode("drained: restarts only at an IDR picture (test)".into()));
        }
        self.inner.decode(sample, pts)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.reject_next = true;
        let out = self.inner.flush();
        self.inner.reset();
        out
    }
    fn reset(&mut self) {
        self.inner.reset();
    }
    fn flush_reloads_headers(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "stand-in hardware"
    }
}

/// Like [`Reloading`], but skips leading (RASL) pictures after a CRA-started run
/// without feeding them to the inner decoder, as NVDEC, Media Foundation and
/// VideoToolbox do: parameter sets those samples carry never take effect in
/// "hardware". Like NVDEC, a flush clears whether a sample was fed but keeps
/// the skip state, and a skipped sample does not mark the run as fed.
struct SkipsRasl {
    inner: Box<dyn VideoDecoder>,
    info: NalStreamInfo,
    primed: bool,
    skip_rasl: bool,
}

impl VideoDecoder for SkipsRasl {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let types = self.info.nal_types(sample);
        if types.iter().any(|t| (16..=23).contains(t)) {
            self.skip_rasl = !self.primed && types.iter().any(|t| (16..=21).contains(t) && !(19..=20).contains(t));
        } else if self.skip_rasl && types.iter().any(|t| matches!(t, 8 | 9)) {
            return Ok(Vec::new());
        }
        self.primed = true;
        self.inner.decode(sample, pts)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.primed = false;
        let out = self.inner.flush();
        self.inner.reset();
        out
    }
    fn reset(&mut self) {
        self.primed = false;
        self.skip_rasl = false;
        self.inner.reset();
    }
    fn flush_reloads_headers(&self) -> bool {
        true
    }
    fn name(&self) -> &str {
        "stand-in hardware"
    }
}

fn hybrid(s: &Stream, fail_after: usize) -> HybridDecoder {
    let info = stream_info(&s.entry);
    let inner = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
    HybridDecoder::new(Box::new(Failing { inner, fail_after, fed: 0 }), s.entry.clone(), info)
}

/// A decoder that gave a stream up part-way is reported with its name and its error. The list
/// of causes is the process's and bounded: with it full (other tests of this binary), the event
/// is counted as omitted.
#[test]
fn a_mid_stream_failure_is_reported_with_its_reason() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, FIXTURES[0].0) else { return };
    let s = read_stream(&path);
    let reported = || {
        let d = filmcraft_codecs::hw::hw_declines();
        let mine = d
            .causes
            .iter()
            .filter(|c| c.mid_stream && c.backend == "stand-in hardware" && c.codec == s.entry.codec.name() && c.reason.contains("session invalidated (test)"));
        (mine.map(|c| c.count).sum::<u64>(), d.omitted)
    };
    let (listed, omitted) = reported();
    let fallbacks = filmcraft_codecs::hw::hw_stats().fallbacks;
    let mut d = hybrid(&s, 3);
    decode_all(&mut d, &s.samples);
    assert!(!d.is_hardware(), "fell back");
    assert!(filmcraft_codecs::hw::hw_stats().fallbacks > fallbacks, "counted as before");
    let (listed_after, omitted_after) = reported();
    assert!(listed_after > listed || omitted_after > omitted, "the failure is reported with its reason, or as omitted");
}

#[test]
fn failures_anywhere_continue_with_the_software_output() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    for (name, _) in FIXTURES {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let syncs: Vec<usize> = (0..s.samples.len()).filter(|&i| s.sync[i]).collect();
        let [_, k, .., last] = syncs[..] else { panic!("{name}: three GOPs or more") };
        // The stream up to a few samples into its last GOP: past the last failure point the
        // hybrid only passes the software decoder's output on.
        let samples = &s.samples[..(last + 6).min(s.samples.len())];
        let reference = decode_all(filmcraft_codecs::software_video_decoder(&s.entry).unwrap().as_mut(), samples);
        // The hybrid's paths differ by what the replay log holds and what the hardware had
        // pending: in the first GOP (nothing out yet, then pictures held for reordering), at and
        // just after the second restart point (the log starts over, or an HEVC CRA keeps the GOP
        // before it), at the last one (a CRA drops the GOP before the previous one), at the last
        // sample and never. Failing anywhere else takes one of those paths.
        let points = [0, 1, 3, 7, k, k + 1, k + 2, k + 5, last, last + 2, samples.len() - 1, samples.len()];
        for fail_after in points {
            let mut d = hybrid(&s, fail_after);
            let out = decode_all(&mut d, samples);
            assert_eq!(d.is_hardware(), fail_after >= samples.len(), "{name}: fell back at {fail_after}");
            assert_same(&format!("{name} failing after {fail_after} samples"), &out, &reference);
        }
        // a failure after a seek (reset) into the second GOP
        let tail = &samples[k..];
        let expect = decode_all(filmcraft_codecs::software_video_decoder(&s.entry).unwrap().as_mut(), tail);
        let mut d = hybrid(&s, k + 4);
        decode_all(&mut d, &samples[..k]);
        d.reset();
        assert_same(&format!("{name} failing after a seek"), &decode_all(&mut d, tail), &expect);
    }
}

#[test]
fn changed_in_band_parameter_sets_switch_to_software() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "h264_high.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let sps = info.parameter_sets[0].clone();
    let with_sps = |sps: &[u8], sample: &[u8]| {
        let mut v = (sps.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(sps);
        v.extend_from_slice(sample);
        v
    };
    // the same SPS repeated in band at every sync sample: stays in "hardware"
    let same: Vec<_> = s.samples.iter().zip(&s.sync).map(|((x, p), &k)| (if k { with_sps(&sps, x) } else { x.clone() }, *p)).collect();
    let mut d = hybrid(&s, usize::MAX);
    let out = decode_all(&mut d, &same);
    assert!(d.is_hardware());
    assert_same("repeated SPS", &out, &decode_all(filmcraft_codecs::software_video_decoder(&s.entry).unwrap().as_mut(), &same));
    // the same SPS values under another nal_ref_idc at the second sync sample: the
    // semantic comparison sees the same decoding parameters (the header byte is not
    // one), so it stays in "hardware" like the repeated SPS (a trailing zero byte is
    // likewise not a change)
    let mut ref_sps = sps.clone();
    ref_sps[0] ^= 0x40;
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).unwrap();
    let ref_changed: Vec<_> = s.samples.iter().enumerate().map(|(i, (x, p))| (if i == k { with_sps(&ref_sps, x) } else { x.clone() }, *p)).collect();
    let mut d = hybrid(&s, usize::MAX);
    let out = decode_all(&mut d, &ref_changed);
    assert!(d.is_hardware(), "nal_ref_idc-only SPS change: hardware");
    assert_same("nal_ref_idc-only SPS change", &out, &decode_all(filmcraft_codecs::software_video_decoder(&s.entry).unwrap().as_mut(), &ref_changed));
    // an SPS whose max_num_ref_frames was raised: a genuinely different SPS at the
    // second sync sample switches to software (the session was sized from the
    // configured SPS)
    let raised_sps = raise_max_num_ref_frames(&sps);
    let changed: Vec<_> = s.samples.iter().enumerate().map(|(i, (x, p))| (if i == k { with_sps(&raised_sps, x) } else { x.clone() }, *p)).collect();
    let mut d = hybrid(&s, usize::MAX);
    let out = decode_all(&mut d, &changed);
    assert!(!d.is_hardware(), "changed SPS: software");
    assert_same("changed SPS", &out, &decode_all(filmcraft_codecs::software_video_decoder(&s.entry).unwrap().as_mut(), &changed));
}

/// Like [`Failing`], but tolerant of one damaged sample the way a GPU can be: at `damaged_at` it
/// decodes the intact sample instead of the one it is given (which the software decoder rejects).
struct Tolerant {
    inner: Box<dyn VideoDecoder>,
    intact: Vec<u8>,
    damaged_at: usize,
    fail_after: usize,
    fed: usize,
}

impl VideoDecoder for Tolerant {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        let i = self.fed;
        self.fed += 1;
        if self.fed > self.fail_after {
            return Err(filmcraft_codecs::CodecError::Decode("session invalidated (test)".into()));
        }
        self.inner.decode(if i == self.damaged_at { &self.intact } else { sample }, pts)
    }
    fn flush(&mut self) -> Vec<DecodedFrame> {
        self.inner.flush()
    }
    fn reset(&mut self) {
        self.inner.reset();
    }
    fn name(&self) -> &str {
        "stand-in hardware"
    }
}

/// Feed `samples` then flush, carrying on past samples the decoder rejects (as playback does);
/// returns the pictures and the indices of the rejected samples.
fn decode_lenient(d: &mut dyn VideoDecoder, samples: &[(Vec<u8>, i64)]) -> (Vec<DecodedFrame>, Vec<usize>) {
    let (mut out, mut rejected) = (Vec::new(), Vec::new());
    for (i, (s, p)) in samples.iter().enumerate() {
        match d.decode(s, *p) {
            Ok(f) => out.extend(f),
            Err(_) => rejected.push(i),
        }
    }
    out.extend(d.flush());
    (out, rejected)
}

/// The sample's NAL unit with its header kept and its payload overwritten: the slice header no
/// longer parses, so the software decoder rejects the sample.
fn damaged(sample: &[u8], nal_header: usize) -> Vec<u8> {
    let mut v = sample.to_vec();
    let start = (4 + nal_header).min(v.len());
    v[start..].fill(0xff);
    v
}

/// A replay (after the hardware fails) that meets a sample the software decoder rejects must go
/// on to the end of the replayed run, like decoding in software does, and must not lose the
/// pictures it decoded before that sample: every picture the software decoder outputs for the
/// stream is output, once and in order, and from the next restart point on the pictures are the
/// software decoder's.
#[test]
fn a_sample_software_rejects_during_the_replay_loses_no_pictures() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let (mut checked, mut nal) = (0, 0);
    for (name, _) in FIXTURES {
        let Some(path) = named(&ff, name) else { continue };
        let s = read_stream(&path);
        let info = stream_info(&s.entry);
        if matches!(info, StreamInfo::Frame(_)) {
            // No disposable-picture hint for the frame codecs: no damaged-sample case to build.
            continue;
        }
        nal += 1;
        let header = if name.starts_with("hevc") { 2 } else { 1 };
        // the second restart point, and a disposable picture before it that is not the first sample
        let Some(next) = (1..s.samples.len()).find(|&i| s.sync[i]) else { continue };
        let Some(d) = (2..next.saturating_sub(2)).find(|&i| info.is_disposable(&s.samples[i].0)) else { continue };
        // the first two GOPs: the replay and the restart after it
        let end = (next + 1..s.samples.len()).find(|&i| s.sync[i]).unwrap_or(s.samples.len());
        let mut stream = s.samples[..end].to_vec();
        stream[d].0 = damaged(&s.samples[d].0, header);
        let (reference, rejected) = decode_lenient(filmcraft_codecs::software_video_decoder(&s.entry).unwrap().as_mut(), &stream);
        assert_eq!(rejected, [d], "{name}: the software decoder rejects the damaged sample (and only it)");
        let restart = stream[next..].iter().map(|x| x.1).min().unwrap();
        // failing at the damaged sample itself (the software decoder rejects the failed sample
        // too), and after the hardware had decoded it
        for fail_after in [d, d + 1, d + 2, next - 1] {
            let tolerant = Tolerant {
                inner: filmcraft_codecs::software_video_decoder(&s.entry).unwrap(),
                intact: s.samples[d].0.clone(),
                damaged_at: d,
                fail_after,
                fed: 0,
            };
            let mut h = HybridDecoder::new(Box::new(tolerant), s.entry.clone(), info.clone());
            let (out, errors) = decode_lenient(&mut h, &stream);
            let what = format!("{name}: sample {d} damaged, hardware failing after {fail_after}");
            assert!(!h.is_hardware(), "{what}: fell back");
            // the damaged sample is reported as the software decoder reports it, unless the
            // hardware had already decoded it
            assert_eq!(errors, if fail_after == d { vec![d] } else { vec![] }, "{what}: rejected samples");
            let pts: Vec<i64> = out.iter().map(|f| f.pts).collect();
            assert!(pts.windows(2).all(|w| w[0] < w[1]), "{what}: pictures once and in order: {pts:?}");
            let lost: Vec<i64> = reference.iter().map(|f| f.pts).filter(|p| !pts.contains(p)).collect();
            assert!(lost.is_empty(), "{what}: lost pictures at pts {lost:?}");
            let from = |v: &[DecodedFrame]| v.iter().position(|f| f.pts >= restart).unwrap_or(v.len());
            assert_same(&format!("{what}, from the next restart point"), &out[from(&out)..], &reference[from(&reference)..]);
        }
        checked += 1;
    }
    assert_eq!(checked, nal, "every NAL fixture has a damaged-sample case");
}

/// The HEVC PPS with `init_qp` raised by one (bit splice at the se(v) code), so the
/// in-band PPS decodes differently from the configured one while remaining decodable.
fn bump_init_qp(pps: &[u8]) -> Option<Vec<u8>> {
    fn unescape(rbsp: &[u8]) -> Vec<u8> {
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
    fn escape(rbsp: &[u8]) -> Vec<u8> {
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
    struct Bits<'a> {
        data: &'a [u8],
        pos: usize,
    }
    impl Bits<'_> {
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
    let rbsp = unescape(pps.get(2..)?);
    let mut r = Bits { data: &rbsp, pos: 0 };
    r.ue()?; // pps_pic_parameter_set_id
    r.ue()?; // pps_seq_parameter_set_id
    r.bit()?; // dependent_slice_segments_enabled_flag
    r.bit()?; // output_flag_present_flag
    r.skip(3)?; // num_extra_slice_header_bits
    r.bit()?; // sign_data_hiding_enabled_flag
    r.bit()?; // cabac_init_present_flag
    r.ue()?; // num_ref_idx_l0_default_active_minus1
    r.ue()?; // num_ref_idx_l1_default_active_minus1
    let start = r.pos;
    let value = r.se()? + 1; // init_qp_minus26, raised by one
    let len = r.pos - start;
    let k2 = if value > 0 {
        2 * value - 1
    } else if value < 0 {
        -2 * value
    } else {
        0
    } as u32;
    let code = format!("{:b}", k2 + 1);
    let mut ue = vec![false; code.len() - 1];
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
    out.extend(escape(&packed));
    Some(out)
}

/// The H.264 SPS (1-byte NAL header included) with `max_num_ref_frames` raised by one
/// (bit splice at its ue(v) code), so the in-band SPS differs semantically from the
/// configured one while remaining decodable and not changing slice syntax.
fn raise_max_num_ref_frames(sps: &[u8]) -> Vec<u8> {
    fn unescape(rbsp: &[u8]) -> Vec<u8> {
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
    fn escape(rbsp: &[u8]) -> Vec<u8> {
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
    struct Bits<'a> {
        data: &'a [u8],
        pos: usize,
    }
    impl Bits<'_> {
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
    let rbsp = unescape(sps.get(1..).expect("an SPS NAL"));
    let mut r = Bits { data: &rbsp, pos: 0 };
    r.skip(24).expect("profile, constraint flags and level");
    r.ue().expect("sps id");
    let chroma = r.ue().expect("chroma format");
    if chroma == 3 {
        r.bit().expect("separate colour plane flag");
    }
    r.ue().expect("bit depth luma");
    r.ue().expect("bit depth chroma");
    r.bit().expect("qpprime flag");
    assert_eq!(r.bit().expect("scaling matrix present flag"), 0, "fixture SPS has no scaling lists");
    r.ue().expect("log2 max frame num");
    match r.ue().expect("pic order cnt type") {
        0 => {
            r.ue().expect("log2 max poc lsb");
        }
        1 => {
            r.bit().expect("delta poc always zero flag");
            r.se().expect("offset for non ref pic");
            r.se().expect("offset for top to bottom field");
            let cycle = r.ue().expect("ref frames in poc cycle") as usize;
            for _ in 0..cycle {
                r.se().expect("poc cycle offset");
            }
        }
        _ => {}
    }
    let start = r.pos;
    let value = r.ue().expect("max_num_ref_frames") + 1;
    let len = r.pos - start;
    let code = format!("{:b}", value + 1);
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
    let mut out = sps[..1].to_vec();
    out.extend(escape(&packed));
    out
}

#[test]
fn cra_pruning_keeps_the_snapshot_for_fallback_replay() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let cras: Vec<usize> = s.samples.iter().enumerate().filter(|(_, (x, _))| info.nal_types(x).contains(&21)).map(|(i, _)| i).collect();
    if cras.len() < 2 {
        eprintln!("hevc_main fixture has {} CRA samples, skipping", cras.len());
        return;
    }
    let set_of = |ty: u8| info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == ty).cloned();
    let (vps, sps, pps) = (set_of(32).expect("fixture VPS"), set_of(33).expect("fixture SPS"), set_of(34).expect("fixture PPS"));
    let bumped_pps = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    let prefix = |n: &[u8], out: &mut Vec<u8>| {
        out.extend_from_slice(&(n.len() as u32).to_be_bytes()[4 - info.length_size..]);
        out.extend_from_slice(n);
    };
    let strip_sets = |sample: &[u8]| {
        let mut out = Vec::new();
        for nal in info.nals(sample) {
            if !info.is_parameter_set(info.nal_type(nal[0])) {
                prefix(nal, &mut out);
            }
        }
        out
    };
    // The Replay shape: the container PPS (here the entry's, with init_qp raised) differs
    // from the PPS the slices were encoded with (the original, carried in band on the
    // first IDR). Hardware accepts it semantically and decodes with the in-band PPS; the
    // CRAs carry no sets, so after the second CRA prunes the replay log to the first CRA,
    // only the promoted boundary snapshot still holds the original PPS for a software
    // replay.
    let mut entry2 = s.entry.clone();
    if let filmcraft_isobmff::CodecConfig::Hevc(cfg) = &mut entry2.codec {
        for array in &mut cfg.arrays {
            if array.nal_type == 34 {
                array.nalus = vec![bumped_pps.clone()];
            }
        }
    }
    let info2 = NalStreamInfo::from_entry(&entry2).unwrap().unwrap();
    let mut crafted: Vec<(Vec<u8>, i64)> = s.samples.clone();
    let mut first = Vec::new();
    for set in [&vps, &sps, &pps] {
        prefix(set, &mut first);
    }
    first.extend_from_slice(&strip_sets(&s.samples[0].0));
    crafted[0].0 = first;
    for &c in &cras {
        crafted[c].0 = strip_sets(&crafted[c].0.clone());
    }
    let reference = decode_all(filmcraft_codecs::software_video_decoder(&entry2).unwrap().as_mut(), &crafted);
    // Hardware (the stand-in, decoding with the in-band PPS as real hardware does) fails
    // shortly after the second CRA: the replay log was pruned to the first CRA, whose
    // snapshot must carry the original PPS.
    let inner = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let mut d = HybridDecoder::new(Box::new(Failing { inner, fail_after: cras[1] + 2, fed: 0 }), entry2, info2);
    let out = decode_all(&mut d, &crafted);
    assert!(!d.is_hardware(), "fell back after the second CRA");
    assert_same("CRA snapshot seeding", &out, &reference);
}

fn strip_parameter_sets(info: &NalStreamInfo, sample: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in info.nals(sample) {
        if !info.is_parameter_set(info.nal_type(nal[0])) {
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes()[4 - info.length_size..]);
            out.extend_from_slice(nal);
        }
    }
    out
}

fn prepend_nal(info: &NalStreamInfo, nal: &[u8], sample: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(nal.len() as u32).to_be_bytes()[4 - info.length_size..]);
    out.extend_from_slice(nal);
    out.extend_from_slice(sample);
    out
}

/// A backward seek must restart from the configured parameter sets, exactly like a fresh
/// decoder: the seek target relies on the sample entry's PPS even though an in-band PPS
/// with a different `init_qp` was adopted earlier in the stream, and a later hardware
/// failure replays from the seek target with the configured sets (not the adopted ones).
#[test]
fn a_seek_after_adopting_a_pps_replays_with_the_configured_sets() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("a second sync sample");
    // The first IDR relies on the configured PPS; the next sample carries the bumped one.
    let mut crafted: Vec<(Vec<u8>, i64)> = s.samples.clone();
    crafted[0].0 = strip_parameter_sets(&info, &s.samples[0].0);
    crafted[1].0 = prepend_nal(&info, &bumped, &s.samples[1].0);
    let end = k.min(7);
    let fail_at = end - 1;
    // Two pre-seek feeds, then post-seek samples 0..fail_at succeed; fail_at fails.
    let inner = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
    let mut d = HybridDecoder::new(Box::new(Failing { inner, fail_after: 2 + fail_at, fed: 0 }), s.entry.clone(), info);
    for (sample, pts) in &crafted[..2] {
        d.decode(sample, *pts).unwrap();
    }
    assert!(d.is_hardware(), "the bumped PPS was adopted without a fallback");
    d.reset();
    let mut out = Vec::new();
    for (sample, pts) in &crafted[..fail_at] {
        out.extend(d.decode(sample, *pts).unwrap());
        assert!(d.is_hardware(), "hardware still active after the seek");
    }
    out.extend(d.decode(&crafted[fail_at].0, crafted[fail_at].1).unwrap());
    assert!(!d.is_hardware(), "fell back at the injected failure");
    for (sample, pts) in &crafted[fail_at + 1..end] {
        out.extend(d.decode(sample, *pts).unwrap());
    }
    out.extend(d.flush());
    let (reference, rejected) = decode_lenient(filmcraft_codecs::software_video_decoder(&s.entry).unwrap().as_mut(), &crafted[..end]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    assert_same("seek replay with the configured sets", &out, &reference);
}

/// A flush that reloads the configured headers (NVDEC, Media Foundation) must also drop
/// the adopted sets from the tracker: the restart point after the flush snapshots the
/// configured sets, so a later failure replays them, not the pre-flush in-band ones.
#[test]
fn a_flush_reloading_headers_replays_with_the_configured_sets() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("a second sync sample");
    // The sample entry's PPS is the bumped one; the first IDR carries the original PPS
    // in band (the CRA test's crafting), and the second sync sample relies on the
    // configured (bumped) one, which a reloading flush prepends again.
    let mut entry2 = s.entry.clone();
    if let filmcraft_isobmff::CodecConfig::Hevc(cfg) = &mut entry2.codec {
        for array in &mut cfg.arrays {
            if array.nal_type == 34 {
                array.nalus = vec![bumped.clone()];
            }
        }
    }
    let info2 = NalStreamInfo::from_entry(&entry2).unwrap().unwrap();
    let set_of = |ty: u8| info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == ty).cloned().expect("fixture parameter set");
    let mut crafted: Vec<(Vec<u8>, i64)> = s.samples.clone();
    let mut first = strip_parameter_sets(&info, &s.samples[0].0);
    for set in [&pps, &set_of(33), &set_of(32)] {
        first = prepend_nal(&info, set, &first);
    }
    crafted[0].0 = first;
    crafted[k].0 = strip_parameter_sets(&info, &s.samples[k].0);
    let fail_at = k + 2;
    assert!(fail_at < s.samples.len(), "the fixture continues past the failure point");
    let inner = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let mut d = HybridDecoder::new(Box::new(Reloading { inner, fail_after: fail_at, fed: 0 }), entry2.clone(), info2);
    for (i, (sample, pts)) in crafted[..k].iter().enumerate() {
        d.decode(sample, *pts).unwrap_or_else(|e| panic!("phase 1 sample {i}: {e}"));
    }
    assert!(d.is_hardware(), "the bumped PPS was adopted without a fallback");
    d.flush();
    assert!(d.is_hardware(), "still hardware after the flush");
    let mut out = Vec::new();
    for (sample, pts) in &crafted[k..fail_at] {
        out.extend(d.decode(sample, *pts).unwrap());
        assert!(d.is_hardware(), "hardware still active after the flush");
    }
    out.extend(d.decode(&crafted[fail_at].0, crafted[fail_at].1).unwrap());
    assert!(!d.is_hardware(), "fell back at the injected failure");
    out.extend(d.flush());
    // Reference through the same flush boundary: a fresh software decoder flushed and
    // reset where the stand-in backend reloads its headers (configured sets restored,
    // state dropped). Decoding the whole crafted stream without that boundary would
    // retain the in-band PPS across the flush and could accept a replay that does
    // the same. Compare *all* post-flush output, not only pictures from the restart
    // sample's pts on: the restart is a CRA whose RASL pictures (earlier pts) the
    // restarted decoder skips, and a replay that wrongly emits one must fail here
    // instead of being sliced away.
    let mut reference_decoder = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let (_reference, rejected) = decode_lenient(reference_decoder.as_mut(), &crafted[..k]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    reference_decoder.flush();
    reference_decoder.reset();
    let (tail, rejected) = decode_lenient(reference_decoder.as_mut(), &crafted[k..=fail_at]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    assert_same("flush replay with the configured sets", &out, &tail);
}

/// A backend that rejects the first sample after a reloading flush — before it
/// reloads anything, as Media Foundation does with a dependent picture after a
/// drain — never entered the new run, so the fallback replay must stay
/// continuous: no marker, no decoder restart at the flush boundary.
#[test]
fn a_rejected_continuation_after_a_reloading_flush_replays_continuously() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("a second sync sample");
    let mut entry2 = s.entry.clone();
    if let filmcraft_isobmff::CodecConfig::Hevc(cfg) = &mut entry2.codec {
        for array in &mut cfg.arrays {
            if array.nal_type == 34 {
                array.nalus = vec![bumped.clone()];
            }
        }
    }
    let info2 = NalStreamInfo::from_entry(&entry2).unwrap().unwrap();
    let set_of = |ty: u8| info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == ty).cloned().expect("fixture parameter set");
    let mut crafted: Vec<(Vec<u8>, i64)> = s.samples.clone();
    let mut first = strip_parameter_sets(&info, &s.samples[0].0);
    for set in [&pps, &set_of(33), &set_of(32)] {
        first = prepend_nal(&info, set, &first);
    }
    crafted[0].0 = first;
    // Flush mid-GOP, before a dependent (non-sync) picture: that is the sample
    // Media Foundation rejects after a drain, before reloading any headers.
    let j = (1..s.samples.len()).find(|&i| !s.sync[i]).expect("a dependent sample");
    assert!(j < k, "the dependent sample precedes the second sync sample");
    assert!(!info.is_irap(&crafted[j].0), "the rejected sample must not be an IRAP");
    let end = (k + 4).min(s.samples.len());
    let inner = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let mut d = HybridDecoder::new(Box::new(RejectingReload { inner, reject_next: false }), entry2.clone(), info2);
    let mut out = Vec::new();
    for (sample, pts) in &crafted[..j] {
        out.extend(d.decode(sample, *pts).unwrap());
    }
    assert!(d.is_hardware(), "hardware before the flush");
    out.extend(d.flush());
    out.extend(d.decode(&crafted[j].0, crafted[j].1).unwrap());
    assert!(!d.is_hardware(), "rejected continuation fell back");
    for (sample, pts) in &crafted[j + 1..end] {
        out.extend(d.decode(sample, *pts).unwrap());
    }
    out.extend(d.flush());
    let (reference, rejected) = decode_lenient(filmcraft_codecs::software_video_decoder(&entry2).unwrap().as_mut(), &crafted[..end]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    assert_same("continuous replay after a rejected continuation", &out, &reference);
}

/// A repeat-free IDR rejected after a reloading flush never entered the reload
/// run, so its restart snapshot must keep the sets adopted before the flush:
/// the fallback replay seeds with those, not with the configured ones.
#[test]
fn a_rejected_idr_after_a_reloading_flush_keeps_the_adopted_seed() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    // The entry's PPS is the bumped one; the first IDR carries the original PPS in
    // band, so the tracker adopts the original as effective.
    let mut entry2 = s.entry.clone();
    if let filmcraft_isobmff::CodecConfig::Hevc(cfg) = &mut entry2.codec {
        for array in &mut cfg.arrays {
            if array.nal_type == 34 {
                array.nalus = vec![bumped.clone()];
            }
        }
    }
    let info2 = NalStreamInfo::from_entry(&entry2).unwrap().unwrap();
    let set_of = |ty: u8| info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == ty).cloned().expect("fixture parameter set");
    // The fixture's MP4 samples carry no sets in band (they live in the sample
    // entry), so prepend the original sets to the first IDR: the tracker adopts
    // the original PPS as effective while the entry configures the bumped one.
    let mut first = strip_parameter_sets(&info, &s.samples[0].0);
    for set in [&pps, &set_of(33), &set_of(32)] {
        first = prepend_nal(&info, set, &first);
    }
    let inner = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let mut d = HybridDecoder::new(Box::new(RejectingReload { inner, reject_next: false }), entry2.clone(), info2);
    d.decode(&first, s.samples[0].1).unwrap();
    assert!(d.is_hardware(), "hardware with the in-band PPS adopted");
    d.flush();
    // The same IDR (the fixture's only true IDR), stripped of its sets and at a
    // fresh pts, rejected by the backend before it reloads anything.
    let bare_idr = strip_parameter_sets(&info, &s.samples[0].0);
    let mut out = d.decode(&bare_idr, 999).unwrap();
    out.extend(d.flush());
    assert!(!d.is_hardware(), "rejected IDR fell back");
    // Reference: a fresh software decoder from the bumped entry, seeded with the
    // adopted (original) sets, decoding the bare IDR.
    let set_of = |ty: u8| info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == ty).cloned().expect("fixture parameter set");
    let mut seed = Vec::new();
    for set in [&pps, &set_of(33), &set_of(32)] {
        seed = prepend_nal(&info, set, &seed);
    }
    let (reference, rejected) = decode_lenient(filmcraft_codecs::software_video_decoder(&entry2).unwrap().as_mut(), &[(seed, 0), (bare_idr, 999)]);
    assert!(rejected.is_empty(), "the software decoder accepts the seeded IDR: {rejected:?}");
    assert_same("rejected IDR replay with the adopted seed", &out, &reference);
}

/// A post-flush sample that repeats the sets adopted before the flush is
/// accepted with the reload: hardware restarted from the configured sets and
/// then adopted the repeated ones again, so they stay effective. A later
/// bare IDR snapshots them, and a fallback there must replay with the
/// repeated (adopted) PPS, not the configured one.
#[test]
fn a_repeated_adopted_pps_after_a_flush_stays_effective_for_a_later_fallback() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    // The entry's PPS is the bumped one; the IDR carries the original PPS in
    // band, so the tracker adopts the original as effective.
    let mut entry2 = s.entry.clone();
    if let filmcraft_isobmff::CodecConfig::Hevc(cfg) = &mut entry2.codec {
        for array in &mut cfg.arrays {
            if array.nal_type == 34 {
                array.nalus = vec![bumped.clone()];
            }
        }
    }
    let info2 = NalStreamInfo::from_entry(&entry2).unwrap().unwrap();
    let set_of = |ty: u8| info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == ty).cloned().expect("fixture parameter set");
    // The fixture's MP4 samples carry no sets in band (they live in the sample
    // entry), so prepend the original sets to the IDR.
    let mut first = strip_parameter_sets(&info, &s.samples[0].0);
    for set in [&pps, &set_of(33), &set_of(32)] {
        first = prepend_nal(&info, set, &first);
    }
    let bare_idr = strip_parameter_sets(&info, &s.samples[0].0);
    let inner = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let mut d = HybridDecoder::new(Box::new(Reloading { inner, fail_after: 2, fed: 0 }), entry2.clone(), info2);
    d.decode(&first, s.samples[0].1).unwrap();
    assert!(d.is_hardware(), "hardware with the in-band PPS adopted");
    d.flush();
    // The accepted post-flush sample repeats the adopted sets: hardware
    // reloads the configured ones, then adopts these again.
    d.decode(&first, 1000).unwrap();
    assert!(d.is_hardware(), "the accepted repeat stayed on hardware");
    // A bare IDR restarts the log and snapshots the effective sets; the
    // injected failure there falls back and must replay it with the
    // repeated PPS.
    let mut out = d.decode(&bare_idr, 2000).unwrap();
    out.extend(d.flush());
    assert!(!d.is_hardware(), "the bare IDR fell back");
    // Reference: a fresh software decoder from the bumped entry decoding the
    // accepted repeat (which adopts the original PPS in band) and then the
    // bare IDR. The repeat's picture is the carried hardware frame the
    // fallback output starts with.
    let (reference, rejected) = decode_lenient(filmcraft_codecs::software_video_decoder(&entry2).unwrap().as_mut(), &[(first, 1000), (bare_idr, 2000)]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    assert_same("bare IDR replay with the repeated adopted PPS", &out, &reference);
}

/// A leading picture carrying a changed PPS must fall back *before* adoption:
/// backends that skip RASL access units (NVDEC, Media Foundation, VideoToolbox)
/// never feed those sets to the hardware, so adopting them would seed a later
/// replay with sets hardware never used.
#[test]
fn a_leading_picture_with_changed_sets_falls_back_before_adoption() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("a second sync sample");
    let r = (k + 1..s.samples.len()).find(|&i| info.nal_types(&s.samples[i].0).iter().any(|t| matches!(t, 8 | 9))).expect("a RASL sample after the CRA");
    let mut crafted: Vec<(Vec<u8>, i64)> = s.samples.clone();
    crafted[k].0 = strip_parameter_sets(&info, &s.samples[k].0);
    crafted[r].0 = prepend_nal(&info, &bumped, &s.samples[r].0);
    let end = (r + 3).min(s.samples.len());
    let inner = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
    let mut d = HybridDecoder::new(Box::new(SkipsRasl { inner, info: info.clone(), primed: false, skip_rasl: false }), s.entry.clone(), info);
    let mut out = Vec::new();
    for (sample, pts) in &crafted[..k] {
        out.extend(d.decode(sample, *pts).unwrap());
    }
    assert!(d.is_hardware(), "hardware before the flush");
    out.extend(d.flush());
    for (sample, pts) in &crafted[k..r] {
        out.extend(d.decode(sample, *pts).unwrap());
        assert!(d.is_hardware(), "hardware until the leading picture");
    }
    out.extend(d.decode(&crafted[r].0, crafted[r].1).unwrap());
    assert!(!d.is_hardware(), "changed sets on a leading picture: software");
    for (sample, pts) in &crafted[r + 1..end] {
        out.extend(d.decode(sample, *pts).unwrap());
    }
    out.extend(d.flush());
    // Reference through the same flush boundary (flushed and reset at k, where
    // the stand-in reloads): the restarted decoder skips the CRA's RASL
    // pictures, exactly as the hybrid's hardware phase and marker replay do.
    let mut reference_decoder = filmcraft_codecs::software_video_decoder(&s.entry).unwrap();
    let (mut reference, rejected) = decode_lenient(reference_decoder.as_mut(), &crafted[..k]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    reference_decoder.flush();
    reference_decoder.reset();
    let (tail, rejected) = decode_lenient(reference_decoder.as_mut(), &crafted[k..end]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    reference.extend(tail);
    assert_same("leading-picture fallback replay", &out, &reference);
}

/// A leading (RASL) picture as the first sample after a header-reloading flush:
/// a skipping backend (NVDEC, Media Foundation, VideoToolbox) returns without
/// feeding it, so the pending reload never happened at that sample. The hybrid
/// must fall back rather than record the reload and rebuild the active sets
/// from sets the hardware never took (which would seed a later replay with
/// them after a bare restart reloaded the configured ones).
#[test]
fn a_leading_picture_as_the_first_sample_after_a_reloading_flush_falls_back() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("a second sync sample");
    assert!(info.nal_types(&s.samples[k].0).iter().any(|t| (16..=21).contains(t) && !(19..=20).contains(t)), "the second sync sample is a CRA");
    let r = (k + 1..s.samples.len()).find(|&i| info.nal_types(&s.samples[i].0).iter().any(|t| matches!(t, 8 | 9))).expect("a RASL sample after the CRA");
    // Entry configured with the bumped PPS; the IDR at 0 and the CRA at k
    // carry the original sets in band (adopted, differing only in init_qp) and
    // the RASL at r repeats the original PPS.
    let mut entry2 = s.entry.clone();
    if let filmcraft_isobmff::CodecConfig::Hevc(cfg) = &mut entry2.codec {
        for array in &mut cfg.arrays {
            if array.nal_type == 34 {
                array.nalus = vec![bumped.clone()];
            }
        }
    }
    let info2 = NalStreamInfo::from_entry(&entry2).unwrap().unwrap();
    let set_of = |ty: u8| info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == ty).cloned().expect("fixture parameter set");
    let mut crafted: Vec<(Vec<u8>, i64)> = s.samples.clone();
    for i in [0, k] {
        crafted[i].0 = strip_parameter_sets(&info, &s.samples[i].0);
        for set in [&pps, &set_of(33), &set_of(32)] {
            crafted[i].0 = prepend_nal(&info, set, &crafted[i].0);
        }
    }
    crafted[r].0 = strip_parameter_sets(&info, &s.samples[r].0);
    crafted[r].0 = prepend_nal(&info, &pps, &crafted[r].0);
    let end = (r + 3).min(s.samples.len());
    let inner = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let mut d = HybridDecoder::new(Box::new(SkipsRasl { inner, info: info2.clone(), primed: false, skip_rasl: false }), entry2.clone(), info2);
    let mut out = Vec::new();
    for (sample, pts) in &crafted[..k] {
        out.extend(d.decode(sample, *pts).unwrap());
    }
    assert!(d.is_hardware(), "hardware before the first flush");
    out.extend(d.flush());
    // The CRA at k is the first sample after the flush, so the backend starts a
    // CRA run (skipping its RASL pictures) and reloads the configured sets
    // before adopting the CRA's in-band ones.
    out.extend(d.decode(&crafted[k].0, crafted[k].1).unwrap());
    assert!(d.is_hardware(), "the CRA after the flush stayed on hardware");
    out.extend(d.flush());
    // The first sample after this flush is a RASL repeating the adopted PPS.
    out.extend(d.decode(&crafted[r].0, crafted[r].1).unwrap());
    assert!(!d.is_hardware(), "a leading picture after a reloading flush fell back");
    for (sample, pts) in &crafted[r + 1..end] {
        out.extend(d.decode(sample, *pts).unwrap());
    }
    out.extend(d.flush());
    // Reference through the accepted reload boundary at k (the flush after k was
    // never accepted: the skipped RASL never entered a reload run).
    let mut reference_decoder = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let (mut reference, rejected) = decode_lenient(reference_decoder.as_mut(), &crafted[..k]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    reference_decoder.reset();
    let (tail, rejected) = decode_lenient(reference_decoder.as_mut(), &crafted[k..end]);
    assert!(rejected.is_empty(), "the software decoder accepts the crafted stream: {rejected:?}");
    reference.extend(tail);
    assert_same("leading picture after a reloading flush", &out, &reference);
}

/// Draft mode must survive the software-decoder restart at a reload marker:
/// a reset decoder rebuilds its inner decoder with draft off.
#[test]
fn draft_mode_survives_the_replay_restart_at_a_reload_marker() {
    let ff = filmcraft_testkit::require_ffmpeg!();
    let Some(path) = named(&ff, "hevc_main.mp4") else { return };
    let s = read_stream(&path);
    let info = NalStreamInfo::from_entry(&s.entry).unwrap().unwrap();
    let pps = info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == 34).expect("fixture PPS").clone();
    let bumped = bump_init_qp(&pps).expect("fixture PPS init_qp can be raised");
    let k = (1..s.samples.len()).find(|&i| s.sync[i]).expect("a second sync sample");
    let mut entry2 = s.entry.clone();
    if let filmcraft_isobmff::CodecConfig::Hevc(cfg) = &mut entry2.codec {
        for array in &mut cfg.arrays {
            if array.nal_type == 34 {
                array.nalus = vec![bumped.clone()];
            }
        }
    }
    let info2 = NalStreamInfo::from_entry(&entry2).unwrap().unwrap();
    let set_of = |ty: u8| info.parameter_sets.iter().find(|n| info.nal_type(n[0]) == ty).cloned().expect("fixture parameter set");
    let mut crafted: Vec<(Vec<u8>, i64)> = s.samples.clone();
    let mut first = strip_parameter_sets(&info, &s.samples[0].0);
    for set in [&pps, &set_of(33), &set_of(32)] {
        first = prepend_nal(&info, set, &first);
    }
    crafted[0].0 = first;
    crafted[k].0 = strip_parameter_sets(&info, &s.samples[k].0);
    // Fail a few samples after the CRA (which the backend accepted, recording
    // the marker): everything collected from the failing decode on is replay /
    // software output, so the draft flag past the marker is directly observable.
    let fail_at = k + 3;
    let inner = filmcraft_codecs::software_video_decoder(&entry2).unwrap();
    let mut d = HybridDecoder::new(Box::new(Reloading { inner, fail_after: fail_at, fed: 0 }), entry2, info2);
    d.set_draft(true);
    for (sample, pts) in &crafted[..k] {
        d.decode(sample, *pts).unwrap();
    }
    assert!(d.is_hardware(), "hardware before the flush");
    d.flush();
    for (sample, pts) in &crafted[k..fail_at] {
        d.decode(sample, *pts).unwrap();
    }
    assert!(d.is_hardware(), "hardware until the injected failure");
    let mut out = Vec::new();
    out.extend(d.decode(&crafted[fail_at].0, crafted[fail_at].1).unwrap());
    assert!(!d.is_hardware(), "fell back at the injected failure");
    for (sample, pts) in &crafted[fail_at + 1..(k + 12).min(crafted.len())] {
        out.extend(d.decode(sample, *pts).unwrap());
    }
    out.extend(d.flush());
    assert!(!out.is_empty(), "replay produced pictures");
    assert!(out.iter().filter(|f| f.pts >= crafted[k].1).any(|f| f.draft), "draft mode survived the marker restart");
}
