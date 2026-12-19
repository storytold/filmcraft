//! Support for hardware (OS) video decoders registered by `filmcraft-platform`: the
//! Settings ▸ Playback ▸ Hardware decoding switch, the hardware counters and the reasons for
//! decoding in software that `perf.stats` reports, and
//! what such a decoder needs from an `avcC` / `hvcC` sample entry to behave exactly like our
//! software decoder for the same stream (parameter sets, cropping, colour, pixel aspect, reorder
//! depth, random-access and disposable samples).
//!
//! The software decoders stay the reference: a hardware factory declines streams it cannot
//! decode, and a hardware decoder that fails mid-stream switches to
//! [`crate::software_video_decoder`], so registering one never makes a file undecodable.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use filmcraft_isobmff::{CodecConfig, SampleEntry};

pub use crate::hw_frame::{FrameCodec, FrameStreamInfo, PictureParams};
use crate::video::{avcc_length_size, h264_disposable, hevc_disposable, hvcc_length_size_and_tid, sar_par, vui_color};
use crate::{CodecError, Result};

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Settings ▸ Playback ▸ Hardware decoding: `Auto` (true, the default) lets registered hardware
/// decoders take streams they support; `Off` (false) makes every new decoder a software one.
/// Decoders already created keep running: a source picks the change up when it is reopened.
pub fn set_hardware_decoding(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Whether hardware decoders may be used for new decoders ([`set_hardware_decoding`]).
pub fn hardware_decoding() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

static BACKEND: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);

/// Record the OS decoder backend `filmcraft_platform::register` put in front of our decoders
/// ("VideoToolbox", "Media Foundation"), for `perf.stats`.
pub fn set_hw_backend(name: &'static str) {
    *BACKEND.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(name);
}

/// The registered hardware decoder backend, if any ([`set_hw_backend`]).
pub fn hw_backend() -> Option<&'static str> {
    *BACKEND.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Process-wide hardware decoding counters (they only grow; subtract two snapshots to measure an
/// interval). Frames decoded in software are `GopStats::frames - frames`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HwStats {
    /// Pictures output by hardware decoders.
    pub frames: u64,
    /// Hardware decoders created (one per decoder instance; a seek reuses it).
    pub sessions: u64,
    /// Streams handed to the software decoder without hardware decoding (a factory declined
    /// them: unsupported profile, size, chroma format or bit depth, no hardware, or the
    /// switch is Off; or a lazily started session declined at its first key frame).
    pub declined: u64,
    /// Hardware decoders that failed mid-stream and continued in software.
    pub fallbacks: u64,
}

static FRAMES: AtomicU64 = AtomicU64::new(0);
static SESSIONS: AtomicU64 = AtomicU64::new(0);
static DECLINED: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);

/// The counters so far.
pub fn hw_stats() -> HwStats {
    HwStats {
        frames: FRAMES.load(Ordering::Relaxed),
        sessions: SESSIONS.load(Ordering::Relaxed),
        declined: DECLINED.load(Ordering::Relaxed),
        fallbacks: FALLBACKS.load(Ordering::Relaxed),
    }
}

/// A hardware decoder output `n` pictures.
pub fn note_hw_frames(n: usize) {
    FRAMES.fetch_add(n as u64, Ordering::Relaxed);
}

/// A hardware decoder was created.
pub fn note_hw_session() {
    SESSIONS.fetch_add(1, Ordering::Relaxed);
}

/// A hardware factory declined a stream it is responsible for.
pub fn note_hw_declined() {
    DECLINED.fetch_add(1, Ordering::Relaxed);
}

/// A hardware decoder switched to software mid-stream.
pub fn note_hw_fallback() {
    FALLBACKS.fetch_add(1, Ordering::Relaxed);
}

/// Why streams were decoded in software although a hardware decoder is registered for their
/// codec: one entry per distinct cause, with how often it happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HwDecline {
    /// The decoder that gave the stream up ("VideoToolbox", "Media Foundation", "VA-API", "NVDEC",
    /// or a decoder's own name for a mid-stream failure).
    pub backend: String,
    /// The stream's codec, as [`CodecConfig::name`] gives it.
    pub codec: String,
    /// The stream's picture size in its sample description (0×0 where it has none).
    pub width: u32,
    pub height: u32,
    /// What the decoder said, cut to [`HW_REASON_CHARS`] characters.
    pub reason: String,
    /// The decoder had started and failed part-way: the stream continued in software. False: the
    /// stream was turned down before any picture, and a software decoder made instead.
    pub mid_stream: bool,
    /// Decoders this cause sent to software.
    pub count: u64,
}

