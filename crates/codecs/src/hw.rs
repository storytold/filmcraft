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
            Self::Nal(i) => i.codec == NalCodec::Hevc && i.nal_types(sample).contains(&21),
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
            Self::Nal(i) => i.parameters_changed(sample),
            Self::Frame(i) => i.parameters_changed(sample),
        }
    }

    /// The parameter-set NAL units carried by `sample`, as owned copies in the same form
    /// the configured sets are stored; empty for non-NAL streams and set-free samples. A
    /// decoder that accepts a sample semantically (see [`StreamInfo::parameters_changed`])
    /// can adopt these as the active sets, so a later software replay starts from the
    /// parameters the hardware decoder actually used.
    pub fn parameter_sets_in(&self, sample: &[u8]) -> Vec<Vec<u8>> {
        match self {
            Self::Nal(i) => i.parameter_sets_in(sample),
            Self::Frame(_) => Vec::new(),
        }
    }

    /// Whether an in-band H.264 SPS needs a deeper reorder buffer than the configured
    /// stream info carries (`reorder`). Backends that emit pictures in decoding order
    /// and pace release by the configured depth (VideoToolbox) must not accept such a
    /// sample; backends that recompute from the active SPS (VA-API) may.
    pub fn reorder_grew(&self, sample: &[u8]) -> bool {
        match self {
            Self::Nal(i) => i.reorder_grew(sample),
            Self::Frame(_) => false,
        }
    }

    /// The (NAL type, id, layer) a parameter set answers to, for retaining sets by
    /// identity (the HEVC layer matters: decoders ignore non-base layers, so a layer-1
    /// PPS must never evict the retained layer-0 PPS with the same id);
    /// `None` for non-parameter NAL units and non-NAL streams.
    pub fn parameter_set_key(&self, nal: &[u8]) -> Option<(u8, u32, u32)> {
        match self {
            Self::Nal(i) => i.parameter_set_key(nal),
            Self::Frame(_) => None,
        }
    }

    /// The NAL unit type of `nal` under this stream's codec, for grouping sets the
    /// identity key does not cover (H.264 SPS extensions).
    pub fn nal_kind(&self, nal: &[u8]) -> Option<u8> {
        match self {
            Self::Nal(i) => nal.first().map(|&h| i.nal_type(h)),
            Self::Frame(_) => None,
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

/// The RBSP of a parameter-set NAL (header stripped, emulation prevention removed), as the
/// software decoders' parsers take it.
fn param_rbsp(nal: &[u8], header: usize) -> Option<Vec<u8>> {
    nal.get(header..).map(filmcraft_bitstream::unescape_rbsp)
}

/// Field-by-field equality over the listed fields.
macro_rules! fields_eq {
    ($a:expr, $b:expr, [$($f:ident),+ $(,)?]) => {
        true $(&& $a.$f == $b.$f)+
    };
}

/// H.264 SPS tables by id, for PPS parsing: (configured sets only, configured sets with the
/// sample's own SPSs over them). Built once per `parameters_changed` call.
type H264SpsTables = (Vec<Option<craft_video::h264::decode::params::Sps>>, Vec<Option<craft_video::h264::decode::params::Sps>>);

impl NalStreamInfo {
    /// Whether `sample` carries a parameter set that differs from the configured ones in a
    /// field decoding depends on. Byte equality is only the fast path: capture muxers repeat
    /// the SPS in band with a fuller VUI (or a different level) than the sample entry kept, and
    /// that alone must not retire hardware decoding for the whole stream.
    pub fn parameter_sets_in(&self, sample: &[u8]) -> Vec<Vec<u8>> {
        self.nals(sample)
            .into_iter()
            .filter(|n| n.first().is_some_and(|&h| self.is_parameter_set(self.nal_type(h))))
            .map(|n| without_trailing_zeros(n).to_vec())
            .collect()
    }

    pub fn reorder_grew(&self, sample: &[u8]) -> bool {
        if self.codec != NalCodec::H264 {
            return false;
        }
        type H264Sps = craft_video::h264::decode::params::Sps;
        self.nals(sample).into_iter().any(|n| {
            n.first().is_some_and(|&h| self.nal_type(h) == 7)
                && param_rbsp(n, 1).and_then(|r| H264Sps::parse(&r).ok()).is_some_and(|s| s.max_num_reorder_frames().min(s.max_dpb_frames()) > self.reorder)
        })
    }

    pub fn parameter_set_key(&self, nal: &[u8]) -> Option<(u8, u32, u32)> {
        type H264Pps = craft_video::h264::decode::params::Pps;
        type H264Sps = craft_video::h264::decode::params::Sps;
        type HevcPps = craft_video::hevc::decode::params::Pps;
        type HevcSps = craft_video::hevc::decode::params::Sps;
        type HevcVps = craft_video::hevc::decode::params::Vps;
        let ty = self.nal_type(*nal.first()?);
        if !self.is_parameter_set(ty) {
            return None;
        }
        let id = match (self.codec, ty) {
            (NalCodec::H264, 7) => param_rbsp(nal, 1).and_then(|r| H264Sps::parse(&r).ok())?.id,
            (NalCodec::H264, 8) => {
                // A PPS parses against the configured SPS table.
                let mut table: Vec<Option<H264Sps>> = vec![None; 32];
                for n in self.sets_of_type(7) {
                    if let Some(s) = param_rbsp(n, 1).and_then(|r| H264Sps::parse(&r).ok()) {
                        let at = s.id as usize;
                        table[at] = Some(s);
                    }
                }
                param_rbsp(nal, 1).and_then(|r| H264Pps::parse(&r, &table).ok())?.id
            }
            (NalCodec::Hevc, 32) => u32::from(param_rbsp(nal, 2).and_then(|r| HevcVps::parse(&r).ok())?.id),
            (NalCodec::Hevc, 33) => param_rbsp(nal, 2).and_then(|r| HevcSps::parse(&r).ok())?.id,
            (NalCodec::Hevc, 34) => param_rbsp(nal, 2).and_then(|r| HevcPps::parse(&r).ok())?.id,
            _ => return None,
        };
        // nuh_layer_id: HEVC packs it across the two header bytes (1 + 6 + 6 bits);
        // H.264 has no layers.
        let layer = match self.codec {
            NalCodec::Hevc => u32::from(((nal.first()? & 1) << 5) | (nal.get(1)? >> 3)),
            NalCodec::H264 => 0,
        };
        Some((ty, id, layer))
    }

    fn parameters_changed(&self, sample: &[u8]) -> bool {
        let configured: HashSet<&[u8]> = self.parameter_sets.iter().map(|p| without_trailing_zeros(p)).collect();
        // Split the sample once, and (for H.264) build the SPS tables once: a sample with
        // many byte-distinct PPS NALs must not rescan the sample or rebuild the tables for
        // each of them.
        let nals: Vec<&[u8]> = self.nals(sample).into_iter().map(without_trailing_zeros).collect();
        let tables = (self.codec == NalCodec::H264).then(|| self.h264_sps_tables(&nals));
        let mut checked = HashSet::new();
        nals.iter().copied().any(|n| {
            n.first().is_some_and(|&h| self.is_parameter_set(self.nal_type(h)))
                && checked.insert(n)
                && !configured.contains(n)
                && !self.same_parameters(n, tables.as_ref())
        })
    }

    /// The SPS tables an H.264 PPS parses against: the configured sets alone, and the
    /// configured sets with the sample's own SPSs over them (for the in-band PPS).
    fn h264_sps_tables(&self, sample_nals: &[&[u8]]) -> H264SpsTables {
        type H264Sps = craft_video::h264::decode::params::Sps;
        let parse_sps = |n: &[u8]| param_rbsp(n, 1).and_then(|r| H264Sps::parse(&r).ok());
        let table = |extra: &[&[u8]]| -> Vec<Option<H264Sps>> {
            let mut table: Vec<Option<H264Sps>> = vec![None; 32];
            for n in self.sets_of_type(7).chain(extra.iter().copied()) {
                if let Some(s) = parse_sps(n) {
                    let id = s.id as usize;
                    table[id] = Some(s);
                }
            }
            table
        };
        let inband_sps: Vec<&[u8]> = sample_nals.iter().copied().filter(|n| n.first().is_some_and(|&h| h & 0x1f == 7)).collect();
        (table(&[]), table(&inband_sps))
    }

    /// Whether the in-band set `nal` (not byte-equal to any configured set) parses to the same
    /// decoding-relevant parameters as the configured set of the same kind and id. Anything
    /// unparsable counts as changed, so doubt keeps the software fallback.
    fn same_parameters(&self, nal: &[u8], tables: Option<&H264SpsTables>) -> bool {
        match self.codec {
            NalCodec::H264 => self.same_h264_parameters(nal, tables),
            NalCodec::Hevc => self.same_hevc_parameters(nal),
        }
    }

    fn sets_of_type(&self, ty: u8) -> impl Iterator<Item = &[u8]> {
        let codec = self.codec;
        self.parameter_sets.iter().map(|n| without_trailing_zeros(n)).filter(move |n| n.first().is_some_and(|&h| nal_type_of(codec, h) == ty))
    }

    fn same_h264_parameters(&self, nal: &[u8], tables: Option<&H264SpsTables>) -> bool {
        type H264Sps = craft_video::h264::decode::params::Sps;
        type H264Pps = craft_video::h264::decode::params::Pps;
        let parse_sps = |n: &[u8]| param_rbsp(n, 1).and_then(|r| H264Sps::parse(&r).ok());
        match nal.first().map(|&h| h & 0x1f) {
            Some(7) => {
                let Some(inband) = parse_sps(nal) else { return false };
                // Constraint flags, level and the VUI signal the stream; they do not change
                // how its slices decode, so they are not compared.
                // The VUI also signals colour and aspect, which the stream info (and so the
                // hardware decoder's output) carries: a change there is a changed stream
                // even though no slice decodes differently.
                let appearance = |s: &H264Sps| {
                    let vui = s.vui.clone().unwrap_or_default();
                    let crop = s.crop_rect();
                    (vui_color(crop.2, crop.3, vui.colour_primaries, vui.matrix_coefficients, vui.transfer_characteristics, vui.full_range), sar_par(vui.sar))
                };
                // Reorder depth paces picture release in decoders that keep the configured
                // stream info, so two depths that are both signalled must agree. An absent
                // bitstream restriction signals nothing (the shortened container SPS of a
                // capture derives reorder 0 where its fuller in-band twin signals 4, and
                // VA-API recomputes from the active SPS and decodes it correctly). The DPB
                // depth is derived on both sides (level, reference count, restriction), so
                // it must not grow in band: that is the level-change case, and a hardware
                // session sized from the configured SPS would under-allocate.
                let signalled = |s: &H264Sps| s.vui.as_ref().and_then(|v| v.bitstream_restriction.as_ref()).map(|br| br.max_num_reorder_frames);
                self.sets_of_type(7).filter_map(&parse_sps).any(|c| {
                    c.id == inband.id
                        && appearance(&c) == appearance(&inband)
                        && match (signalled(&c), signalled(&inband)) {
                            (Some(a), Some(b)) => a == b,
                            _ => true,
                        }
                        && inband.max_dpb_frames() <= c.max_dpb_frames()
                        && fields_eq!(
                            c,
                            inband,
                            [
                                profile_idc,
                                chroma_format_idc,
                                separate_colour_plane,
                                bit_depth_luma,
                                bit_depth_chroma,
                                qpprime_y_zero_transform_bypass,
                                scaling,
                                log2_max_frame_num,
                                pic_order_cnt_type,
                                log2_max_poc_lsb,
                                delta_pic_order_always_zero,
                                offset_for_non_ref_pic,
                                offset_for_top_to_bottom_field,
                                offset_for_ref_frame,
                                max_num_ref_frames,
                                gaps_in_frame_num_allowed,
                                pic_width_in_mbs,
                                pic_height_in_map_units,
                                frame_mbs_only,
                                mb_adaptive_frame_field,
                                direct_8x8_inference,
                                frame_crop
                            ]
                        )
                })
            }
            Some(8) => {
                // A PPS parses against its SPS table: the configured one for the configured
                // sets, and the sample's own SPSs over it for the in-band one. `tables`
                // carries both, built once for the whole sample.
                let Some((configured_table, inband_table)) = tables else { return false };
                let parse_pps = |n: &[u8], spss: &[Option<H264Sps>]| param_rbsp(n, 1).and_then(|r| H264Pps::parse(&r, spss).ok());
                let Some(inband) = parse_pps(nal, inband_table) else { return false };
                self.sets_of_type(8).filter_map(|n| parse_pps(n, configured_table)).any(|c| {
                    c.id == inband.id
                        && fields_eq!(
                            c,
                            inband,
                            [
                                sps_id,
                                entropy_coding_mode,
                                bottom_field_pic_order_in_frame_present,
                                num_slice_groups,
                                slice_group_map_type,
                                num_ref_idx_l0_default_active,
                                num_ref_idx_l1_default_active,
                                weighted_pred,
                                weighted_bipred_idc,
                                pic_init_qp,
                                pic_init_qs,
                                chroma_qp_index_offset,
                                deblocking_filter_control_present,
                                constrained_intra_pred,
                                redundant_pic_cnt_present,
                                transform_8x8_mode,
                                pic_scaling_matrix_present,
                                second_chroma_qp_index_offset,
                                scaling
                            ]
                        )
                })
            }
            // SPS extensions and subset SPS: no semantic comparison, byte equality (already
            // failed) is the only pass.
            _ => false,
        }
    }

    fn same_hevc_parameters(&self, nal: &[u8]) -> bool {
        type HevcSps = craft_video::hevc::decode::params::Sps;
        type HevcPps = craft_video::hevc::decode::params::Pps;
        type HevcVps = craft_video::hevc::decode::params::Vps;
        // Only a configured set in the same layer (same identity key) may excuse this one:
        // a same-id set in another layer comparing equal on fields must not hide a change.
        let key = self.parameter_set_key(nal);
        let same_layer = |n: &[u8]| self.parameter_set_key(n) == key;
        match nal.first().map(|&h| (h >> 1) & 0x3f) {
            Some(32) => {
                let parse = |n: &[u8]| param_rbsp(n, 2).and_then(|r| HevcVps::parse(&r).ok());
                let Some(inband) = parse(nal) else { return false };
                // Tier, level and compatibility flags signal capabilities; they do not change
                // how the slices decode.
                self.sets_of_type(32).filter(|n| same_layer(n)).filter_map(&parse).any(|c| {
                    c.id == inband.id
                        && c.max_sub_layers_minus1 == inband.max_sub_layers_minus1
                        && c.ptl.profile_space == inband.ptl.profile_space
                        && c.ptl.profile_idc == inband.ptl.profile_idc
                })
            }
            Some(33) => {
                let parse = |n: &[u8]| param_rbsp(n, 2).and_then(|r| HevcSps::parse(&r).ok());
                let Some(inband) = parse(nal) else { return false };
                // The VUI signals the stream and is not compared as a whole, but its colour
                // and aspect values are carried by the stream info, so they count (see the
                // H.264 SPS above); the PTL counts only by profile (see the VPS above).
                let appearance = |s: &HevcSps| {
                    let vui = s.vui.clone().unwrap_or_default();
                    let crop = s.crop_rect();
                    (vui_color(crop.2, crop.3, vui.colour_primaries, vui.matrix_coefficients, vui.transfer_characteristics, vui.full_range), sar_par(vui.sar))
                };
                self.sets_of_type(33).filter(|n| same_layer(n)).filter_map(&parse).any(|c| {
                    c.id == inband.id
                        && appearance(&c) == appearance(&inband)
                        && c.ptl.profile_space == inband.ptl.profile_space
                        && c.ptl.profile_idc == inband.ptl.profile_idc
                        && fields_eq!(
                            c,
                            inband,
                            [
                                vps_id,
                                max_sub_layers_minus1,
                                chroma_format_idc,
                                separate_colour_plane,
                                width,
                                height,
                                conf_win,
                                bit_depth_luma,
                                bit_depth_chroma,
                                log2_max_poc_lsb,
                                max_dec_pic_buffering,
                                max_num_reorder,
                                max_latency_increase_plus1,
                                log2_min_cb,
                                log2_ctb,
                                log2_min_tb,
                                log2_max_tb,
                                // max_th_depth_inter/intra are not compared: they only signal
                                // the deepest transform hierarchy the encoder may use, which
                                // the slice data itself carries, and Replay-style muxers
                                // rewrite the container SPS with 0 there.
                                scaling_list_enabled,
                                scaling_list,
                                amp,
                                sao,
                                pcm,
                                pcm_bit_depth_luma,
                                pcm_bit_depth_chroma,
                                log2_min_pcm,
                                log2_max_pcm,
                                pcm_loop_filter_disabled,
                                st_rps,
                                long_term_refs_present,
                                lt_ref_pics,
                                temporal_mvp,
                                strong_intra_smoothing,
                                range_extension,
                                extension_flags
                            ]
                        )
                })
            }
            Some(34) => {
                let parse = |n: &[u8]| param_rbsp(n, 2).and_then(|r| HevcPps::parse(&r).ok());
                let Some(inband) = parse(nal) else { return false };
                self.sets_of_type(34).filter(|n| same_layer(n)).filter_map(&parse).any(|c| {
                    c.id == inband.id
                        && fields_eq!(
                            c,
                            inband,
                            [
                                sps_id,
                                // dependent_slice_segments_enabled, init_qp and
                                // diff_cu_qp_delta_depth are not compared: slice parsing
                                // takes them from the in-band PPS the driver parses itself,
                                // and Replay-style muxers rewrite the container PPS with
                                // different values (verified decodable on VA-API).
                                output_flag_present,
                                num_extra_slice_header_bits,
                                sign_data_hiding,
                                cabac_init_present,
                                num_ref_idx_l0_default,
                                num_ref_idx_l1_default,
                                constrained_intra_pred,
                                transform_skip,
                                cu_qp_delta_enabled,
                                cb_qp_offset,
                                cr_qp_offset,
                                slice_chroma_qp_offsets_present,
                                weighted_pred,
                                weighted_bipred,
                                transquant_bypass,
                                tiles_enabled,
                                entropy_coding_sync,
                                num_tile_columns,
                                num_tile_rows,
                                uniform_spacing,
                                column_widths,
                                row_heights,
                                loop_filter_across_tiles,
                                loop_filter_across_slices,
                                deblocking_control_present,
                                deblocking_override_enabled,
                                deblocking_disabled,
                                beta_offset_div2,
                                tc_offset_div2,
                                scaling_list,
                                lists_modification_present,
                                log2_parallel_merge_level,
                                slice_header_extension_present,
                                range_extension,
                                extension_flags
                            ]
                        )
                })
            }
            _ => false,
        }
    }
}

fn nal_type_of(codec: NalCodec, header: u8) -> u8 {
    match codec {
        NalCodec::H264 => header & 0x1f,
        NalCodec::Hevc => (header >> 1) & 0x3f,
    }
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

    /// NAL unit types of a sample (stops at the first malformed length prefix).
    pub fn nal_types(&self, sample: &[u8]) -> Vec<u8> {
        self.nals(sample).into_iter().filter_map(|n| n.first().map(|&h| self.nal_type(h))).collect()
    }

    /// The NAL units of a length-prefixed sample (stops at the first malformed length prefix).
    pub fn nals<'a>(&self, sample: &'a [u8]) -> Vec<&'a [u8]> {
        let ls = self.length_size;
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
        self.nal_types(sample).iter().any(|&t| match self.codec {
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
        assert_eq!(info.nal_types(&s), vec![21]);
        assert!(info.is_irap(&s));
        assert!(!info.is_irap(&[0, 0, 0, 2, 1 << 1, 1]));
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
        assert!(!info.parameters_changed(&sample(&[0x44, 0x01, 0xe0, 0xf7, 0xc0, 0x4c, 0x91])), "a trailing-bit difference parses to the same PPS");
    }

    #[test]
    fn h264_inband_sps_with_fuller_vui_is_not_a_change() {
        // A capture file whose first sample repeats the SPS with its full VUI; the avcC kept
        // a shorter one (the PPS is the same in both). The decoding parameters agree, so
        // hardware decoding must not retire over the byte difference.
        let configured_sps: Vec<u8> = vec![0x67, 0x4d, 0x04, 0x2a, 0xe8, 0xa0, 0x3c, 0x01, 0x13, 0xf2, 0xc0, 0x3c, 0x22, 0x11, 0x96];
        let inband_sps: Vec<u8> = vec![
            0x67, 0x4d, 0x04, 0x2a, 0xe8, 0xa0, 0x3c, 0x01, 0x13, 0xf2, 0xff, 0xe0, 0x00, 0x20, 0x00, 0x28, 0x40, 0x40, 0x50, 0x00, 0x00, 0x00, 0x30, 0x01,
            0x00, 0x00, 0x00, 0xf0, 0x8f, 0x08, 0x84, 0x65, 0x8,
        ];
        let pps: Vec<u8> = vec![0x68, 0xee, 0x3c, 0x80];
        let info = StreamInfo::Nal(NalStreamInfo {
            codec: NalCodec::H264,
            length_size: 4,
            highest_tid: None,
            parameter_sets: vec![configured_sps.clone(), pps.clone()],
            coded: (1920, 1080),
            crop: (0, 0, 1920, 1080),
            chroma_format_idc: 1,
            bit_depth_luma: 8,
            bit_depth_chroma: 8,
            interlaced: false,
            profile_idc: 77,
            color: filmcraft_color::ColorInfo::REC709,
            color_assumed: filmcraft_color::ColorAssumed::default(),
            hint_color: None,
            par: (1, 1),
            reorder: 0,
        });
        let sample = |nal: &[u8]| {
            let mut v = (nal.len() as u32).to_be_bytes().to_vec();
            v.extend_from_slice(nal);
            v
        };
        assert!(!info.parameters_changed(&sample(&inband_sps)), "the fuller in-band VUI is not a change");
        assert!(info.reorder_grew(&sample(&inband_sps)), "the in-band SPS signals reorder 4 over the configured derived 0");
        assert!(!info.reorder_grew(&sample(&configured_sps)), "the configured SPS grows nothing");
        assert!(!info.parameters_changed(&sample(&pps)), "the same PPS");
        let mut level = inband_sps.clone();
        level[3] = 0x1e;
        assert!(!info.parameters_changed(&sample(&level)), "a level-only difference is not a change");
        assert!(info.parameters_changed(&sample(&[0x68, 0xce, 0x3c, 0x80])), "entropy coding mode is a change");
    }

    #[test]
    fn hevc_replay_inband_sets_are_not_a_change() {
        // A Replay capture whose hvcC sets differ in bytes from the first sample's in-band
        // sets (both parse to the same parameters per ffmpeg's trace_headers).
        let unhex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let cfg_sps = unhex("420101016000000300b000000300000300b7a001402005a1624b924da26a02020208000003000800000301e6be100820");
        let cfg_pps = unhex("4401c06219302240");
        let vps = unhex("40010c01ffff016000000300b000000300000300b72c0c000003000400000300f3a0");
        let in_sps = unhex("420101016000000300b000000300000300b7a001402005a1624b924295a26a02020208000003000800000301e620");
        let in_pps = unhex("4401e077c089");
        let info = StreamInfo::Nal(hevc_info(vec![vps, cfg_sps, cfg_pps]));
        for (name, nal) in [("SPS", &in_sps), ("PPS", &in_pps)] {
            let mut sample = (nal.len() as u32).to_be_bytes().to_vec();
            sample.extend_from_slice(nal);
            assert!(!info.parameters_changed(&sample), "the Replay in-band {name} is not a change");
            assert_eq!(info.parameter_sets_in(&sample), vec![nal.clone()], "the in-band {name} is an active set");
            assert_eq!(info.parameter_set_key(nal), Some((if name == "SPS" { 33 } else { 34 }, 0, 0)), "the in-band {name} key");
            let mut layer1 = nal.clone();
            layer1[1] |= 0x08; // nuh_layer_id 1 (HEVC header bytes 0-1)
            assert_eq!(info.parameter_set_key(&layer1), Some((if name == "SPS" { 33 } else { 34 }, 0, 1)), "layer distinguishes the {name} key");
        }
    }

    #[test]
    fn hevc_parameter_comparison_matches_only_the_same_layer() {
        // `changed` parses (same key id) but differs from `pps` in a compared field; the
        // layer-1 configured copy parses exactly like it. Matching across layers would
        // wrongly excuse the layer-0 change.
        let pps = vec![0x44, 0x01, 0xe0, 0xf7, 0xc0, 0x4c, 0x90, 0x00];
        let mut changed = pps.clone();
        changed[2] ^= 0x01;
        let mut layer1 = changed.clone();
        layer1[1] |= 0x08; // nuh_layer_id 1
        let info = StreamInfo::Nal(hevc_info(vec![pps.clone(), layer1.clone()]));
        let sample = |nal: &[u8]| {
            let mut v = (nal.len() as u32).to_be_bytes().to_vec();
            v.extend_from_slice(nal);
            v
        };
        assert_eq!(info.parameter_set_key(&changed), Some((34, 0, 0)), "the mutation parses as PPS id 0 layer 0");
        assert_eq!(info.parameter_set_key(&layer1), Some((34, 0, 1)), "the twin is layer 1");
        assert!(info.parameters_changed(&sample(&changed)), "a layer-0 change is not excused by the layer-1 set matching it");
    }

    #[test]
    fn many_distinct_pps_variants_do_not_rescan_the_sample() {
        // Many byte-distinct PPS NALs in one sample: each is checked against the SPS
        // tables built once for the call (the sample split and the tables must not be
        // rebuilt per variant). These variants carry trailing junk the parser rejects,
        // so the sample counts as changed.
        let configured_sps: Vec<u8> = vec![0x67, 0x4d, 0x04, 0x2a, 0xe8, 0xa0, 0x3c, 0x01, 0x13, 0xf2, 0xc0, 0x3c, 0x22, 0x11, 0x96];
        let pps: Vec<u8> = vec![0x68, 0xce, 0x3c, 0x80];
        let info = StreamInfo::Nal(NalStreamInfo {
            codec: NalCodec::H264,
            length_size: 4,
            highest_tid: None,
            parameter_sets: vec![configured_sps, pps.clone()],
            coded: (1920, 1080),
            crop: (0, 0, 1920, 1080),
            chroma_format_idc: 1,
            bit_depth_luma: 8,
            bit_depth_chroma: 8,
            interlaced: false,
            profile_idc: 77,
            color: filmcraft_color::ColorInfo::REC709,
            color_assumed: filmcraft_color::ColorAssumed::default(),
            hint_color: None,
            par: (1, 1),
            reorder: 0,
        });
        let mut sample = Vec::new();
        for i in 1..200u32 {
            let mut variant = pps.clone();
            variant.extend_from_slice(&i.to_be_bytes());
            sample.extend_from_slice(&(variant.len() as u32).to_be_bytes());
            sample.extend_from_slice(&variant);
        }
        assert!(info.parameters_changed(&sample), "unparsable PPS variants count as changed");
        let mut changed = pps.clone();
        changed[1] = 0xee;
        let mut sample = (changed.len() as u32).to_be_bytes().to_vec();
        sample.extend_from_slice(&changed);
        assert!(info.parameters_changed(&sample), "entropy coding mode is a change");
    }

    #[test]
    fn many_equivalent_pps_variants_are_each_checked() {
        // Byte-distinct PPSs that parse to the configured PPS (trailing-bit differences in
        // the last byte): every variant is checked against the configured set, so none of
        // them counts as a change and the loop does not stop early.
        let pps = vec![0x44, 0x01, 0xe0, 0xf7, 0xc0, 0x4c, 0x90];
        let info = StreamInfo::Nal(hevc_info(vec![pps.clone()]));
        let mut sample = Vec::new();
        for i in 1..16u8 {
            let mut variant = pps.clone();
            *variant.last_mut().unwrap() |= i;
            sample.extend_from_slice(&(variant.len() as u32).to_be_bytes());
            sample.extend_from_slice(&variant);
        }
        assert!(!info.parameters_changed(&sample), "trailing-bit PPS variants parse to the configured PPS");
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