/// Distinct causes [`hw_declines`] keeps. A project can hold thousands of clips, each turned down
/// for a reason of its own (a picture size, an error code): the causes past this many are counted
/// in [`HwDeclines::omitted`], not kept.
pub const HW_DECLINES_KEPT: usize = 64;

/// Characters of a reason [`HwDecline::reason`] keeps.
pub const HW_REASON_CHARS: usize = 240;

/// The causes kept so far, in the order they were first seen, and what did not fit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HwDeclines {
    pub causes: Vec<HwDecline>,
    /// Events whose cause was not kept: [`HW_DECLINES_KEPT`] others were seen first.
    pub omitted: u64,
}

impl HwDeclines {
    /// Count one more decoder sent to software by `backend` for the stream `entry` describes.
    pub fn note(&mut self, backend: &str, entry: &SampleEntry, reason: &str, mid_stream: bool) {
        let (width, height) = entry.video.as_ref().map_or((0, 0), |v| (u32::from(v.width), u32::from(v.height)));
        let codec = entry.codec.name();
        let reason: String = reason.chars().take(HW_REASON_CHARS).collect();
        let same = |c: &&mut HwDecline| {
            c.mid_stream == mid_stream && (c.width, c.height) == (width, height) && c.backend == backend && c.codec == codec && c.reason == reason
        };
        if let Some(c) = self.causes.iter_mut().find(same) {
            c.count = c.count.saturating_add(1);
        } else if self.causes.len() < HW_DECLINES_KEPT {
            self.causes.push(HwDecline { backend: backend.to_owned(), codec: codec.to_owned(), width, height, reason, mid_stream, count: 1 });
        } else {
            self.omitted = self.omitted.saturating_add(1);
        }
    }
}

static DECLINES: std::sync::Mutex<HwDeclines> = std::sync::Mutex::new(HwDeclines { causes: Vec::new(), omitted: 0 });

/// Why streams were decoded in software so far in this process (`perf.stats` reports it).
pub fn hw_declines() -> HwDeclines {
    DECLINES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// [`note_hw_declined`], with the reason `backend` gave for turning the stream of `entry` down.
pub fn note_hw_declined_because(backend: &str, entry: &SampleEntry, reason: &str) {
    note_hw_declined();
    DECLINES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).note(backend, entry, reason, false);
}

/// [`note_hw_fallback`], with the error that made `decoder` give the stream of `entry` up.
pub fn note_hw_fallback_because(decoder: &str, entry: &SampleEntry, reason: &str) {
    note_hw_fallback();
    DECLINES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).note(decoder, entry, reason, true);
}

/// The two codecs whose `avcC` / `hvcC` streams hardware decoders take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NalCodec {
    H264,
    Hevc,
}

/// What a decoder needs to know about a length-prefixed H.264 / HEVC stream, from its sample
/// entry's configuration record and active sequence parameter set (parsed with the software
/// decoders' own parsers, so both decoders derive the same values).
#[derive(Clone, Debug)]
pub struct NalStreamInfo {
    pub codec: NalCodec,
    /// NAL unit length-prefix size of the samples (1, 2 or 4).
    pub length_size: usize,
    /// HEVC: highest TemporalId (numTemporalLayers - 1), when signalled.
    pub highest_tid: Option<u8>,
    /// The parameter-set NAL units of the record (header included, emulation prevention kept),
    /// in record order: H.264 SPS then PPS; HEVC VPS, SPS, PPS. SEI arrays are left out.
    pub parameter_sets: Vec<Vec<u8>>,
    /// Coded (decoded) picture size in luma samples.
    pub coded: (u32, u32),
    /// Output (cropped) rectangle in luma samples: x, y, width, height.
    pub crop: (u32, u32, u32, u32),
    /// 0 monochrome, 1 4:2:0, 2 4:2:2, 3 4:4:4.
    pub chroma_format_idc: u32,
    pub bit_depth_luma: u32,
    pub bit_depth_chroma: u32,
    /// Field (PAFF / MBAFF) coding (H.264 `frame_mbs_only_flag` 0).
    pub interlaced: bool,
    /// H.264 `profile_idc` / HEVC `general_profile_idc`.
    pub profile_idc: u8,
    /// Colour of every output picture, as the software decoder reports it (the bitstream's VUI).
    pub color: filmcraft_color::ColorInfo,
    /// Which of `color`'s values the bitstream gives no tag for (they are the defaults).
    pub color_assumed: filmcraft_color::ColorAssumed,
    /// The colour the whole sample entry describes (its `colr` box over the bitstream's) and
    /// which values no tag gives, for decoders that take container colour hints. `color` stays
    /// the bitstream's: VideoToolbox picks its output pixel format (full or video range) from it.
    pub hint_color: Option<(filmcraft_color::ColorInfo, filmcraft_color::ColorAssumed)>,
    /// Pixel aspect ratio, as the software decoder reports it.
    pub par: (u32, u32),
    /// Pictures that may precede a picture in decoding order and follow it in output order
    /// (H.264 `max_num_reorder_frames`, HEVC `sps_max_num_reorder_pics`).
    pub reorder: usize,
}

/// Any stream a hardware decoder can take: what [`crate::hw`]'s hybrid decoder needs to know about
/// it to find restart points and in-band parameter changes.
#[derive(Clone, Debug)]
pub enum StreamInfo {
    Nal(NalStreamInfo),
    Frame(FrameStreamInfo),
}

impl From<NalStreamInfo> for StreamInfo {
    fn from(i: NalStreamInfo) -> Self {
        Self::Nal(i)
    }
}

impl From<FrameStreamInfo> for StreamInfo {
    fn from(i: FrameStreamInfo) -> Self {
        Self::Frame(i)
    }
}

impl StreamInfo {
    /// Whether decoding can restart at `sample` with no earlier state (IDR / IRAP, a key frame).
    pub fn is_irap(&self, sample: &[u8]) -> bool {
        match self {
            Self::Nal(i) => i.is_irap(sample),
            Self::Frame(i) => i.is_random_access(sample),
        }
    }

    /// An HEVC CRA restarts nothing by itself (its RASL pictures need the previous restart point).
    pub fn keeps_previous_restart(&self, sample: &[u8]) -> bool {
        match self {
            Self::Nal(i) => i.codec == NalCodec::Hevc && i.nal_types(sample).any(|t| t == 21),
            Self::Frame(_) => false,
        }
    }

    /// Fill a frame-coded stream's missing format metadata from a key frame (a WebM without
    /// `CodecPrivate`). Returns whether `sample` was such a key frame; NAL streams always return
    /// `false`.
    pub fn absorb_keyframe(&mut self, sample: &[u8]) -> bool {
        match self {
            Self::Nal(_) => false,
            Self::Frame(i) => i.absorb_keyframe(sample),
        }
    }

    /// Whether `sample` carries parameters different from the ones the hardware decoder was set up
    /// with (parameter sets, a sequence header, a key frame of another format).
    pub fn parameters_changed(&self, sample: &[u8]) -> bool {
        match self {
            Self::Nal(i) => {
                let configured: HashSet<&[u8]> = i.parameter_sets.iter().map(|p| without_trailing_zeros(p)).collect();
                let mut checked = HashSet::new();
                i.nals(sample).any(|n| {
                    let n = without_trailing_zeros(n);
                    n.first().is_some_and(|&h| i.is_parameter_set(i.nal_type(h))) && checked.insert(n) && !configured.contains(n)
                })
            }
            Self::Frame(i) => i.parameters_changed(sample),
        }
    }

    /// As the software decoder's [`crate::VideoDecoder::is_random_access`].
    pub fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        match self {
            Self::Nal(i) => i.is_random_access(sample),
            Self::Frame(i) => Some(i.is_random_access(sample)),
        }
    }

    /// As the software decoder's [`crate::VideoDecoder::is_disposable`].
    pub fn is_disposable(&self, sample: &[u8]) -> bool {
        match self {
            Self::Nal(i) => i.is_disposable(sample),
            // A VP8 frame's disposability depends on the decoder's reference and entropy state
            // (`craft_video::vp8::Decoder::is_disposable`): never claim it from the sample alone.
            // Following up with a stateful check is a separate change; VP9 / AV1 have none.
            Self::Frame(_) => false,
        }
    }
}

/// A NAL unit without the zero bytes after its last byte: a NAL unit never ends with 0x00
/// (H.264 7.4.1, H.265 7.4.2), so they are trailing_zero_8bits some muxers keep (ffmpeg in `hvcC`), not
/// part of the parameter set.
fn without_trailing_zeros(nal: &[u8]) -> &[u8] {
    let end = nal.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    nal.get(..end).unwrap_or_default()
}

/// Length-prefixed parameter-set entries (`u16` length + bytes) starting at `pos`.
fn read_sets(rec: &[u8], pos: &mut usize, count: usize, out: &mut Vec<Vec<u8>>) -> Result<()> {
    for _ in 0..count {
        let len = rec
            .get(*pos..*pos + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
            .ok_or_else(|| CodecError::Decode("configuration record truncated".into()))?;
        *pos += 2;
        let nal = rec.get(*pos..*pos + len).ok_or_else(|| CodecError::Decode("configuration record truncated".into()))?;
        *pos += len;
        if !nal.is_empty() {
            out.push(nal.to_vec());
        }
    }
    Ok(())
}

impl NalStreamInfo {
    /// The stream info of an `avcC` / `hvcC` sample entry (`None` for other codecs), with
    /// `hint_color` the colour the whole entry describes (its `colr` box wins over the
    /// bitstream's VUI, except a full-range VUI over a limited-range box, #4476).
    pub fn from_entry(e: &SampleEntry) -> Option<Result<Self>> {
        match &e.codec {
            CodecConfig::Avc(a) => Some(Self::from_avcc(&a.to_bytes()).map(|i| i.with_hint_color(e))),
            CodecConfig::Hevc(c) => Some(Self::from_hvcc(&c.to_bytes()).map(|i| i.with_hint_color(e))),
            _ => None,
        }
    }

    /// The colour `e` describes for decoders that take container hints: its `colr` box over the
    /// bitstream's, with the values neither gives marked assumed.
    fn with_hint_color(mut self, e: &SampleEntry) -> Self {
        self.hint_color = Some(crate::stream_color::from_entry(e, self.crop.2, self.crop.3));
        self
    }

    /// From an `avcC` (AVCDecoderConfigurationRecord) payload.
    pub fn from_avcc(avcc: &[u8]) -> Result<Self> {
        if avcc.len() < 7 || avcc[0] != 1 {
            return Err(CodecError::Decode("bad avcC record".into()));
        }
        let mut sets = Vec::new();
        let mut pos = 6;
        read_sets(avcc, &mut pos, (avcc[5] & 0x1f) as usize, &mut sets)?;
        let nsps = sets.len();
        let npps = *avcc.get(pos).ok_or_else(|| CodecError::Decode("avcC truncated".into()))? as usize;
        pos += 1;
        read_sets(avcc, &mut pos, npps, &mut sets)?;
        let sps_nal = sets.iter().take(nsps).find(|n| n.first().is_some_and(|h| h & 0x1f == 7)).ok_or_else(|| CodecError::Decode("avcC has no SPS".into()))?;
        if sets.len() == nsps {
            return Err(CodecError::Decode("avcC has no PPS".into()));
        }
        let sps = craft_video::h264::decode::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(sps_nal.get(1..).unwrap_or_default()))
            .map_err(|e| CodecError::Decode(e.to_string()))?;
        let crop = sps.crop_rect();
        let vui = sps.vui.clone().unwrap_or_default();
        let color_assumed = crate::stream_color::assumed(&[crate::stream_color::ColorCodes {
            primaries: vui.colour_primaries,
            transfer: vui.transfer_characteristics,
            matrix: vui.matrix_coefficients,
            full_range: Some(vui.full_range),
        }]);
        Ok(Self {
            codec: NalCodec::H264,
            length_size: avcc_length_size(avcc),
            highest_tid: None,
            parameter_sets: sets,
            coded: (sps.width(), sps.height()),
            crop,
            chroma_format_idc: sps.chroma_format_idc,
            bit_depth_luma: sps.bit_depth_luma,
            bit_depth_chroma: sps.bit_depth_chroma,
            interlaced: !sps.frame_mbs_only,
            profile_idc: sps.profile_idc,
            color: vui_color(crop.2, crop.3, vui.colour_primaries, vui.matrix_coefficients, vui.transfer_characteristics, vui.full_range),
            color_assumed,
            hint_color: None,
            par: sar_par(vui.sar),
            // as the software decoder's DPB (`max_reorder`)
            reorder: sps.max_num_reorder_frames().min(sps.max_dpb_frames()),
        })
    }

    /// From an `hvcC` (HEVCDecoderConfigurationRecord) payload.
    pub fn from_hvcc(hvcc: &[u8]) -> Result<Self> {
        if hvcc.len() < 23 || hvcc[0] != 1 {
            return Err(CodecError::Decode("bad hvcC record".into()));
        }
        let (length_size, highest_tid) = hvcc_length_size_and_tid(hvcc);
        let mut sets = Vec::new();
        let mut pos = 23;
        for _ in 0..hvcc[22] {
            let hdr = hvcc.get(pos..pos + 3).ok_or_else(|| CodecError::Decode("hvcC truncated".into()))?;
            let (kind, n) = (hdr[0] & 0x3f, u16::from_be_bytes([hdr[1], hdr[2]]) as usize);
            pos += 3;
            let mut arr = Vec::new();
            read_sets(hvcc, &mut pos, n, &mut arr)?;
            if (32..=34).contains(&kind) {
                sets.extend(arr);
            }
        }
        let nal_type = |n: &[u8]| n.first().map(|h| (h >> 1) & 0x3f);
        let sps_nal = sets.iter().find(|n| nal_type(n) == Some(33)).ok_or_else(|| CodecError::Decode("hvcC has no SPS".into()))?;
        if !sets.iter().any(|n| nal_type(n) == Some(32)) || !sets.iter().any(|n| nal_type(n) == Some(34)) {
            return Err(CodecError::Decode("hvcC lacks a VPS or PPS".into()));
        }
        let sps = craft_video::hevc::decode::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(sps_nal.get(2..).unwrap_or_default()))
            .map_err(|e| CodecError::Decode(e.to_string()))?;
        let crop = sps.crop_rect();
        let vui = sps.vui.clone().unwrap_or_default();
        let color_assumed = crate::stream_color::assumed(&[crate::stream_color::ColorCodes {
            primaries: vui.colour_primaries,
            transfer: vui.transfer_characteristics,
            matrix: vui.matrix_coefficients,
            full_range: Some(vui.full_range),
        }]);
        Ok(Self {
            codec: NalCodec::Hevc,
            length_size,
            highest_tid,
            parameter_sets: sets,
            coded: (sps.width, sps.height),
            crop,
            chroma_format_idc: sps.chroma_format_idc,
            bit_depth_luma: sps.bit_depth_luma,
            bit_depth_chroma: sps.bit_depth_chroma,
            interlaced: false,
            profile_idc: sps.ptl.profile_idc,
            color: vui_color(crop.2, crop.3, vui.colour_primaries, vui.matrix_coefficients, vui.transfer_characteristics, vui.full_range),
            color_assumed,
            hint_color: None,
            par: sar_par(vui.sar),
            reorder: sps.max_num_reorder as usize,
        })
    }

    /// The NAL unit types of a sample's non-empty units, one at a time, as [`Self::nals`] walks them.
    pub fn nal_types(&self, sample: &[u8]) -> impl Iterator<Item = u8> {
        self.nals(sample).filter_map(|n| n.first().map(|&h| self.nal_type(h)))
    }

    /// The NAL units of a length-prefixed sample, one at a time: empty ones too, up to the first that
    /// is cut short, and none for a length size outside 1 to 4. Nothing is listed, because a damaged
    /// sample's empty units would make a list many times the sample's size.
    pub fn nals<'a>(&self, sample: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
        crate::video::nals(sample, self.length_size)
    }

    /// The NAL unit type in a NAL header byte.
    pub fn nal_type(&self, header: u8) -> u8 {
        match self.codec {
            NalCodec::H264 => header & 0x1f,
            NalCodec::Hevc => (header >> 1) & 0x3f,
        }
    }

    /// Whether `t` is a parameter-set NAL unit type (H.264 SPS / PPS / SPS extension, HEVC VPS /
    /// SPS / PPS).
    pub fn is_parameter_set(&self, t: u8) -> bool {
        match self.codec {
            NalCodec::H264 => matches!(t, 7 | 8 | 13 | 15),
            NalCodec::Hevc => (32..=34).contains(&t),
        }
    }

    /// Whether decoding can restart at `sample` with no earlier state: an IDR access unit (H.264)
    /// or an IRAP one (HEVC IDR / CRA / BLA).
    pub fn is_irap(&self, sample: &[u8]) -> bool {
        self.nal_types(sample).any(|t| match self.codec {
            NalCodec::H264 => t == 5,
            NalCodec::Hevc => (16..=23).contains(&t),
        })
    }

    /// As the software decoder's [`crate::VideoDecoder::is_random_access`] for this stream
    /// (length-prefixed samples: unknown, the container's sync flags are trusted).
    pub fn is_random_access(&self, _sample: &[u8]) -> Option<bool> {
        None
    }

    /// As the software decoder's [`crate::VideoDecoder::is_disposable`] for this stream.
    pub fn is_disposable(&self, sample: &[u8]) -> bool {
        match self.codec {
            NalCodec::H264 => h264_disposable(sample, self.length_size),
            NalCodec::Hevc => hevc_disposable(sample, self.length_size, self.highest_tid),
        }
    }

    /// Output picture size (cropped).
    pub fn size(&self) -> (u32, u32) {
        (self.crop.2, self.crop.3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An H.264 sample entry of `w`×`h` (its parameter sets are never read here).
    fn entry(w: u16, h: u16) -> SampleEntry {
        SampleEntry::video(filmcraft_isobmff::FourCc(*b"avc1"), CodecConfig::Avc(Default::default()), w, h)
    }

    #[test]
    fn declines_are_tallied_by_cause_and_bounded() {
        let small = entry(64, 36);
        let large = entry(8192, 4320);
        let mut d = HwDeclines::default();
        d.note("A", &small, "no hardware decoder", false);
        d.note("A", &small, "no hardware decoder", false);
        // another picture size, another decoder, and a failure part-way are causes of their own
        d.note("A", &large, "no hardware decoder", false);
        d.note("B", &small, "no hardware decoder", false);
        d.note("A", &small, "no hardware decoder", true);
        let counts: Vec<(&str, u32, bool, u64)> = d.causes.iter().map(|c| (c.backend.as_str(), c.width, c.mid_stream, c.count)).collect();
        assert_eq!(counts, [("A", 64, false, 2), ("A", 8192, false, 1), ("B", 64, false, 1), ("A", 64, true, 1)]);
        assert_eq!(d.causes[0].codec, small.codec.name());
        // A reason of its own for every clip of a large project: the list stops growing, nothing
        // is lost from the count, and a cause already listed still counts.
        let seen = d.causes.len() as u64;
        for i in 0..10_000u32 {
            d.note("A", &small, &format!("error {i}"), false);
        }
        d.note("A", &small, "no hardware decoder", false);
        assert_eq!(d.causes.len(), HW_DECLINES_KEPT);
        assert_eq!(d.causes.iter().map(|c| c.count).sum::<u64>() + d.omitted, seen + 1 + 10_000 + 1);
        assert_eq!(d.causes[0].count, 3);
        // a reason is kept short, whole characters only
        let mut d = HwDeclines::default();
        d.note("A", &small, &"é".repeat(10 * HW_REASON_CHARS), false);
        assert_eq!(d.causes[0].reason.chars().count(), HW_REASON_CHARS);
    }

    #[test]
    fn a_reason_given_with_a_decline_or_a_fallback_is_reported_and_counted() {
        // the tally is the process's: this picture size is this test's alone
        let entry = entry(74, 38);
        let mine = || hw_declines().causes.into_iter().filter(|c| (c.width, c.height) == (74, 38)).collect::<Vec<_>>();
        let before = hw_stats();
        note_hw_declined_because("Test", &entry, "profile not supported");
        note_hw_fallback_because("Test decoder", &entry, "the session failed");
        let after = hw_stats();
        assert!(after.declined > before.declined && after.fallbacks > before.fallbacks);
        let causes = mine();
        assert_eq!(causes.len(), 2);
        assert!(causes.iter().any(|c| !c.mid_stream && c.backend == "Test" && c.reason == "profile not supported" && c.count == 1));
        assert!(causes.iter().any(|c| c.mid_stream && c.backend == "Test decoder" && c.reason == "the session failed" && c.count == 1));
    }

    #[test]
    fn switch_defaults_to_auto() {
        // other tests in this process may flip it; only check the round trip
        let was = hardware_decoding();
        set_hardware_decoding(false);
        assert!(!hardware_decoding());
        set_hardware_decoding(true);
        assert!(hardware_decoding());
        set_hardware_decoding(was);
    }

    #[test]
    fn hostile_records_are_errors() {
        for rec in [&[][..], &[1, 2, 3], &[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 9, 0x67], &[0; 30]] {
            assert!(NalStreamInfo::from_avcc(rec).is_err());
            assert!(NalStreamInfo::from_hvcc(rec).is_err());
        }
    }

    fn hevc_info(parameter_sets: Vec<Vec<u8>>) -> NalStreamInfo {
        NalStreamInfo {
            codec: NalCodec::Hevc,
            length_size: 4,
            highest_tid: None,
            parameter_sets,
            coded: (16, 16),
            crop: (0, 0, 16, 16),
            chroma_format_idc: 1,
            bit_depth_luma: 8,
            bit_depth_chroma: 8,
            interlaced: false,
            profile_idc: 1,
            color: filmcraft_color::ColorInfo::REC709,
            color_assumed: filmcraft_color::ColorAssumed::default(),
            hint_color: None,
            par: (1, 1),
            reorder: 0,
        }
    }

    #[test]
    fn nal_splitting_is_bounded() {
        let info = hevc_info(Vec::new());
        // CRA (21) then a length that runs past the end
        let s = [0, 0, 0, 2, 21 << 1, 1, 0xff, 0xff, 0xff, 0xff, 1];
        assert_eq!(info.nal_types(&s).collect::<Vec<_>>(), vec![21]);
        assert!(info.is_irap(&s));
        assert!(!info.is_irap(&[0, 0, 0, 2, 1 << 1, 1]));
    }

    /// `NalStreamInfo::nals` as it was when it listed every unit, kept only as the oracle the walk
    /// is compared against.
    fn listed(sample: &[u8], ls: usize) -> Vec<&[u8]> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while let Some(pre) = sample.get(pos..pos.saturating_add(ls)) {
            if !(1..=4).contains(&ls) {
                break;
            }
            let len = pre.iter().fold(0usize, |a, &b| (a << 8) | b as usize);
            pos += ls;
            let Some(n) = sample.get(pos..pos.saturating_add(len)) else { break };
            pos += len;
            out.push(n);
        }
        out
    }

    #[test]
    fn walked_units_are_the_listed_ones() {
        // Every sample of up to 6 of these bytes, so that empty, whole and cut-short units and
        // prefixes all come up for each length size, then every cut of a sample whose last unit is
        // longer than a 1-byte length can say.
        const BYTES: [u8; 5] = [0, 1, 2, 3, 0xff];
        let n = BYTES.len();
        let short = (0..=6u32).flat_map(|len| (0..n.pow(len)).map(move |k| (0..len).map(|d| BYTES[k / n.pow(d) % n]).collect::<Vec<u8>>()));
        let cuts = (2..=4).flat_map(|ls: usize| {
            let mut framed = Vec::new();
            for unit in [&[][..], &[0x26, 1], &[2; 300]] {
                framed.extend_from_slice(&unit.len().to_be_bytes()[size_of::<usize>() - ls..]);
                framed.extend_from_slice(unit);
            }
            (0..=framed.len()).map(move |end| framed[..end].to_vec())
        });
        let mut checked = 0;
        for sample in short.chain(cuts) {
            for ls in 0..=5 {
                let info = NalStreamInfo { length_size: ls, ..hevc_info(Vec::new()) };
                assert_eq!(info.nals(&sample).collect::<Vec<_>>(), listed(&sample, ls), "{sample:?}, {ls}-byte lengths");
                checked += 1;
            }
        }
        assert!(checked > n.pow(6), "the samples were generated");
    }

    /// With 1-byte lengths a damaged sample of zeros is one empty unit per byte.
    #[test]
    fn units_are_walked_one_at_a_time() {
        let zeros = vec![0u8; 1 << 22];
        let info = NalStreamInfo { length_size: 1, ..hevc_info(Vec::new()) };
        let mut walk = info.nals(&zeros);
        assert_eq!(walk.next(), Some(&[][..]));
        // a list of the units would know how many are left
        assert!(walk.size_hint().0 < zeros.len() - 1, "the units ahead were counted: {:?}", walk.size_hint());
        assert_eq!(info.nal_types(&zeros).next(), None, "an empty unit has no type");
    }

    /// 32 MiB of zeros with 1-byte lengths: as many empty units as bytes.
    const ZERO_SAMPLE: usize = 1 << 25;

    /// Every lookup walks a zero-filled sample's empty units. Run alone by
    /// `a_zero_sample_is_walked_in_little_memory`, which measures its memory.
    #[test]
    #[ignore = "run alone by a_zero_sample_is_walked_in_little_memory, which measures its memory"]
    fn walk_a_zero_sample() {
        let zeros = vec![0u8; ZERO_SAMPLE];
        let nal = NalStreamInfo { length_size: 1, ..hevc_info(Vec::new()) };
        assert_eq!(nal.nals(&zeros).count(), ZERO_SAMPLE);
        assert_eq!(nal.nal_types(&zeros).count(), 0, "an empty unit has no type");
        let info = StreamInfo::Nal(nal);
        assert!(!info.is_irap(&zeros) && !info.keeps_previous_restart(&zeros) && !info.parameters_changed(&zeros));
    }

    /// The lookups keep nothing per unit: walking the sample costs little beyond holding it.
    #[test]
    fn a_zero_sample_is_walked_in_little_memory() {
        let Some(peak) = filmcraft_testkit::memory::peak_of_test_alone("hw::tests::walk_a_zero_sample") else { return };
        assert!(peak < 2 * ZERO_SAMPLE as u64, "walking a {ZERO_SAMPLE} byte sample peaked at {peak} bytes");
    }

    #[test]
    fn parameter_sets_compare_without_trailing_zero_bytes() {
        // the hvcC PPS of an ffmpeg-muxed file and the in-band one of its first sample (#1483)
        let hvcc_pps = vec![0x44, 0x01, 0xe0, 0xf7, 0xc0, 0x4c, 0x90, 0x00];
        let info = StreamInfo::Nal(hevc_info(vec![hvcc_pps.clone()]));
        let sample = |nal: &[u8]| {
            let mut v = (nal.len() as u32).to_be_bytes().to_vec();
            v.extend_from_slice(nal);
            v
        };
        assert!(!info.parameters_changed(&sample(&hvcc_pps)), "the same PPS");
        assert!(!info.parameters_changed(&sample(&hvcc_pps[..7])), "a trailing zero byte is not part of the NAL unit");
        assert!(!info.parameters_changed(&sample(&[&hvcc_pps[..], &[0, 0]].concat())), "nor are several");
        assert!(info.parameters_changed(&sample(&hvcc_pps[..6])), "a missing byte that is not zero is a change");
        assert!(info.parameters_changed(&sample(&[0x44, 0x01, 0xe0, 0xf7, 0xc0, 0x4c, 0x91])), "another PPS is a change");
    }

    #[test]
    fn repeated_parameter_sets_are_checked_once_per_distinct_nal() {
        let pps = vec![0x44, 0x01, 0xe0, 0xf7, 0xc0, 0x4c, 0x90];
        let info = StreamInfo::Nal(hevc_info(std::iter::repeat_n(pps.clone(), 256).collect()));
        let mut sample = Vec::new();
        for _ in 0..256 {
            sample.extend_from_slice(&(pps.len() as u32).to_be_bytes());
            sample.extend_from_slice(&pps);
        }
        assert!(!info.parameters_changed(&sample));
    }
}
